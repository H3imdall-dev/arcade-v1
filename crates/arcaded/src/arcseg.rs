//! The ARCADE chain's catalog from this arcade's side (docs/ARCADECHAIN.md §2, §14.13, build
//! step 2b): storage items waiting for a block, shared over the mesh like transactions; the
//! segments this arcade cuts from the listed chains it keeps in full; and the catalog entries
//! and attestations it posts for them by itself.
//!
//! - **Items** wait here until a block holds them (or the chain can no longer take them). A
//!   writer puts the ones the next block can carry in it (`FixedHolders::fitting`). Every 30 s
//!   (and when there are new ones) each linked arcade on the chain is sent them all ("ac" frame
//!   op "it", the items one after another as blocks hold them).
//! - **Segments**: for a listed chain this arcade keeps in full, every complete range of
//!   heights (100 blocks below its tip, so a reorg of that chain can't move it) is measured
//!   once per family, and cut by the catalog's rule (segment::cut). Families: the blocks (0),
//!   and each index this arcade journals from its start (arcade_chaindb::journal; ord = 1).
//!   A segment's root is made from the blocks as the chain sends them, or from the journal
//!   records of those heights.
//! - **Posting**: with draw weight, this arcade offers the next segment of each such chain when
//!   nobody has, and attests every waiting entry whose root it made itself. It never stands
//!   behind two entries for the same heights (the catalog refuses that anyway).

use crate::node::Node;
use arcade_arc::block::{self, Attest, CatalogEntry, Item, RegCommit, RegProof};
use arcade_arc::registry::{self, Registry};
use arcade_arc::catalog::Catalog;
use arcade_arc::merkle::Hash;
use arcade_arc::params::{Net, RANGE};
use arcade_arc::segment::{self, Rooter, Span};
use arcade_chain::Reader;
use arcade_chain::params::ChainParams;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Most of this arcade's own items kept waiting here. They have their own room: what peers send never keeps its
/// answers, registrations or proofs out.
const OWN_ITEMS: usize = 500;

/// The rooms peers' items wait in, each shared between their senders ([`Sender`]): one that is full makes place at the
/// cost of the sender with the most there. None can be filled from another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Room {
    /// From arcades the chain knows ([`Registry::knows`]).
    Known,
    /// From the rest: keys anyone can make by the thousand.
    Others,
    /// Registrations of owners the chain doesn't know yet, whoever hands them on: they cost their maker a work stamp
    /// only, so the ones with the most work stay.
    New,
    Stamps,
    /// What this arcade can't judge (fraud proofs about a source chain it doesn't follow that far).
    Unsure,
}

impl Room {
    fn size(self) -> usize {
        match self {
            Room::Known => 500,
            Room::Others => 250,
            Room::New => 100,
            Room::Stamps => 250,
            Room::Unsure => 50,
        }
    }
}

/// Who handed an item here, as the rooms count it: an arcade the chain knows by its key, any other by the block of
/// addresses it is linked from (a key of its own costs nothing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sender {
    name: String,
    known: bool,
    /// The node at the other end of the link: what it sends that fails counts against it alone.
    link: String,
}

/// The [`Sender`] behind the link of node `peer`.
pub fn sender(node: &Node, svc: &crate::arcsvc::Svc, peer: &str) -> Sender {
    let key: Option<[u8; 32]> = hex::decode(peer).ok().and_then(|k| k.try_into().ok());
    if key.is_some_and(|k| with_judge(svc, |j| j.reg.knows(&k))) {
        return Sender { name: peer.to_string(), known: true, link: peer.to_string() };
    }
    let block = |id: &str| {
        let addr = node.links.lock().unwrap().values().find(|l| l.node_id == id).map(|l| l.addr.clone());
        addr.and_then(|a| address_block(&a).or_else(|| crate::borrow::bucket(&a)))
    };
    // A relayed link's address is the relay's word: those through one relay share a name.
    let name = match crate::relaysvc::relay_of(peer) {
        Some(relay) => block(&relay).map(|b| format!("through {b}")),
        None => block(peer),
    };
    Sender { name: name.unwrap_or_else(|| "(others)".into()), known: false, link: peer.to_string() }
}

/// The IPv4 /24 or IPv6 /48 of an "address:port"; None for a name.
fn address_block(addr: &str) -> Option<String> {
    let ip = |h: &str| h.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().ok();
    addr.rsplit_once(':').and_then(|(h, _)| ip(h)).or_else(|| ip(addr)).map(|x| crate::borrow::ip_bucket(x.to_canonical()))
}

/// Items of peers the next block can't take yet, kept aside (not waiting, not handed on) and judged again at the next
/// blocks: this arcade may be a block behind the one that sent them.
const LATER_ITEMS: usize = 400;
const PEER_LATER: usize = 20;
const LATER_FOR: Duration = Duration::from_secs(600);
/// Items of one peer that fail in a minute before its items are left unread for the rest of it (judging costs work).
const PEER_FAILS: usize = 200;
/// Every waiting item goes to each peer again this often (new ones go at once): a peer that lost some (a link that
/// ended mid-send) gets them back.
const SEND_ALL_EVERY: Duration = Duration::from_secs(600);
/// A range is measured only this many blocks below its chain's tip.
const SETTLED: u32 = 100;

struct Held {
    bytes: Vec<u8>,
    item: Item,
    /// The sender it came from ([`Sender`]) and the room it waits in; None: this arcade's own.
    from: Option<(String, Room)>,
    /// For [`Room::New`]: its work stamp's bits.
    work: u32,
}

struct Pool {
    items: Vec<Held>,
    /// The items' hashes, for telling a new one from one kept (was a byte compare with every item, under this lock).
    keys: BTreeSet<Hash>,
    /// Bumped on every new item: a peer told an older number is sent what it hasn't had.
    version: u64,
    /// Per peer: the version it was last told, when it was last sent everything, and the items sent since.
    told: BTreeMap<String, Told>,
}

struct Told {
    version: u64,
    all_at: Instant,
    sent: HashSet<Hash>,
}

static POOL: Mutex<Pool> = Mutex::new(Pool { items: Vec::new(), keys: BTreeSet::new(), version: 0, told: BTreeMap::new() });

fn key(e: &[u8]) -> Hash {
    arcade_arc::merkle::leaf_hash(e)
}

fn encoded(item: &Item) -> Vec<u8> {
    let mut v = Vec::new();
    item.encode(&mut v);
    v
}

/// What an item is about, for the kinds one waiting item answers: a peer's second one for the same is not kept (the
/// ones kept are ones the next block could take). None for a work stamp, of which many may wait.
fn about(item: &Item) -> Option<Vec<u8>> {
    let parts: Vec<&[u8]>;
    let (n1, n2);
    match item {
        Item::CatalogEntry(e) => {
            n1 = e.first.to_le_bytes();
            n2 = [e.family];
            parts = vec![&e.poster, &n1, &n2, e.chain.as_bytes()];
        }
        Item::Attest(a) => parts = vec![&a.attester, &a.segment],
        Item::RegCommit(c) => parts = vec![&c.owner],
        Item::RegProof(p) => parts = vec![&p.owner],
        Item::Verdict(v) => {
            n1 = v.height.to_le_bytes();
            parts = vec![&v.owner, &n1, &v.checker];
        }
        Item::AuditCommit(c) => {
            n1 = c.pick.to_le_bytes();
            parts = vec![&c.replica, &n1];
        }
        Item::AuditOpening(o) => parts = vec![&o.replica],
        Item::Reaudit(q) => parts = vec![&q.replica],
        Item::Equivocation(e) => parts = vec![&e.a.writer],
        Item::BadHeader(f) => parts = vec![&f.segment],
        Item::BadCoins(f) => parts = vec![&f.segment],
        Item::BadOrd(f) => parts = vec![&f.segment],
        Item::TxChallenge(c) => parts = vec![&c.challenger],
        Item::TxAnswer(a) => parts = vec![&a.challenge],
        Item::RevealDemand(d) => parts = vec![&d.demander],
        Item::RevealAnswer(a) => parts = vec![&a.demand],
        Item::Stamp(_) => return None,
    }
    let mut v = vec![item.tag()];
    for p in parts {
        v.extend_from_slice(p);
    }
    Some(v)
}

/// Keep this arcade's own `item` until a block holds it. Whether it was new.
pub fn add(item: Item) -> bool {
    let e = encoded(&item);
    let k = key(&e);
    let mut p = POOL.lock().unwrap();
    if let Some(h) = p.items.iter_mut().find(|h| h.bytes == e) {
        h.from = None; // a peer had handed it back already: ours all the same
        return false;
    }
    if p.items.iter().filter(|h| h.from.is_none()).count() >= OWN_ITEMS {
        return false;
    }
    p.keys.insert(k);
    p.items.push(Held { bytes: e, item, from: None, work: 0 });
    p.version += 1;
    true
}

/// [`add`], for what is posted once: whether it waits here now (a false is to be tried again).
pub fn post(item: Item) -> bool {
    let k = key(&encoded(&item));
    add(item) || POOL.lock().unwrap().keys.contains(&k)
}

/// Keep a peer's `item`, judged `fate`, while there is room for it.
fn add_from(sender: &Sender, item: Item, fate: Fate) -> bool {
    let e = encoded(&item);
    let k = key(&e);
    let (room, work) = match fate {
        _ if matches!(item, Item::Stamp(_)) => (Room::Stamps, 0),
        Fate::Unsure => (Room::Unsure, 0),
        Fate::New(work) => (Room::New, work),
        _ if sender.known => (Room::Known, 0),
        _ => (Room::Others, 0),
    };
    let about_it = about(&item).filter(|_| room != Room::Unsure);
    let mut p = POOL.lock().unwrap();
    if p.keys.contains(&k) {
        return false;
    }
    if about_it.is_some() && p.items.iter().any(|h| h.from.as_ref().is_none_or(|f| f.1 != Room::Unsure) && about(&h.item) == about_it) {
        return false;
    }
    let here: Vec<usize> = (0..p.items.len()).filter(|&i| p.items[i].from.as_ref().is_some_and(|f| f.1 == room)).collect();
    if here.len() >= room.size() {
        let name = |i: usize| p.items[i].from.as_ref().map_or("", |f| f.0.as_str());
        let mut held: BTreeMap<&str, usize> = BTreeMap::new();
        for &i in &here {
            *held.entry(name(i)).or_default() += 1;
        }
        let mine = held.get(sender.name.as_str()).copied().unwrap_or(0);
        let (most, n) = held.iter().max_by_key(|(_, n)| **n).map(|(p, n)| (*p, *n)).expect("a full room");
        // The one with the least work of the sender with the most here (its newest, where none has work) makes place,
        // unless that sender is the one asking; then, of the new owners, whoever did less work than this one.
        let least = |of: &mut dyn Iterator<Item = usize>| of.min_by_key(|&i| (p.items[i].work, std::cmp::Reverse(i)));
        let out = if mine + 1 < n {
            least(&mut here.iter().copied().filter(|&i| name(i) == most))
        } else if mine == 0 && !matches!(room, Room::Known | Room::New) {
            // One each, as many senders as places: the oldest has been handed on longest.
            here.first().copied()
        } else {
            least(&mut here.iter().copied()).filter(|&i| p.items[i].work < work)
        };
        let Some(out) = out else { return false };
        let gone = p.items.remove(out);
        p.keys.remove(&key(&gone.bytes));
    }
    p.keys.insert(k);
    p.items.push(Held { bytes: e, item, from: Some((sender.name.clone(), room)), work });
    p.version += 1;
    true
}

/// The waiting items, oldest first.
pub fn waiting() -> Vec<Item> {
    POOL.lock().unwrap().items.iter().map(|h| h.item.clone()).collect()
}

/// The ones of them this arcade made: what it has answered or asked already.
pub fn own() -> Vec<Item> {
    POOL.lock().unwrap().items.iter().filter(|h| h.from.is_none()).map(|h| h.item.clone()).collect()
}

/// A block holds these, or the chain will never take them: they stop waiting.
pub fn forget(gone: &[Item]) {
    let gone: HashSet<Hash> = gone.iter().map(|i| key(&encoded(i))).collect();
    let mut p = POOL.lock().unwrap();
    p.items.retain(|h| !gone.contains(&key(&h.bytes)));
    p.keys.retain(|k| !gone.contains(k));
}

/// The most item bytes in one "it" frame: under the mesh's 64 KB frame limit with room for the frame's head. One
/// blob of every waiting item went over it once the pool grew past 64 KB, and the link dropped it whole, so
/// arcades that don't write blocks never got their audit answers into one and were never paid.
pub const ITEMS_FRAME: usize = 48 * 1024;
/// Most bytes of waiting items one peer is sent in one turn of its link's loop (an item bigger than that goes alone).
const TURN_BYTES: usize = 2 * ITEMS_FRAME;

/// Items for a peer, when it is due them: all of them, one after another, cut into blobs of at most
/// ITEMS_FRAME bytes (an item is never split; one bigger than that goes alone). Empty when none are due.
pub fn due_for(peer: &str) -> Vec<Vec<u8>> {
    let mut p = POOL.lock().unwrap();
    if p.items.is_empty() {
        return Vec::new();
    }
    let v = p.version;
    let now = Instant::now();
    // What this peer hasn't had: new items since it was last told, and everything again every SEND_ALL_EVERY (2026-11-22:
    // the whole pool went to every peer every 30 s, megabytes on a slow link, and its thread sat in the writes until
    // the peer gave up on it; the GX10's links ended one after another).
    let all = match p.told.get(peer) {
        None => true,
        Some(t) if now.duration_since(t.all_at) >= SEND_ALL_EVERY => true,
        Some(t) if t.version == v => return Vec::new(),
        Some(_) => false,
    };
    let t = p.told.entry(peer.to_string()).or_insert_with(|| Told { version: v.wrapping_sub(1), all_at: now, sent: HashSet::new() });
    if all {
        t.all_at = now;
        t.sent.clear();
    }
    // At most TURN_BYTES in one turn of the link, the rest in its next turns (2026-11-29: after a restart the GX10 and
    // an overloaded Kiko each wrote their whole pool to the other on every new link before reading; both sat in their
    // writes for 10 s and more, the link timed out, and the next link began the same way, twice a minute for an hour).
    let mut picked: Vec<(Hash, Vec<u8>)> = Vec::new();
    let (mut bytes, mut more) = (0usize, false);
    {
        let sent = &p.told[peer].sent;
        // This arcade's own first.
        for e in p.items.iter().filter(|h| h.from.is_none()).chain(p.items.iter().filter(|h| h.from.is_some())).map(|h| &h.bytes) {
            let k = key(e);
            if sent.contains(&k) {
                continue;
            }
            if !picked.is_empty() && bytes + e.len() > TURN_BYTES {
                more = true;
                break;
            }
            bytes += e.len();
            picked.push((k, e.clone()));
        }
    }
    let t = p.told.get_mut(peer).unwrap();
    // The peer is up to date only once nothing is left over: until then the next turn goes on from here.
    if !more {
        t.version = v;
    }
    t.sent.extend(picked.iter().map(|(k, _)| *k));
    let mut out: Vec<Vec<u8>> = Vec::new();
    for (_, e) in picked {
        match out.last_mut() {
            Some(last) if last.len() + e.len() <= ITEMS_FRAME => last.extend_from_slice(&e),
            _ => out.push(e),
        }
    }
    out
}

/// What becomes of an item from a peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// The next block could take it: it waits here and is handed on.
    Keep,
    /// The next block could take it: a registration, with this much work, of an owner the chain doesn't know yet. A few
    /// wait here, the ones with the most work.
    New(u32),
    /// This arcade can't tell (a fraud proof about a source chain it doesn't have, or not that far): kept, a few.
    Unsure,
    /// Not in the next block: judged again at the next ones.
    Later,
    /// Never.
    Drop,
    /// Not kept here, and nothing against the link it came by (`not_as_made`).
    Pass,
}

/// The state the next block's items are judged in, made once for a tip: what a peer sends is kept only when that block
/// could take it. 2026-12-24: most kinds were kept unchecked, so anybody's made-up answer to an audit stood in this
/// arcade's own way ("one waits already"), and a few hundred of them filled the pool for everybody.
pub struct Judge {
    tip: arcade_chain::Hash256,
    height: u64,
    reg: Registry,
}

static JUDGE: Mutex<Option<Judge>> = Mutex::new(None);

/// How far past a line's last heights (listed, or waiting for attestations) an entry may start and still be kept here:
/// the next segment and a few after it, on arcades a little ahead. One for heights far ahead can go into no block.
const ENTRIES_AHEAD: u64 = 4;

/// Whether an entry could soon go into a block: at or before the line's next heights, or a few segments on.
fn soon(next: u64, e: &CatalogEntry) -> bool {
    e.first <= e.last && (e.first <= next || (e.first - next) / (e.last - e.first).saturating_add(1) < ENTRIES_AHEAD)
}

/// Whether `item` is a fraud proof in another form than the ones arcades make (crate::arcfraud): those name their
/// transaction's own place, and headers with the usual block id.
pub fn not_as_made(catalog: &Catalog, item: &Item) -> bool {
    let listed = |seg: &Hash| catalog.get(seg).map(|l| &l.entry);
    match item {
        // The usual block id is the hash of the header's first 80 bytes; on some chains the version says so
        // (Format::block_id).
        Item::BadHeader(f) => listed(&f.segment).is_some_and(|e| {
            let below = arcade_chain::params::by_key(&e.chain).map_or(0, |p| p.format.scrypt_id_below_version);
            let version = || {
                let units = e.bytes.checked_sub(arcade_arc::segment::table_bytes(e.last - e.first + 1))?;
                let height = Some(f.height).filter(|h| (e.first..=e.last).contains(h))?;
                let at = f.row.row(arcade_arc::segment::row_at(units, e.first, height))?;
                Some(i32::from_le_bytes(f.header.bytes(at, 4)?.try_into().ok()?))
            };
            arcade_chain::params::ARCADE_CHAINS.iter().any(|(_, key)| *key == e.chain) || (below > 0 && version().is_none_or(|v| v < below))
        }),
        // The transaction's place in its block: within its path, and the first one for a coinbase.
        Item::BadCoins(f) => {
            let outside = f.path.len() < 64 && f.index >> f.path.len() != 0;
            outside || listed(&f.segment)
                .and_then(|e| arcade_chain::params::by_key(&e.chain))
                .and_then(|p| arcade_chain::Tx::parse_with(&f.tx, &p.format).ok())
                .is_some_and(|tx| tx.is_coinbase() != (f.index == 0))
        }
        _ => false,
    }
}

impl Judge {
    /// For the block after `tip`, at `height`; `reg` the chain's registry at that tip.
    pub fn new(tip: arcade_chain::Hash256, height: u64, reg: &Registry) -> Judge {
        Judge { tip, height, reg: reg.at_items(height) }
    }

    pub fn fate(&mut self, net: &Net, item: &Item) -> Fate {
        if not_as_made(self.reg.catalog(), item) {
            return Fate::Pass;
        }
        match item {
            // Its work, on a block of this arcade's branch (crate::stamping): a peer can't fill the pool with junk.
            Item::Stamp(s) => return if crate::stamping::usable(s) { Fate::Keep } else { Fate::Drop },
            Item::CatalogEntry(e) => {
                let id = e.segment(net);
                if !soon(self.reg.catalog().next(&e.chain, e.family), e) || self.reg.catalog().waiting(&id).is_some() || self.reg.catalog().get(&id).is_some() || !block::verify(&e.poster, &e.message(net), &e.sig) {
                    return Fate::Drop;
                }
            }
            // An attestation may stand behind an entry that only waits here so far.
            Item::Attest(a) if self.reg.catalog().waiting(&a.segment).is_none() => {
                if !block::verify(&a.attester, &a.message(net), &a.sig) {
                    return Fate::Drop;
                }
                let here = waiting().iter().any(|w| matches!(w, Item::CatalogEntry(e) if e.segment(net) == a.segment));
                return if here && arcade_arc::chain::Storage::weight(&self.reg, &a.attester) > 0 { Fate::Keep } else { Fate::Later };
            }
            // Any key can sign two blocks: only one whose writer has something to lose is worth a place.
            Item::Equivocation(e) if !self.reg.knows(&e.a.writer) => return Fate::Drop,
            _ => {}
        }
        match self.reg.takes(item, self.height) {
            Ok(()) => match item {
                Item::RegCommit(c) if !self.reg.knows(&c.owner) => {
                    Fate::New(self.reg.block_at(c.anchor).map_or(0, |(id, _)| block::work_bits(&c.stamp(net, &id))))
                }
                _ => Fate::Keep,
            },
            Err(block::BlockError::Waiting(_)) => Fate::Unsure,
            Err(_) => Fate::Later,
        }
    }
}

/// Peers' items kept aside: (sender, item, since).
static LATER: Mutex<Vec<(Sender, Item, Instant)>> = Mutex::new(Vec::new());
/// Per link: items that failed in the minute that began then.
static FAILS: Mutex<BTreeMap<String, (Instant, usize)>> = Mutex::new(BTreeMap::new());

/// Count `n` failed items of `peer`; whether it is over its share for this minute.
fn failed(peer: &str, n: usize) -> bool {
    let now = Instant::now();
    let mut f = FAILS.lock().unwrap();
    f.retain(|_, (since, _)| now.duration_since(*since) < Duration::from_secs(60));
    if n == 0 {
        return f.get(peer).is_some_and(|x| x.1 >= PEER_FAILS);
    }
    let e = f.entry(peer.to_string()).or_insert((now, 0));
    e.1 += n;
    e.1 >= PEER_FAILS
}

fn keep_aside(sender: &Sender, item: Item, since: Instant, most: usize) {
    let mut l = LATER.lock().unwrap();
    if l.iter().any(|(_, i, _)| *i == item) {
        return;
    }
    let mut held: BTreeMap<&str, usize> = BTreeMap::new();
    for x in l.iter() {
        *held.entry(&x.0.name).or_default() += 1;
    }
    // Over its share, a sender's oldest goes; over the whole, the oldest of the one with the most.
    let name = if held.get(sender.name.as_str()).is_some_and(|n| *n >= most) {
        Some(sender.name.clone())
    } else if l.len() >= LATER_ITEMS {
        held.iter().max_by_key(|x| *x.1).map(|x| x.0.to_string())
    } else {
        None
    };
    if let Some(at) = name.and_then(|n| l.iter().position(|x| x.0.name == n)) {
        l.remove(at);
    }
    l.push((sender.clone(), item, since));
}

/// Items `sender` sent, each judged by `fate`: how many now wait here.
pub fn on_items(sender: &Sender, blob: &[u8], mut fate: impl FnMut(&Item) -> Fate) -> usize {
    let mut r = Reader::new(blob);
    let mut n = 0;
    while !r.is_empty() {
        if failed(&sender.link, 0) {
            break;
        }
        let Ok(item) = Item::decode(&mut r) else { break };
        if POOL.lock().unwrap().keys.contains(&key(&encoded(&item))) || LATER.lock().unwrap().iter().any(|(_, i, _)| *i == item) {
            continue;
        }
        match fate(&item) {
            f @ (Fate::Keep | Fate::New(_) | Fate::Unsure) => n += add_from(sender, item, f) as usize,
            Fate::Later => {
                failed(&sender.link, 1);
                keep_aside(sender, item, Instant::now(), PEER_LATER);
            }
            Fate::Drop => {
                failed(&sender.link, 1);
            }
            Fate::Pass => {}
        }
    }
    n
}

/// Items of blocks the chain left: they wait again, when the branch it moved to can take them.
pub fn back(items: Vec<Item>) {
    let left = Sender { name: "(a block left behind)".into(), known: true, link: String::new() };
    for i in items {
        keep_aside(&left, i, Instant::now(), LATER_ITEMS / 2);
    }
}

/// [`Judge`] for the chain's tip now, made again when it moved.
pub fn with_judge<R>(svc: &crate::arcsvc::Svc, f: impl FnOnce(&mut Judge) -> R) -> R {
    let mut j = JUDGE.lock().unwrap();
    let tip = svc.with_chain(|c| c.tip().id);
    if j.as_ref().is_none_or(|j| j.tip != tip) {
        let (tip, height, reg) = svc.with_chain(|c| (c.tip().id, c.tip().height + 1, c.storage().clone()));
        *j = Some(Judge::new(tip, height, &reg));
    }
    f(j.as_mut().expect("just made"))
}

/// Whether a waiting item is this arcade's own and posted once: it stays until the chain shows what it did
/// (arcserve::forget_stale), also through blocks that can't take it.
fn stays(h: &Held) -> bool {
    h.from.is_none() && matches!(h.item, Item::Equivocation(_) | Item::BadHeader(_) | Item::BadCoins(_) | Item::BadOrd(_) | Item::TxChallenge(_) | Item::RevealDemand(_))
}

/// At a new tip: the waiting items its next block can't take go (the catalog's own: `round`; stamps: crate::stamping),
/// and the ones kept aside are judged again.
pub fn judge_again(mut fate: impl FnMut(&Item) -> Fate) {
    let check: Vec<Item> = POOL.lock().unwrap().items.iter().filter(|h| !stays(h) && !matches!(h.item, Item::Stamp(_) | Item::CatalogEntry(_) | Item::Attest(_))).map(|h| h.item.clone()).collect();
    let gone: Vec<Item> = check.into_iter().filter(|i| matches!(fate(i), Fate::Later | Fate::Drop | Fate::Pass)).collect();
    forget(&gone);
    let later = std::mem::take(&mut *LATER.lock().unwrap());
    for (sender, item, since) in later {
        match fate(&item) {
            f @ (Fate::Keep | Fate::New(_) | Fate::Unsure) => {
                add_from(&sender, item, f);
            }
            Fate::Later if since.elapsed() < LATER_FOR => keep_aside(&sender, item, since, LATER_ITEMS / 2),
            _ => {}
        }
    }
}

// ---------------- segments ----------------

/// Per (chain, family): bytes of each complete range, from range 0 on, and the roots made
/// (first height -> (last, bytes, root)).
#[derive(Default)]
struct Cut {
    ranges: Vec<u64>,
    /// The range being measured, part way: (its next height, bytes so far). A round's measuring stops when its time is
    /// up, mid-range too, and the next round goes on from here.
    part: Option<(u64, u64)>,
    roots: BTreeMap<u64, (u64, u64, Hash)>,
}

static CUTS: Mutex<BTreeMap<(u16, u8), Cut>> = Mutex::new(BTreeMap::new());
/// Ranges were left to measure at the last round: the next comes soon.
static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn busy() -> bool {
    BUSY.load(std::sync::atomic::Ordering::Relaxed)
}

/// Block `h` of a kept chain as its segments hold it: a coin's as its network sends it; the
/// ARCADE chain's as the chain writes it (its stored copy has another shape).
pub fn block_bytes(node: &Node, p: &ChainParams, h: u32) -> Option<Vec<u8>> {
    if crate::arcsvc::runs(p) {
        return crate::arcsvc::raw_block_at(h as u64);
    }
    let id = node.chain.hash_at(p.chain_no, h).ok()??;
    node.chain.block_raw(p.chain_no, &id).ok()?
}

/// The unit kind (never on the chain: cuts, roots and sums made here are kept under it) of a merge-mined chain's blocks
/// in canonical form, each without its AuxPoW (rules version 10, docs/ARC-ROOTS.md, segment::canonical_block). Listed
/// as family 0, its own family.
pub const UNIT_CANON: u8 = 0x80;

/// The units a family of `p` is cut, rooted and sealed in for the ARCADE block at `height`: [`UNIT_CANON`] for a
/// merge-mined chain's blocks from rules version 10, the family itself otherwise.
pub fn unit_kind(net: &Net, p: &ChainParams, family: u8, height: u64) -> u8 {
    if segment::canonical_at(net, p.key, family, height) { UNIT_CANON } else { family }
}

/// The units a listed segment's root is over (catalog::Listed::canon, catalog::Candidate::canon).
pub fn listed_kind(family: u8, canon: bool) -> u8 {
    if canon && family == segment::FAMILY_BLOCKS { UNIT_CANON } else { family }
}

/// The format a unit of `kind` parses with: a canonical block (no AuxPoW) as a chain without merge mining.
pub fn unit_format(p: &ChainParams, kind: u8) -> arcade_chain::Format {
    if kind == UNIT_CANON { arcade_chain::Format { auxpow: false, ..p.format } } else { p.format }
}

/// Units made from the chain itself (as far as it is settled), not from an index's journal.
fn from_chain(family: u8) -> bool {
    matches!(family, segment::FAMILY_BLOCKS | UNIT_CANON | segment::FAMILY_COINS | segment::FAMILY_BLOBS | segment::FAMILY_BLOBS_TEMP)
}

/// Height `h`'s unit of a family's segments: the block, or its index journal record (the
/// empty record before the index starts); [`UNIT_CANON`]: the block without its AuxPoW.
pub fn unit_bytes(node: &Node, p: &ChainParams, family: u8, h: u32) -> Option<Vec<u8>> {
    if family == segment::FAMILY_BLOCKS {
        return block_bytes(node, p, h);
    }
    if family == UNIT_CANON {
        let raw = block_bytes(node, p, h)?;
        return segment::canonical_block(&p.format, &raw).ok().map(|c| c.into_owned());
    }
    if family == segment::FAMILY_COINS {
        return coins_record(node, p, h);
    }
    if family == segment::FAMILY_BLOBS || family == segment::FAMILY_BLOBS_TEMP {
        return crate::arcsvc::runs(p).then(|| crate::arcsvc::blobs_unit_of(family, h as u64)).flatten();
    }
    let (start, _) = journal_span(node, p, family)?;
    if h < start {
        return Some(arcade_chaindb::journal::EMPTY.to_vec());
    }
    node.chain.journal(p.chain_no, family, h).ok()?
}

/// The coins block `h` spends (segment::FAMILY_COINS), made from the blocks: each input's coin read from the
/// transaction that made it. The same bytes on every arcade that keeps the chain.
pub fn coins_record(node: &Node, p: &ChainParams, h: u32) -> Option<Vec<u8>> {
    Units::new(node, p, segment::FAMILY_COINS).get(h)
}

/// Height `h`'s coins record from its block's transactions, each spent coin from `recent` (made in the heights just before, as a
/// [`Units`] walks them) or else from `lookup` (the transaction that made it and the height it was made at). The
/// block's own transactions go into `recent` first, so a spend in the same block (before or after the transaction it
/// spends: Bitcoin Cash sorts a block by txid) or a later height finds them there. Only transactions that aren't coinbases go in: a coinbase's txid can repeat (BIP30), and `lookup` gives
/// the copy the store gives.
fn coins_record_from(txs: &[arcade_chain::Tx], h: u32, mut recent: Option<&mut Recent>, lookup: &mut dyn FnMut(&arcade_chain::Hash256) -> Option<(arcade_chain::Tx, u32)>) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut n = 0u32;
    if let Some(r) = recent.as_deref_mut() {
        for tx in txs.iter().filter(|t| !t.is_coinbase()) {
            r.add(tx.txid, h, tx.outputs.clone());
        }
    }
    for tx in txs {
        if !tx.is_coinbase() {
            for i in &tx.inputs {
                let txid = &i.prevout.txid;
                let (value, script, made_at, coinbase) = match recent.as_deref().and_then(|r| r.txs.get(txid)) {
                    Some((at, outs)) => {
                        let o = outs.get(i.prevout.vout as usize)?;
                        (o.value, o.script_pubkey.clone(), *at, false)
                    }
                    None => {
                        let (prev, at) = lookup(txid)?;
                        let o = prev.outputs.get(i.prevout.vout as usize)?;
                        (o.value, o.script_pubkey.clone(), at, prev.is_coinbase())
                    }
                };
                out.extend_from_slice(&txid.0);
                out.extend_from_slice(&i.prevout.vout.to_le_bytes());
                out.extend_from_slice(&value.to_le_bytes());
                out.extend_from_slice(&made_at.to_le_bytes());
                out.push(coinbase as u8);
                out.extend_from_slice(&(script.len() as u32).to_le_bytes());
                out.extend_from_slice(&script);
                n += 1;
            }
        }
    }
    let mut rec = n.to_le_bytes().to_vec();
    rec.extend(out);
    Some(rec)
}

/// The outputs of the transactions a [`Units`] walk passed most recently (at most RECENT_TXS), by txid.
#[derive(Default)]
struct Recent {
    txs: std::collections::HashMap<arcade_chain::Hash256, (u32, Vec<arcade_chain::TxOut>)>,
    order: std::collections::VecDeque<arcade_chain::Hash256>,
}

/// About 100-200 MB at most: on Pepecoin a few days of blocks, which most spends come from.
const RECENT_TXS: usize = 500_000;

impl Recent {
    fn add(&mut self, txid: arcade_chain::Hash256, h: u32, outs: Vec<arcade_chain::TxOut>) {
        if self.txs.insert(txid, (h, outs)).is_none() {
            self.order.push_back(txid);
        }
        while self.order.len() > RECENT_TXS {
            if let Some(old) = self.order.pop_front() {
                self.txs.remove(&old);
            }
        }
    }
}

/// A family's units read one after another, heights going up (measuring, a root, a sealing run). For the coins family
/// the walk keeps what it passed: a spend of a coin made a little earlier needs no store read, and above all no
/// unsealing of the block that made it once the blocks are sealed (2026-11-28: node 9 sealed about 1,000 heights of
/// Pepecoin coins in 7 minutes that way, a whole old block opened for each input). Another height than the next one
/// starts the walk over.
pub struct Units<'a> {
    node: &'a Node,
    p: &'a ChainParams,
    family: u8,
    next: Option<u32>,
    recent: Recent,
    heights: std::collections::HashMap<u32, Option<u32>>,
}

impl<'a> Units<'a> {
    pub fn new(node: &'a Node, p: &'a ChainParams, family: u8) -> Self {
        Units { node, p, family, next: None, recent: Recent::default(), heights: Default::default() }
    }

    pub fn get(&mut self, h: u32) -> Option<Vec<u8>> {
        if self.family != segment::FAMILY_COINS {
            return unit_bytes(self.node, self.p, self.family, h);
        }
        if self.next != Some(h) {
            self.recent = Recent::default();
        }
        self.next = None;
        let (node, p) = (self.node, self.p);
        let block = arcade_chain::Block::parse_with(&block_bytes(node, p, h)?, &p.format).ok()?;
        if self.heights.len() > 200_000 {
            self.heights.clear();
        }
        let heights = &mut self.heights;
        let mut lookup = |txid: &arcade_chain::Hash256| {
            let (raw, b) = node.chain.tx_raw(p, txid).ok()??;
            let prev = arcade_chain::Tx::parse_with(&raw, &p.format).ok()?;
            let at = *heights.entry(b).or_insert_with(|| node.chain.block_height_of(p.chain_no, b).ok().flatten());
            Some((prev, at?))
        };
        let rec = coins_record_from(&block.txs, h, Some(&mut self.recent), &mut lookup)?;
        self.next = Some(h + 1);
        Some(rec)
    }
}

/// The index families, with the indexer each comes from (the riders come with ord's).
const JOURNALED: &[(u8, &str)] = {
    use arcade_chaindb::journal::*;
    &[(ORD, "ord.v1"), (LEDGER, "ledger.v1"), (PROFILES, "profiles.v1"), (MESSAGES, "messages.v1"), (NAMES, "ord.v1"), (TOKENS, "ord.v1"), (MAPS, "ord.v1"), (TAGS, "tags.v1"), (DOGEFEED, "dproto.v1"), (DUNES, "dune.v2"), (HDPLAY, "ord.v1")]
};

/// Every journaled family with the indexer it comes from (crate::sealflow moves their settled records into files).
pub fn journaled() -> &'static [(u8, &'static str)] {
    JOURNALED
}

/// The journal family of an index as Chains & Coins names it; None for an index with no journal (addresses,
/// collections, ...), which is never sealed and earns nothing. Dogefeed's is listed from rules version 4 only
/// ([`listing_at`], segment::family_at).
pub fn index_family(index: &str) -> Option<u8> {
    use arcade_chaindb::journal::*;
    Some(match index {
        "ord" => ORD,
        "ledger" => LEDGER,
        "profiles" => PROFILES,
        "names" => NAMES,
        "tokens" => TOKENS,
        "maps" => MAPS,
        "dogefeed" => DOGEFEED,
        "dunes" => DUNES,
        _ => return None,
    })
}

/// Of a family's journals on a chain: the index's first height and the last height journaled,
/// when they run here from the index's start (an index taken in as a copy has no journals for
/// the heights before; its family isn't offered or sealed).
pub(crate) fn journal_span(node: &Node, p: &ChainParams, family: u8) -> Option<(u32, u32)> {
    let (_, name) = JOURNALED.iter().find(|(f, _)| *f == family)?;
    let mut start = node.chain.indexer_start(p, name)?;
    // HDPlay's family runs from its own start block (docs/HDPLAY.md): before it every arcade's record is empty. Only an
    // arcade whose journal runs from there (it read that block itself, and the one listings files count from) has the
    // same bytes as the rest.
    if family == arcade_chaindb::journal::HDPLAY {
        start = start.max(arcade_ledger::hdplay::from(p)?);
        if node.chain.indexed_to(p.chain_no, name).ok().flatten().is_some_and(|t| t >= start) && !arcade_ledger::hdplay::started(&node.chain, p) {
            return None; // it went over one of those blocks on an older version, or without HDPlay
        }
    }
    let from = node.chain.journal_from(p.chain_no, family).ok()??;
    if from > start {
        return None;
    }
    let to = node.chain.indexed_to(p.chain_no, name).ok()??;
    Some((start, to))
}

/// The ARCADE network, and the height of its next block: what [`families`] is asked with (which families the catalog
/// takes, segment::family_at). None while no ARCADE chain is defined here. Never call it holding the chain's lock.
fn params_v5(net: &Net, at: u64) -> bool {
    arcade_arc::params::rules_v5(net, at)
}

pub fn listing_at() -> Option<(Net, u64)> {
    let net = crate::arcsvc::svc_net().or_else(|| crate::arcsvc::defined_net().map(|d| d.0))?;
    Some((net, crate::arcsvc::height().map_or(0, |h| h + 1)))
}

/// The families of a chain this arcade can cut: the blocks, and every journaled index the catalog of `net` takes at
/// ARCADE height `at` (dogefeed from rules version 4).
pub fn families(node: &Node, p: &ChainParams, net: &Net, at: u64) -> Vec<u8> {
    let mut v = vec![segment::FAMILY_BLOCKS];
    if crate::arcsvc::runs(p) {
        // The ARCADE chain's blobs, sealed and paid as its blocks are. From rules version 5 only the segments this
        // arcade keeps by choice (crate::fogstore), and Temporary blobs in their own family.
        if !params_v5(net, at) || crate::fogstore::keeps_any(node, segment::FAMILY_BLOBS) {
            v.push(segment::FAMILY_BLOBS);
        }
        if segment::family_at(net, segment::FAMILY_BLOBS_TEMP, at) && crate::fogstore::keeps_any(node, segment::FAMILY_BLOBS_TEMP) {
            v.push(segment::FAMILY_BLOBS_TEMP);
        }
    } else {
        // The coins each block spends: from the blocks, on every coin kept here.
        v.push(segment::FAMILY_COINS);
        // The index journals kept here.
        v.extend(JOURNALED.iter().map(|(f, _)| *f).filter(|f| segment::family_at(net, *f, at) && journal_span(node, p, *f).is_some()));
    }
    v
}

/// The families sealed here: [`families`], and the index families the catalog doesn't take yet whose journals run
/// here from the index's start (dunes before rules version 10, docs/DUNES.md; HDPlay before rules version 14,
/// docs/HDPLAY.md). Those are sealed and kept like
/// any other (their plain rows dropped); they are neither measured, offered nor registered until the catalog takes
/// them ([`families`] is what those use).
pub fn families_sealed(node: &Node, p: &ChainParams, net: &Net, at: u64) -> Vec<u8> {
    let mut v = families(node, p, net, at);
    if !crate::arcsvc::runs(p) {
        for f in [arcade_chaindb::journal::DUNES, arcade_chaindb::journal::HDPLAY] {
            if !v.contains(&f) && !segment::family_at(net, f, at) && journal_span(node, p, f).is_some() {
                v.push(f);
            }
        }
    }
    v
}

/// A family's name for people.
pub fn family_name(family: u8) -> &'static str {
    use arcade_chaindb::journal::*;
    match family {
        segment::FAMILY_BLOCKS => "blocks",
        ORD => "ord index",
        LEDGER => "ledger",
        PROFILES => "profiles",
        MESSAGES => "messages",
        NAMES => "names",
        TOKENS => "tokens",
        MAPS => "maps",
        TAGS => "tags",
        DOGEFEED => "dogefeed",
        DUNES => "dunes",
        HDPLAY => "hdplay",
        segment::FAMILY_COINS => "coins",
        segment::FAMILY_BLOBS => "blobs",
        segment::FAMILY_BLOBS_TEMP => "temporary blobs",
        _ => "index",
    }
}

/// A chain's height here.
fn tip_of(node: &Node, p: &ChainParams) -> u32 {
    if crate::arcsvc::runs(p) {
        return crate::arcsvc::height().unwrap_or(0) as u32;
    }
    node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height).unwrap_or(0)
}

/// Measure the ranges of a family of `p` not measured yet, up to `SETTLED` below its tip (and
/// for an index, no further than it has journaled), a few at a time: every unit is read once.
/// Whether some are left. Stops at `until` (mid-range too: the next call goes on where this one stopped).
///
/// `from_range`: ranges before it are not measured (left as 0, never read): [`UNIT_CANON`] is cut on from where the
/// listed segments of its family end (segment::cut_from), and measuring it from block 0 would read the whole chain
/// again for nothing.
fn measure_until(node: &Node, p: &ChainParams, family: u8, from_range: u64, most: usize, until: Option<Instant>) -> bool {
    let tip = tip_of(node, p);
    let mut settled = tip.saturating_sub(SETTLED) as u64;
    // Blocks, the coins they spend and the ARCADE chain's blobs are made from the chain itself: as far as it is settled.
    // An index journal no further than the index has journaled. (Until 2026-11-14 the coins family was measured as a
    // journal, found none, and was never cut.)
    if !from_chain(family) {
        let Some((_, to)) = journal_span(node, p, family) else { return false };
        settled = settled.min(to as u64);
    }
    // Read outside the lock (the fraud watch and the status read the cuts meanwhile); kept only if nobody else
    // measured this family in between.
    let (done, part) = {
        let mut cuts = CUTS.lock().unwrap();
        let cut = cuts.entry((p.chain_no, family)).or_default();
        if cut.part.is_none() && (cut.ranges.len() as u64) < from_range {
            cut.ranges.resize(from_range as usize, 0);
        }
        (cut.ranges.len() as u64, cut.part)
    };
    // Ranges measured before (a restart): their sums are kept beside the roots (S2 in the 2026-11-27 scan; until then
    // every restart read each family of each earning chain again from block 0 just to add up sizes).
    let jstart = journal_start(node, p, family);
    let mut kept = Vec::new();
    if part.is_none() {
        loop {
            let i = done + kept.len() as u64;
            let last = i * RANGE + RANGE - 1;
            if last > settled {
                break;
            }
            match last_id(node, p, last).and_then(|id| kept_sum(node, p, family, i, jstart, &id)) {
                Some(sum) => kept.push(sum),
                None => break,
            }
        }
    }
    let from = done + kept.len() as u64;
    let mut units = Units::new(node, p, family);
    let t = tally(from, part, settled, most, until, |h| units.get(h as u32).map(|b| b.len() as u64));
    for (k, sum) in t.ranges.iter().enumerate() {
        let i = from + k as u64;
        if let Some(id) = last_id(node, p, i * RANGE + RANGE - 1) {
            keep_sum(node, p, family, i, jstart, &id, *sum);
        }
    }
    let mut cuts = CUTS.lock().unwrap();
    let cut = cuts.entry((p.chain_no, family)).or_default();
    if cut.ranges.len() as u64 == done && cut.part == part {
        cut.ranges.extend(&kept);
        cut.ranges.extend(&t.ranges);
        cut.part = t.part;
    }
    t.more
}

/// Where a family's units start being real records: an index journal's first height (records before it are the empty
/// record), 0 for the families made from the chain. Part of a kept sum's key, so an index installed again from
/// another height is measured again.
fn journal_start(node: &Node, p: &ChainParams, family: u8) -> u32 {
    if from_chain(family) {
        return 0;
    }
    journal_span(node, p, family).map(|s| s.0).unwrap_or(0)
}

fn sum_key(p: &ChainParams, family: u8, range: u64, jstart: u32, id: &str) -> Vec<u8> {
    format!("segsum:{}:{family}:{range}:{jstart}:{id}", p.chain_no).into_bytes()
}

/// A range's measured bytes, kept under the id of its last block (another chain there: measured again).
fn kept_sum(node: &Node, p: &ChainParams, family: u8, range: u64, jstart: u32, id: &str) -> Option<u64> {
    let raw = node.app.store.read(|r| r.get(arcade_app::META, &sum_key(p, family, range, jstart, id))).ok()??;
    Some(u64::from_le_bytes(raw.as_slice().try_into().ok()?))
}

fn keep_sum(node: &Node, p: &ChainParams, family: u8, range: u64, jstart: u32, id: &str, sum: u64) {
    let _ = node.app.store.write(|w| w.put(arcade_app::META, &sum_key(p, family, range, jstart, id), &sum.to_le_bytes()));
}

/// What one measuring call added up: whole ranges, the range it stopped in (next height, bytes so far), and whether
/// some are left.
#[derive(Debug, PartialEq)]
struct Tally {
    ranges: Vec<u64>,
    part: Option<(u64, u64)>,
    more: bool,
}

/// Unit sizes added up from range `done` on (or from `part` within it), at most `most` ranges, none past `settled`,
/// stopping at `until`. `size` is a unit's bytes (None: not here, so nothing past it is measured now).
fn tally(done: u64, part: Option<(u64, u64)>, settled: u64, most: usize, until: Option<Instant>, mut size: impl FnMut(u64) -> Option<u64>) -> Tally {
    let mut out = Tally { ranges: Vec::new(), part, more: true };
    for i in done..done.saturating_add(most as u64) {
        let last = i * RANGE + RANGE - 1;
        if last > settled {
            out.more = false;
            return out;
        }
        let (mut h, mut sum) = out.part.filter(|(h, _)| (i * RANGE..=last).contains(h)).unwrap_or((i * RANGE, 0));
        while h <= last {
            if until.is_some_and(|u| Instant::now() >= u) {
                out.part = Some((h, sum));
                return out;
            }
            let Some(b) = size(h) else {
                out.part = Some((h, sum));
                out.more = false;
                return out;
            };
            sum += b;
            h += 1;
        }
        out.ranges.push(sum);
        out.part = None;
    }
    out
}

/// A catalog round's measuring time, shared by the families with ranges left (S1 in the 2026-11-27 scan: 50 ranges a
/// family in one round kept the round, and the sealing after it, waiting for over 25 minutes on a hard disk).
const MEASURE_BUDGET: Duration = Duration::from_secs(2);

/// The segments a family of `p` is cut into so far, by the catalog's size.
pub fn spans(c: u16, family: u8, full: u64) -> Vec<Span> {
    CUTS.lock().unwrap().get(&(c, family)).map(|cut| segment::cut(&cut.ranges, full)).unwrap_or_default()
}

/// [`spans`] from height `first` (a range's start) on: [`UNIT_CANON`] is cut on from where its family's listed segments
/// end.
pub fn spans_from(c: u16, family: u8, full: u64, first: u64) -> Vec<Span> {
    CUTS.lock().unwrap().get(&(c, family)).map(|cut| segment::cut_from(&cut.ranges, (first / RANGE) as usize, full)).unwrap_or_default()
}

/// A segment's (bytes, root), made from the stored units (and kept).
pub fn root_of(node: &Node, p: &ChainParams, family: u8, first: u64, last: u64) -> Option<(u64, Hash)> {
    // Ord rows an older release wrote past the chain's pack height are per-inscription where every packed index has
    // packs: no root of them, so this arcade neither seals, offers nor judges those segments until its ord index is
    // rebuilt from that height (arcade_ledger::ord::packed_rows_ok; review of #91, point 5).
    if family == segment::FAMILY_ORD && !arcade_ledger::ord::packed_rows_ok(&node.chain, p, last) {
        static TOLD: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());
        if TOLD.lock().unwrap_or_else(|e| e.into_inner()).insert(p.chain_no) {
            let h = arcade_ledger::ordpack::packs_from(p).unwrap_or(0);
            // Once in the log; the operator reads it on the chain's ord index row (crate::chains::before_packs).
            eprintln!("arc: {} ord: this arcade's ord index went past block {h} before it recorded packs (an older release built it), so its ord segments from {h} are not sealed or judged here; remove and add the {} inscription index to keep and seal its rows from block {h}", p.key, p.name);
        }
        return None;
    }
    if let Some(hit) = cut_root(p, family, first, last) {
        return Some(hit);
    }
    // One root is made at a time (2026-11-22: the catalog and the fraud watch made the same roots at once after a
    // restart); whoever waited finds it made.
    static MAKING: Mutex<()> = Mutex::new(());
    let _one = MAKING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hit) = cut_root(p, family, first, last) {
        return Some(hit);
    }
    let last_id = last_id(node, p, last);
    if let Some(hit) = last_id.as_deref().and_then(|id| kept_root(node, p, family, first, last, id)) {
        CUTS.lock().unwrap().entry((p.chain_no, family)).or_default().roots.insert(first, (last, hit.0, hit.1));
        return Some(hit);
    }
    let mut sizes = Vec::with_capacity((last - first + 1) as usize);
    let mut r = Rooter::new();
    let mut slice = std::time::Instant::now();
    let mut units = Units::new(node, p, family);
    for h in first..=last {
        let u = units.get(h as u32)?;
        sizes.push(u.len() as u64);
        r.push(&u);
        // A short rest every MAKE_SLICE: reading the units takes locks link threads wait on (the ARCADE chain's own,
        // for its blocks), and a thread taking one thousands of times a second starved them for seconds (2026-11-22:
        // the GX10's links ended one after another while its catalog and fraud watch remade every root).
        if slice.elapsed() >= MAKE_SLICE {
            std::thread::sleep(MAKE_REST);
            slice = std::time::Instant::now();
        }
    }
    r.push(&segment::table(&sizes));
    let (root, bytes) = r.finish().ok()?;
    CUTS.lock().unwrap().entry((p.chain_no, family)).or_default().roots.insert(first, (last, bytes, root));
    if let Some(id) = last_id {
        keep_root(node, p, family, first, last, &id, bytes, root);
    }
    Some((bytes, root))
}

/// Work between rests while a root is made, and the rest.
const MAKE_SLICE: std::time::Duration = std::time::Duration::from_millis(20);
const MAKE_REST: std::time::Duration = std::time::Duration::from_millis(5);

fn cut_root(p: &ChainParams, family: u8, first: u64, last: u64) -> Option<(u64, Hash)> {
    let (l, bytes, root) = CUTS.lock().unwrap().get(&(p.chain_no, family)).and_then(|c| c.roots.get(&first).copied())?;
    (l == last).then_some((bytes, root))
}

/// The id of block `last`: roots kept on disk are kept under it, so a chain that reorganized below it never gets back
/// the root of blocks it no longer has.
fn last_id(node: &Node, p: &ChainParams, last: u64) -> Option<String> {
    let id = if crate::arcsvc::runs(p) { crate::arcsvc::id_at(last)? } else { node.chain.hash_at(p.chain_no, u32::try_from(last).ok()?).ok()?? };
    Some(hex::encode(id.0))
}

/// Roots made here, kept on disk (META `segroot:<chain>:<family>:<first>:<last>:<last block id>`): a restart used to
/// remake every listed segment's root from its blocks.
fn root_key(p: &ChainParams, family: u8, first: u64, last: u64, id: &str) -> Vec<u8> {
    format!("segroot:{}:{family}:{first}:{last}:{id}", p.chain_no).into_bytes()
}

fn kept_root(node: &Node, p: &ChainParams, family: u8, first: u64, last: u64, id: &str) -> Option<(u64, Hash)> {
    let raw = node.app.store.read(|r| r.get(arcade_app::META, &root_key(p, family, first, last, id))).ok()??;
    let v: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let root: Hash = hex::decode(v["root"].as_str()?).ok()?.try_into().ok()?;
    Some((v["bytes"].as_u64()?, root))
}

/// A family's heights `first..=last` now read other bytes (a merge-mined block's listed form taken over,
/// crate::arcfraud::adopt_listed): its root made here (kept on disk, and in memory) goes, and the family's cut is
/// measured again (its range sizes may have changed: the sums kept on disk for its ranges go too, or the measuring
/// would take them back as they were).
pub fn forget_roots(node: &Node, p: &ChainParams, family: u8, first: u64, last: u64) {
    let jstart = journal_start(node, p, family);
    let mut keys: Vec<Vec<u8>> = (first / RANGE..=last / RANGE).filter_map(|i| Some(sum_key(p, family, i, jstart, &last_id(node, p, i * RANGE + RANGE - 1)?))).collect();
    keys.extend(last_id(node, p, last).map(|id| root_key(p, family, first, last, &id)));
    let _ = node.app.store.write(|w| {
        for k in &keys {
            w.del(arcade_app::META, k)?;
        }
        Ok(())
    });
    // After the kept ones are gone: a measuring or a root made meanwhile is from the cut as it was.
    CUTS.lock().unwrap().remove(&(p.chain_no, family));
}

fn keep_root(node: &Node, p: &ChainParams, family: u8, first: u64, last: u64, id: &str, bytes: u64, root: Hash) {
    let v = serde_json::json!({"bytes": bytes, "root": hex::encode(root)}).to_string();
    let _ = node.app.store.write(|w| w.put(arcade_app::META, &root_key(p, family, first, last, id), v.as_bytes()));
}

/// The listed chains of `net` this arcade keeps in full, as listed for the block at `height` (the next block's: a
/// chain listed from a rules version is offered, sealed and watched from its height on).
pub fn kept(node: &Node, net: &Net, height: u64) -> Vec<&'static ChainParams> {
    net.listed_at(height)
        .filter_map(|k| match crate::arcsvc::defined().filter(|d| d.key == k) {
            // The ARCADE chain itself, while it runs here.
            Some(d) => crate::arcsvc::runs(d).then_some(d),
            None => node.chain_params(k).filter(|p| node.mode_of(p.key).as_deref() == Some("full") && crate::chains::kept(node, p)),
        })
        .collect()
}

/// One round of the "arc catalog" thread: sealing starts first (on its own thread: it doesn't use the measured cuts,
/// seal_work), then the round measures within its time, attests and offers. 2026-11-27: with measuring first, an
/// ARCADE chain installed at runtime sealed nothing for 25+ minutes while the first round measured.
///
/// While a chain installs (install_holding), neither sealing nor measuring starts: both read the disks
/// hard, and an install comes first (S3 in the 2026-11-27 scan: load 70 on 8 cores, a timed install past its limit).
/// A sealing run under way stops at its next batch. The round still attests and offers what it has.
pub fn catalog_round(node: &Node, net: &Net, reg: &Registry, weight: u64, height: u64) {
    let hold = install_holding(node);
    STATE.lock().unwrap().install = hold.map(|p| p.name.to_string());
    // Seal as you go: sealing always runs. While a chain installs or builds its
    // indexes, only the journal families seal (auto_seal_with leaves the blocks and coins for later, as before:
    // unsealing old blocks under an index build slowed it to a block a second); measuring still waits.
    auto_seal_with(node, net, reg.catalog(), height, true);
    round(node, net, reg, weight, height, hold.is_none());
}

/// Wakes the "arc catalog" thread early: a segment's worth is ready to seal (crate::sealflow).
static KICK: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());

pub fn kick() {
    *KICK.0.lock().unwrap() = true;
    KICK.1.notify_all();
}

/// The catalog thread's rest between rounds: `d`, or less when kicked.
pub fn nap(d: Duration) {
    let g = KICK.0.lock().unwrap();
    let (mut g, _) = KICK.1.wait_timeout_while(g, d, |k| !*k).unwrap();
    *g = false;
}

/// The chain whose install holds sealing back (crate::chains::install_hold). The ARCADE chain only while it is really
/// behind: "caught up" drops for a moment at each new block a peer tells of, and a run stopped each time would barely
/// seal (crate::arcsvc::answers, caught up or a moment ago).
fn install_holding(node: &Node) -> Option<&'static ChainParams> {
    crate::chains::install_hold(node).filter(|(_, h)| *h != crate::chains::Hold::Arcade || crate::arcsvc::answers().is_none()).map(|h| h.0).or_else(|| extras_building(node))
}

/// Every chain installing or building its indexes now: only these chains' own blocks and
/// coins wait for it; the other chains go on sealing in the background, at the lowest priority.
fn holding_chains(node: &Node) -> Vec<u16> {
    let mut v: Vec<u16> = crate::chains::install_hold(node)
        .filter(|(_, h)| *h != crate::chains::Hold::Arcade || crate::arcsvc::answers().is_none())
        .map(|h| h.0.chain_no)
        .into_iter()
        .collect();
    v.extend(extras_building_all(node).iter().map(|p| p.chain_no));
    v
}

/// Whether chain `c`'s blocks and coins wait for its own install or index build (crate::sealflow shows it).
pub fn blocks_held(node: &Node, c: u16) -> bool {
    holding_chains(node).contains(&c)
}

/// How far an index may be behind its chain's tip and still count as caught up (a few blocks arrive while it folds).
const EXTRAS_SLACK: u32 = 100;

/// A kept coin whose indexes are still being built (in bulk, or catching up to its tip): sealing and measuring wait
/// for them too, not only for its blocks. 2026-11-28: with Earn really on, node 9 sealed and pruned Pepecoin blocks
/// from the moment the blocks were in, and its ord build, reading old transactions back by unsealing them while
/// sealing took every core, fell to one block a second (the same build without sealing: every extra in 3.05 h).
fn extras_building(node: &Node) -> Option<&'static ChainParams> {
    extras_building_all(node).into_iter().next()
}

/// Every kept coin whose indexes are still being built ([`extras_building`]'s, all of them).
fn extras_building_all(node: &Node) -> Vec<&'static ChainParams> {
    let mut ps: Vec<&'static ChainParams> = node.extra.lock().unwrap().values().filter(|r| !r.paused.load(std::sync::atomic::Ordering::Relaxed)).map(|r| r.params).collect();
    if crate::homeinst::installed() {
        ps.push(node.params);
    }
    ps.into_iter()
        .filter(|p| {
            let c = p.chain_no;
            if crate::ixinitsvc::building(c) {
                return true;
            }
            let tip = node.chain.tip(c).ok().flatten().map(|t| t.height).unwrap_or(0);
            node.chain.indexers_for(c).iter().any(|ix| behind(node.chain.indexed_to(c, ix).ok().flatten(), tip))
        })
        .collect()
}

/// Whether an index folded in to `at` (None: not started, so nothing to wait for) is behind a tip at `tip`.
fn behind(at: Option<u32>, tip: u32) -> bool {
    at.is_some_and(|at| at.saturating_add(EXTRAS_SLACK) < tip)
}

/// One round: measure, then offer the next segment of each kept chain nobody offered, and
/// attest every waiting entry this arcade made the same root for. `catalog` is the chain's
/// now; `weight` this arcade's draw weight; `height` the next block's.
pub fn round(node: &Node, net: &Net, reg: &Registry, weight: u64, height: u64, measuring_on: bool) {
    let catalog = reg.catalog();
    let me = node.identity.verifying_key().to_bytes();
    // Items the chain is past: an entry for heights already listed or no longer next, an
    // attestation of an entry that no longer waits (and isn't waiting here either).
    let stale: Vec<Item> = waiting()
        .into_iter()
        .filter(|i| match i {
            Item::CatalogEntry(e) => {
                catalog.next(&e.chain, e.family) > e.first
                    && !catalog.all_waiting().any(|(_, o)| o.entry.chain == e.chain && o.entry.family == e.family && o.entry.first == e.first)
                    // An entry that would take a listed segment's place (rules version 10) waits while it still may.
                    && !catalog.spans(&e.chain, e.family).any(|(f, l, x)| f == e.first && l == e.last && x.is_some_and(|x| x.id != e.segment(net) && reg.may_supersede(&x.id, height)))
            }
            Item::Attest(a) => catalog.waiting(&a.segment).is_none() && !waiting().iter().any(|w| matches!(w, Item::CatalogEntry(e) if e.segment(net) == a.segment)),
            // (The rest: judge_again. They were all dropped here, once a minute, this arcade's proofs with them.)
            _ => false,
        })
        .collect();
    forget(&stale);
    let mut more = false;
    let mut measuring = None;
    // Only chains this arcade earns on (and the ARCADE chain itself): measuring a family reads every unit's bytes from
    // block 0, again after every start (the cuts are kept in memory only), which on a large chain kept on a hard disk
    // (Bitcoin, 2 TB) keeps the disk busy for hours and starves every other chain's sync. Earn ARCADE switched off for
    // a chain means it is neither measured, offered nor attested here.
    let todo: Vec<(&'static ChainParams, u8)> =
        kept(node, net, height).into_iter().filter(|p| crate::arcsvc::runs(p) || earn_on(node, p.key)).flat_map(|p| families(node, p, net, height).into_iter().map(move |f| (p, f))).collect();
    // The round's measuring time, shared: each family gets an even share of what is left, so time a caught-up family
    // doesn't use goes to the ones after it.
    let end = Instant::now() + MEASURE_BUDGET;
    for (k, &(p, family)) in todo.iter().enumerate() {
        let share = end.saturating_duration_since(Instant::now()) / (todo.len() - k) as u32;
        // A merge-mined chain's blocks from rules version 10: canonical units, cut on from the listed segments' end.
        let unit = unit_kind(net, p, family, height);
        let next = catalog.next(p.key, family);
        let from_range = if unit == UNIT_CANON { next / RANGE } else { 0 };
        if measuring_on && measure_until(node, p, unit, from_range, usize::MAX, Some(Instant::now() + share)) {
            more = true;
            measuring.get_or_insert_with(|| format!("{} {}", p.name, family_name(family)));
        }
        if weight == 0 {
            continue;
        }
        // Attest what matches our own root, made in the entry's own form.
        for (id, cand) in catalog.all_waiting() {
            let e = &cand.entry;
            if e.chain != p.key || e.family != family || cand.behind.contains(&me) {
                continue;
            }
            // One that can't be confirmed any more: a raw entry of a merge-mined chain's blocks from version 10, an ord
            // entry from before its chain's packed rows were listed from version 12. Nor one with packed rows before
            // they are listed (segment::ord_rows_wait).
            if catalog.stale(cand, height) || segment::ord_rows_wait(net, p.key, family, e.last, height) {
                continue;
            }
            // Never behind two entries for the same heights.
            if catalog.all_waiting().any(|(_, o)| o.entry.chain == e.chain && o.entry.family == e.family && o.entry.first == e.first && o.behind.contains(&me) && !catalog.stale(o, height)) {
                continue;
            }
            if root_of(node, p, listed_kind(family, cand.canon), e.first, e.last) == Some((e.bytes, e.root)) {
                let mut a = Attest { segment: *id, attester: me, sig: [0; 64] };
                a.sig = block::sign(&node.identity, &a.message(net));
                add(Item::Attest(a));
            }
        }
        // Rules version 10: a listing that another entry of its heights may take the place of (a raw merge-mined one no
        // one holds), offered as this arcade makes it.
        offer_replacements(node, net, reg, p, family, unit, &me, height);
        offer_next(node, net, catalog, p, family, unit, &me, height);
    }
    BUSY.store(more, std::sync::atomic::Ordering::Relaxed);
    STATE.lock().unwrap().measuring = measuring;
}

/// Blocks another arcade's entry may wait for its attestations before this arcade offers its own beside it when the
/// roots differ (about an hour). An entry the others agree with is confirmed long before that, also when it is
/// this arcade's own copy that differs.
const RIVAL_WAIT: u64 = 24;

/// Whether the entries waiting for the heights from `first` of this line leave nothing to offer here: this arcade stands
/// behind one of them, or another's was offered only lately ([`RIVAL_WAIT`]).
fn left_to_others(catalog: &Catalog, chain: &str, family: u8, first: u64, me: &block::Key, height: u64) -> bool {
    let of_line = |e: &CatalogEntry| e.chain == chain && e.family == family && e.first == first;
    let waiting: Vec<_> = catalog.all_waiting().map(|x| x.1).filter(|o| of_line(&o.entry) && !catalog.stale(o, height)).collect();
    waiting.iter().any(|o| o.behind.contains(me)) || waiting.iter().map(|o| o.at[0]).min().is_some_and(|at| height < at.saturating_add(RIVAL_WAIT))
}

/// Whether an entry with this very segment (its heights, bytes and root) waits already.
fn waits_with(catalog: &Catalog, chain: &str, family: u8, (first, last): (u64, u64), made: (u64, Hash), height: u64) -> bool {
    catalog.all_waiting().any(|(_, o)| {
        let e = &o.entry;
        e.chain == chain && e.family == family && (e.first, e.last) == (first, last) && (e.bytes, e.root) == made && !catalog.stale(o, height)
    })
}

/// Offer the next segment of `family` of `p` as this arcade makes it, unless it stands behind an entry for those heights
/// or one with the same root waits. Beside one with another root this arcade's own goes after [`RIVAL_WAIT`] blocks (the
/// chain takes one entry a key).
#[allow(clippy::too_many_arguments)]
fn offer_next(node: &Node, net: &Net, catalog: &Catalog, p: &ChainParams, family: u8, unit: u8, me: &block::Key, height: u64) {
    let next = catalog.next(p.key, family);
    if left_to_others(catalog, p.key, family, next, me, height) {
        return;
    }
    // An ord line with packs is cut on from its listed segments too: one listed before its packed rows were (rules
    // version 12) keeps its heights when it is replaced, and those needn't be where a cut from block 0 ends.
    let on = unit == UNIT_CANON || family == segment::FAMILY_ORD && arcade_chain::params::ord_packs_from(p.key).is_some();
    let cut = if on { spans_from(p.chain_no, unit, catalog.segment_bytes(), next) } else { spans(p.chain_no, family, catalog.segment_bytes()) };
    let Some(span) = cut.into_iter().find(|s| s.first == next) else { return };
    // Packed rows wait for the rules version they are listed from.
    if segment::ord_rows_wait(net, p.key, family, span.last, height) {
        return;
    }
    let Some((bytes, root)) = root_of(node, p, unit, span.first, span.last) else { return };
    if waits_with(catalog, p.key, family, (span.first, span.last), (bytes, root), height) {
        return;
    }
    let mut e = CatalogEntry { chain: p.key.to_string(), family, first: span.first, last: span.last, bytes, manifest: [0; 32], root, poster: *me, sig: [0; 64] };
    e.sig = block::sign(&node.identity, &e.message(net));
    add(Item::CatalogEntry(e));
}

/// Listings a replacement is offered for in one round, at most (each may be a root made from 16 MiB of units; the rest
/// wait for the next rounds).
const REPLACEMENTS_PER_ROUND: usize = 2;

/// Rules version 10 (docs/ARC-ROOTS.md): for each listing of `family` of `p` that another entry of its heights may take
/// the place of now (registry::Registry::may_supersede: a raw merge-mined one no one holds; from rules version 12 an ord
/// one from before its chain's packed rows were listed), the root of its heights
/// as this arcade makes it (in `unit`s: canonical for a merge-mined chain's blocks), offered when it differs and the
/// entries that wait for those heights leave room for it, as in [`offer_next`]. Listings whose root comes out the
/// same are remembered and not made again.
#[allow(clippy::too_many_arguments)]
fn offer_replacements(node: &Node, net: &Net, reg: &Registry, p: &ChainParams, family: u8, unit: u8, me: &block::Key, height: u64) {
    static SAME: Mutex<BTreeSet<Hash>> = Mutex::new(BTreeSet::new());
    let catalog = reg.catalog();
    let mut offered = 0;
    for (first, last, l) in catalog.spans(p.key, family) {
        if offered >= REPLACEMENTS_PER_ROUND {
            return;
        }
        let Some(l) = l else { continue };
        if !reg.may_supersede(&l.id, height) || SAME.lock().unwrap().contains(&l.id) {
            continue;
        }
        if left_to_others(catalog, p.key, family, first, me, height) {
            continue;
        }
        // Ours waits for a block already.
        if waiting().iter().any(|i| matches!(i, Item::CatalogEntry(e) if e.chain == p.key && e.family == family && e.first == first && e.poster == *me)) {
            continue;
        }
        let Some((bytes, root)) = root_of(node, p, unit, first, last) else { continue };
        if (bytes, root) == (l.entry.bytes, l.entry.root) {
            SAME.lock().unwrap().insert(l.id);
            continue;
        }
        if waits_with(catalog, p.key, family, (first, last), (bytes, root), height) {
            continue;
        }
        let mut e = CatalogEntry { chain: p.key.to_string(), family, first, last, bytes, manifest: [0; 32], root, poster: *me, sig: [0; 64] };
        e.sig = block::sign(&node.identity, &e.message(net));
        if add(Item::CatalogEntry(e)) {
            offered += 1;
            let form = if unit == UNIT_CANON { " in canonical form" } else { "" };
            eprintln!("arc: {} {} {first}..={last}: its listing may be replaced; offered{form} as made here", p.name, family_name(family));
        }
    }
}

/// Bytes free on the disk holding `path` (Linux, macOS and Windows alike).
fn free_bytes(path: &std::path::Path) -> Option<u64> {
    crate::diskfree::space(path).map(|(_, free)| free)
}



/// What automatic sealing is waiting on, when it isn't sealing (shown in the cards).
static SEAL_NOTE: Mutex<String> = Mutex::new(String::new());

pub fn seal_note() -> String {
    SEAL_NOTE.lock().unwrap().clone()
}

/// What the automatic sealer found at its last round, for the state code.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sealer {
    /// No round yet.
    NotYet,
    /// Nothing settled is left to seal.
    CaughtUp,
    /// Work is left: the next round's run goes on with it.
    Queued,
    /// Waiting for disk space (SEAL_NOTE says where).
    Space,
    /// The last run failed (SEAL_NOTE says why); the next round tries again.
    Failed,
}

/// The sealer's last finding, the family the catalog round was measuring when its time ran out, and the chain whose
/// install holds sealing and measuring back.
struct State {
    sealer: Sealer,
    measuring: Option<String>,
    install: Option<String>,
    /// Coins kept here in full with Earn ARCADE switched off (their names): the sealer skips them, so "caught up"
    /// alone would read as if they were sealed.
    off: Vec<String>,
}

static STATE: Mutex<State> = Mutex::new(State { sealer: Sealer::NotYet, measuring: None, install: None, off: Vec::new() });

/// A fresh start (the ARCADE chain started or was installed again): nothing found yet.
pub fn reset_state() {
    *STATE.lock().unwrap() = State { sealer: Sealer::NotYet, measuring: None, install: None, off: Vec::new() };
}

/// Earn ARCADE's state as a stable code and a sentence (shown by arc.earn, arc.sealing and arc.replicas), so a person
/// or an agent can tell working from waiting from stuck with one call. Fields are added, never renamed.
pub fn earn_state() -> serde_json::Value {
    let (sealer, measuring, install, off) = {
        let st = STATE.lock().unwrap();
        (st.sealer, st.measuring.clone(), st.install.clone(), st.off.clone())
    };
    let busy = crate::arcseal::sealing().map(|b| b.0);
    let (code, mut why) = state_of(busy.as_deref(), install.as_deref(), sealer, measuring.as_deref(), &seal_note());
    if code == "idle" {
        if let Some(n) = off_note(&off) {
            why = format!("{why} ({n})");
        }
    }
    serde_json::json!({"code": code, "why": why, "measuring": measuring.is_some(), "waiting_for": install, "earn_off": off})
}

/// [`earn_state`] for one coin (arc.earn): with Earn ARCADE switched off for it, that is its state, whatever the sealer
/// is doing for the others ("caught up" read as if it were sealed; 2026-11-28, a test run left it off and waited hours).
pub fn earn_state_for(on: bool, name: &str) -> serde_json::Value {
    let mut v = earn_state();
    if !on {
        v["code"] = "earn_off".into();
        v["why"] = format!("Earn ARCADE is off for {name}: none of it is sealed or measured (arc.earn with on: true switches it on)").into();
    }
    v
}

/// The coins kept in full with Earn ARCADE off, as a note beside "caught up" (None: none).
fn off_note(off: &[String]) -> Option<String> {
    match off {
        [] => None,
        [one] => Some(format!("Earn ARCADE is off for {one}: it isn't sealed")),
        _ => Some(format!("Earn ARCADE is off for {}: they aren't sealed", off.join(", "))),
    }
}

/// The state code from its parts: the sealing run under way (its label), the chain whose install holds sealing back,
/// the sealer's last finding, the family still being measured, and the sealer's note. In this order: sealing,
/// waiting_install, waiting_space, seal_failed, queued, measuring, starting, idle.
fn state_of(sealing: Option<&str>, install: Option<&str>, sealer: Sealer, measuring: Option<&str>, note: &str) -> (&'static str, String) {
    if let Some(what) = sealing {
        return ("sealing", format!("sealing {what}"));
    }
    if let Some(name) = install {
        return ("waiting_install", format!("waiting for {name} to finish installing or building its indexes (or catching up): installs and index builds come first, then sealing and measuring"));
    }
    match sealer {
        Sealer::Space => return ("waiting_space", note.to_string()),
        Sealer::Failed => return ("seal_failed", format!("{note}; tried again at the next round")),
        Sealer::Queued => return ("queued", "more is settled to seal: the next round's run goes on with it (within a minute)".into()),
        Sealer::NotYet | Sealer::CaughtUp => {}
    }
    if let Some(what) = measuring {
        return ("measuring", format!("measuring the catalog's ranges of {what} (a little every round, before segments can be offered)"));
    }
    if sealer == Sealer::NotYet {
        return ("starting", "the first catalog round hasn't run yet".into());
    }
    ("idle", "caught up: nothing settled is left to seal or measure".into())
}

// ---------------- Earn ARCADE (docs/ARCADECHAIN.md §14.17) ----------------

fn earn_key(chain: &str) -> Vec<u8> {
    format!("arc_earn:{chain}").into_bytes()
}

/// Whether Earn ARCADE is on for this coin: off until the operator switches it on (SadFrog 2026-12-17: "default sealing
/// should be off and be easy to turn on when/if ready - this would be kinder to smaller computers"). It was on by default
/// for every coin kept in full from 2026-11-15; arcades from then keep what they had ([`keep_earn_as_it_was`]).
pub fn earn_on(node: &Node, chain: &str) -> bool {
    node.app.store.read(|r| r.get(arcade_app::META, &earn_key(chain))).ok().flatten().is_some_and(|v| v == b"1")
}

/// Set once [`keep_earn_as_it_was`] has run on this arcade.
const EARN_DEFAULT_OFF: &[u8] = b"arc_earn_default_off";

/// Once, at the first start of a version with Earn ARCADE off by default: every coin this arcade already keeps in full
/// with its switch never touched was earning under the old default (on), so it is switched on by name and goes on
/// sealing as before. Coins installed from then on start off. A new arcade keeps nothing yet, so nothing is switched on.
/// `saved`: the installed chains' keys and modes (chains::saved), read before any of them starts.
pub fn keep_earn_as_it_was(node: &Node, saved: &[(String, String)]) {
    if node.app.store.read(|r| r.get(arcade_app::META, EARN_DEFAULT_OFF)).ok().flatten().is_some() {
        return;
    }
    let untouched = |k: &str| node.app.store.read(|r| r.get(arcade_app::META, &earn_key(k))).ok().flatten().is_none();
    let home = (crate::homeinst::installed() && node.home_mode == "full").then_some(node.params.key);
    let kept = earned_before(saved, home, untouched);
    for k in &kept {
        let _ = set_earn(node, k, true);
    }
    let _ = node.app.store.write(|w| w.put(arcade_app::META, EARN_DEFAULT_OFF, b"1"));
    if !kept.is_empty() {
        let _ = node.app.event("chains", &format!("Earn ARCADE is now off by default for coins installed from here on; kept on for {} (on before)", kept.join(", ")));
    }
}

/// The coins that were earning under the old default: kept in full (the saved chains, and the home chain when it is
/// installed in full, `home`), their switch never touched.
fn earned_before(saved: &[(String, String)], home: Option<&str>, untouched: impl Fn(&str) -> bool) -> Vec<String> {
    let mut kept: Vec<String> = saved.iter().filter(|(_, m)| m == "full").map(|(k, _)| k.clone()).chain(home.map(String::from)).collect();
    kept.dedup();
    kept.retain(|k| untouched(k));
    kept
}

/// chains.remove: the coin's Earn ARCADE switch goes with it, so installing it again starts at the default (off).
pub fn forget_earn(node: &Node, chain: &str) {
    let _ = node.app.store.write(|w| w.del(arcade_app::META, &earn_key(chain)));
}

pub fn set_earn(node: &Node, chain: &str, on: bool) -> Result<(), String> {
    node.app.store.write(|w| w.put(arcade_app::META, &earn_key(chain), if on { b"1" } else { b"0" })).map_err(|e| e.to_string())
}

/// Free space a seal needs beyond the segment itself (its working copy and the sealed file
/// exist side by side for a moment, then the plain blocks go).
const FREE_FLOOR: u64 = 2_000_000_000;

/// Earn ARCADE: for each kept coin switched on, and always for the ARCADE chain itself (sealing it is not an option,
/// §14.17), every settled unit is sealed as it comes, block by block (Martin 2026-11-12), from block 0 up: into the
/// family's open segment (arcseal::Open). Once a segment is closed into sealed/, the plain copies of its heights are
/// pruned so the sealed copy is the database's only copy (reads unseal it, arcseal::reader); never before, so an open
/// segment that is lost or set aside costs no data. When a range ends with a full segment's bytes in, the table goes on the end
/// and the segment becomes a replica to register. Blocks first, then each index, per coin; one run at a time, in the
/// background.
pub fn auto_seal(node: &Node, net: &Net, catalog: &Catalog, height: u64) {
    auto_seal_with(node, net, catalog, height, false);
}

/// [`auto_seal`]; `yield_to_installs`: the run stops at its next batch once a chain is installing (the catalog
/// round's; the genesis list's sealing goes on regardless, its window closes).
fn auto_seal_with(node: &Node, net: &Net, catalog: &Catalog, height: u64, yield_to_installs: bool) {
    if crate::arcseal::sealing().is_some() {
        return;
    }
    // Every chain and family with work this round, each in turn: the ARCADE chain has newly settled blocks almost
    // every round, and taking only the first with work starved the families after it.
    let kept_here = kept(node, net, height);
    STATE.lock().unwrap().off = kept_here.iter().filter(|p| !crate::arcsvc::runs(p) && !earn_on(node, p.key)).map(|p| p.name.to_string()).collect();
    // Seal as you go, for every coin with Earn ARCADE on (off by default: the operator's switch turns it on per coin, and a coin switched off is neither sealed nor pruned for sealing here). While a
    // chain installs or builds its indexes (holding_chains), its own blocks and coins wait as before and its journal
    // families seal; the other chains seal everything meanwhile.
    let holding: Vec<u16> = if yield_to_installs { holding_chains(node) } else { Vec::new() };
    let holding = &holding;
    let mut work: Vec<(&'static ChainParams, u8)> = kept_here
        .into_iter()
        .filter(|p| crate::arcsvc::runs(p) || earn_on(node, p.key))
        .flat_map(|p| {
            families_sealed(node, p, net, height)
                .into_iter()
                .filter(move |f| !(blocks_like(*f) && holding.contains(&p.chain_no)))
                // A chain being moved or compacted seals nothing (its prunes would go to the old copy and come back
                // with the new one).
                .filter(|_| !crate::chaindrive::moving(p.key))
                .filter(|f| crate::sealflow::may_try(p.key, *f))
                .filter(|f| seal_work(node, net, p, *f).is_some_and(|(next, settled)| next <= settled))
                .map(move |f| (p, f))
        })
        .collect();
    // The family with the most data waiting first; coins still just before their blocks.
    work.sort_by_key(|(p, f)| std::cmp::Reverse(crate::sealflow::waiting_of(p.key, *f)));
    let work = coins_first(work, |p| p.key);
    let Some(&(p0, f0)) = work.first() else {
        *SEAL_NOTE.lock().unwrap() = String::new();
        STATE.lock().unwrap().sealer = Sealer::CaughtUp;
        return;
    };
    if free_bytes(&node.home.join("arc")).is_some_and(|f| f < FREE_FLOOR) {
        *SEAL_NOTE.lock().unwrap() = format!("waiting for disk space to seal {} {}", p0.name, family_name(f0));
        STATE.lock().unwrap().sealer = Sealer::Space;
        return;
    }
    *SEAL_NOTE.lock().unwrap() = String::new();
    STATE.lock().unwrap().sealer = Sealer::Queued;
    let (n, net, full) = (node.self_arc(), *net, catalog.segment_bytes());
    crate::arcseal::set_sealing(Some((format!("{} {}", p0.key, family_name(f0)), 0, 0)));
    let _ = std::thread::Builder::new().name("arc sealing".into()).spawn(move || {
        // Sealing takes the cores the CPU level allows, at the lowest priority so chain sync and the rest come first
        // (the threads a seal starts take this thread's priority). It stays there: an unprivileged process can't
        // raise it back, so a family over its limit is helped by holding its producer (crate::sealflow), not by
        // a higher priority.
        crate::rulecheck::lowest_priority();
        let mut after = Sealer::CaughtUp;
        // Coins whose coins family isn't caught up this run: their blocks wait (coins_first).
        let mut coins_behind: Vec<&str> = Vec::new();
        for (p, family) in work {
            let what = family_name(family);
            if family == segment::FAMILY_BLOCKS && coins_behind.contains(&p.key) {
                if after != Sealer::Failed {
                    after = Sealer::Queued;
                }
                continue;
            }
            *IN_SEAL.lock().unwrap() = Some(p.key);
            let sealed = seal_on(&n, &net, p, family, full, height, yield_to_installs);
            *IN_SEAL.lock().unwrap() = None;
            match sealed {
                Ok(true) => crate::sealflow::seal_ok(p.key, family),
                // More left (time up, or an install came first); a failure stays shown.
                Ok(false) => {
                    crate::sealflow::seal_ok(p.key, family);
                    if family == segment::FAMILY_COINS {
                        coins_behind.push(p.key);
                    }
                    if after != Sealer::Failed {
                        after = Sealer::Queued;
                    }
                }
                Err(why) => {
                    // Tried again after 1, 5, then 15 minutes; its plain copy stays meanwhile.
                    let wait = crate::sealflow::seal_failed(p.key, family, &why);
                    eprintln!("arc: sealing {} {what}: {why} (tried again in {} min)", p.key, wait.as_secs() / 60);
                    *SEAL_NOTE.lock().unwrap() = format!("sealing {} {what} failed: {why} (tried again in {} min)", p.name, wait.as_secs() / 60);
                    after = Sealer::Failed;
                }
            }
        }
        STATE.lock().unwrap().sealer = after;
        crate::arcseal::set_sealing(None);
        // More settled already: the next round comes at once.
        if after == Sealer::Queued {
            kick();
        }
    });
}

/// The chain the sealing run is in now (seal_on), if any.
static IN_SEAL: Mutex<Option<&'static str>> = Mutex::new(None);

/// Whether the sealing run is sealing (or pruning) chain `key` now: a move or compaction waits for it to leave
/// (crate::chaindrive).
pub fn sealing_chain(key: &str) -> bool {
    *IN_SEAL.lock().unwrap() == Some(key)
}

/// The families made from the blocks (blocks, the coins they spend, the ARCADE chain's blobs), as opposed to index
/// journals: these wait while a chain installs or builds its indexes.
fn blocks_like(family: u8) -> bool {
    matches!(family, segment::FAMILY_BLOCKS | segment::FAMILY_COINS | segment::FAMILY_BLOBS | segment::FAMILY_BLOBS_TEMP)
}

/// The next height of a family to seal here, and the last that is settled (no further than its index has journaled);
/// None while nothing is settled.
fn seal_work(node: &Node, net: &Net, p: &ChainParams, family: u8) -> Option<(u64, u64)> {
    let closed = crate::arcseal::replicas(node, net).iter().filter(|r| r.chain == p.key && r.family == family).map(|r| r.last + 1).max().unwrap_or(0).max(crate::fogkeep::released_end(p.key, family));
    let open = crate::arcseal::opens(node, net).into_iter().find(|o| o.chain == p.key && o.family == family && o.first == closed);
    let next = open.and_then(|o| o.through).map(|t| t + 1).unwrap_or(closed);
    let tip = tip_of(node, p) as u64;
    // Sealed only below the undo window: closing a segment prunes its plain copies (blocks, journals), and a reorg
    // as deep as the arcade undoes (UNDO_DEPTH, 1,000) would need them back. Measuring stays at SETTLED.
    let mut settled = tip.checked_sub(SETTLED.max(arcade_chaindb::db::UNDO_DEPTH) as u64)?;
    // An index family no further than its index has journaled; blocks and the coins they spend (made from the blocks)
    // as far as the chain is settled.
    if !from_chain(family) {
        settled = settled.min(journal_span(node, p, family)?.1 as u64);
    }
    Some((next, settled))
}

/// A round's sealing order: each coin's coins family just before its blocks (the run then seals its blocks only once
/// its coins are caught up). Sealing blocks prunes their plain copies, and from then on each coin a block spends is
/// read by unsealing the whole old block that made it: made from the plain blocks first, the coins family took
/// minutes where it took hours (2026-11-28). A failed coins run doesn't hold the blocks back (it isn't "behind").
fn coins_first<T: Copy, K: PartialEq>(mut work: Vec<(T, u8)>, key: impl Fn(T) -> K) -> Vec<(T, u8)> {
    let mut i = 0;
    while i < work.len() {
        if work[i].1 == segment::FAMILY_BLOCKS {
            let k = key(work[i].0);
            if let Some(j) = (i + 1..work.len()).find(|&j| key(work[j].0) == k && work[j].1 == segment::FAMILY_COINS) {
                let c = work.remove(j);
                work.insert(i, c);
                i += 1;
            }
        }
        i += 1;
    }
    work
}

/// Units the sealing run takes at a time before it saves where it is.
const SEAL_BATCH: u64 = 1_000;
/// And bytes: a batch ends once its units pass this (at least one unit always goes). A run of heavy ord blocks
/// held 41 GB in 828 heights, and the sealer keeps a few copies of a batch in memory: eight out-of-memory stops
/// in a row on a contributor's arcade (Dogecoin, December 2026).
const SEAL_BATCH_BYTES: usize = 1 << 30;

/// Seal what is settled of a family into its open segment, closing segments as ranges fill them, until it's caught up
/// (or a few minutes have passed: the next round goes on). Whether it caught up.
///
/// A new open segment of a merge-mined chain's blocks is sealed in canonical form from rules version 10 (the ARCADE
/// block at `height`, [`unit_kind`]); one open already goes on in the form it began in.
#[allow(clippy::too_many_arguments)]
fn seal_on(node: &Node, net: &Net, p: &'static ChainParams, family: u8, full: u64, height: u64, yield_to_installs: bool) -> Result<bool, String> {
    let me = node.identity.verifying_key().to_bytes();
    let what = family_name(family);
    let t0 = std::time::Instant::now();
    let mut walk = Units::new(node, p, family);
    let prune = |first: u64, last: u64| {
        prune_closed(node, p, family, first, last);
    };
    // An index rebuilt from below its sealed height (the ord index removed and added again) writes journal files for
    // ranges already sealed and closed: nothing seals them again, so they go here (the replicas answer for them).
    if JOURNALED.iter().any(|(f, _)| *f == family) {
        let closed = crate::arcseal::replicas(node, net).iter().filter(|r| r.chain == p.key && r.family == family).map(|r| r.last + 1).max().unwrap_or(0);
        match node.chain.drop_closed_journal_files(p.chain_no, family, closed.min(u32::MAX as u64) as u32) {
            Ok(freed) if freed >= 1 << 20 => eprintln!("arc: {} {what}: journal files below {closed} dropped, their ranges sealed and closed ({} MB)", p.key, freed >> 20),
            Ok(_) => {}
            Err(e) => eprintln!("arc: {} {what}: journal files below {closed} not dropped: {e}", p.key),
        }
    }
    while t0.elapsed().as_secs() < 300 {
        // A chain began installing or building its indexes: its blocks and coins wait for it (the next round, after
        // it, goes on from here). Journal families go on.
        if yield_to_installs && blocks_like(family) && holding_chains(node).contains(&p.chain_no) {
            return Ok(false);
        }
        // A move or compaction of the chain began: it waits for this run to leave (sealing_chain), and nothing is
        // sealed or pruned on it until it is done.
        if crate::chaindrive::moving(p.key) {
            return Ok(false);
        }
        // A close whose folder move didn't go (Windows refused it): finished first, then its plain copies go.
        if let Some(r) = crate::arcseal::recover(node, net, p.key, family)? {
            prune(r.first, r.last);
        }
        let Some((next, settled)) = seal_work(node, net, p, family).filter(|(n, s)| n <= s) else { return Ok(true) };
        let closed = crate::arcseal::replicas(node, net).iter().filter(|r| r.chain == p.key && r.family == family).map(|r| r.last + 1).max().unwrap_or(0).max(crate::fogkeep::released_end(p.key, family));
        let mut open = crate::arcseal::Open::start(node, net, p.key, family, closed, unit_kind(net, p, family, height) == UNIT_CANON)?;
        let kind = listed_kind(family, open.canon);
        if walk.family != kind {
            walk = Units::new(node, p, kind);
        }
        // A segment that ended at its range's end but whose close didn't go: closed again before anything is added.
        if open.is_full(RANGE, full) {
            close_then_prune(open, full, true, |o| o.close(node, net, &me), prune)?;
            continue;
        }
        // No further than the end of the range `next` is in: a segment can only end there.
        let range_end = next - next % RANGE + RANGE - 1;
        let to = settled.min(range_end).min(next + SEAL_BATCH - 1);
        crate::arcseal::set_sealing_at(format!("{} {what} {next}..={to}", p.key), 0, to - next + 1, (p.key.to_string(), family, next, to));
        let mut units = Vec::with_capacity((to - next + 1) as usize);
        let mut bytes = 0usize;
        // How much of what this batch reads comes from the drive rather than memory.
        let disk0 = crate::sealflow::thread_read_bytes();
        for h in next..=to {
            if bytes >= SEAL_BATCH_BYTES {
                break;
            }
            let Some(u) = walk.get(h as u32) else {
                missing_once(node, p, family, h);
                return Err(format!("{} {what} {h} isn't here", p.name));
            };
            bytes += u.len();
            units.push(u);
        }
        let to = next + units.len() as u64 - 1;
        crate::sealflow::note_read(bytes as u64, crate::sealflow::thread_read_bytes().saturating_sub(disk0));
        let durable = append_batch(&mut open, &me, &units)?;
        drop(units);
        // Sealed and on disk: a journal family's plain copies go now, not when the range closes (a range of giant ord
        // moves held tens of GB twice over until then, 2026-12-05), one batch behind: only the heights the open
        // segment had saved before this batch. Blocks and blobs keep theirs.
        if JOURNALED.iter().any(|(f, _)| *f == family) {
            if let Some(t) = durable {
                // Table rows only from past what this run dropped before (a start checks the open segment's whole span once).
                let key = (p.key.to_string(), family);
                let rows_from = PRUNED_THROUGH.lock().unwrap().get(&key).filter(|d| **d >= open.first).map_or(open.first, |d| d + 1);
                match node.chain.prune_sealed_journals(p.chain_no, family, open.first as u32, rows_from as u32, t as u32) {
                    Ok((rows, bytes)) => {
                        PRUNED_THROUGH.lock().unwrap().insert(key, t);
                        // Families sealed block by block at the tip drop a small row each time: not worth a line.
                        if bytes >= 1 << 20 || rows >= 50 {
                            eprintln!("arc: {} {what}: plain copies through {t} dropped as sealed ({rows} table rows, {} MB of journal files)", p.key, bytes >> 20);
                        }
                    }
                    Err(e) => eprintln!("arc: {} {what}: plain copies through {t} not dropped: {e}", p.key),
                }
            }
        }
        let t1 = std::time::Instant::now();
        if let Some(r) = close_then_prune(open, full, to == range_end, |o| o.close(node, net, &me), prune)? {
            eprintln!("arc: sealed {} {what} {}..={} ({} leaves, {} bytes), block by block; closed in {:.1} s, then its plain copy pruned", r.chain, r.first, r.last, r.leaves, r.bytes, t1.elapsed().as_secs_f64());
            crate::sealflow::note_close(&r.chain, family, r.bytes);
        }
    }
    Ok(false)
}

/// Seal a batch onto the open segment. Returns the height through which plain copies may go now: the one the open
/// segment had saved on disk before this batch (read from open.json at the start, or saved, synced, by the batch
/// before), never this batch's own heights. A crash anywhere in between leaves every height either in the plain copy
/// or in the open segment as open.json says it is.
fn append_batch(open: &mut crate::arcseal::Open, owner: &[u8; 32], units: &[Vec<u8>]) -> Result<Option<u64>, String> {
    let durable = open.through;
    open.append(owner, units)?;
    Ok(durable)
}

/// A height to seal that has neither its plain copy nor a readable open segment (one set aside in quarantine/ after
/// its plain copies went, arcseal::Open::start_at): said clearly once per family and run, then only the short failure
/// line each retry.
fn missing_once(node: &Node, p: &ChainParams, family: u8, h: u64) {
    static SAID: Mutex<std::collections::BTreeSet<(String, u8)>> = Mutex::new(std::collections::BTreeSet::new());
    if !SAID.lock().unwrap().insert((p.key.to_string(), family)) {
        return;
    }
    let what = family_name(family);
    let line = if JOURNALED.iter().any(|(f, _)| *f == family) {
        format!(
            "{} {what}: height {h} has no plain copy here and is in no readable open segment (one set aside in arc/<net>/quarantine/ may hold it): it can't be sealed until the {what} index is rebuilt (remove it and add it again)",
            p.name
        )
    } else {
        format!("{} {what}: height {h} has no plain copy here to seal from; sealing this family waits until it is back", p.name)
    };
    eprintln!("arc: {line}");
    let _ = node.app.event("chains", &format!("arc: {line}"));
}

/// By (chain, family): the height through which this run dropped a journal family's sealed table rows.
static PRUNED_THROUGH: std::sync::Mutex<std::collections::BTreeMap<(String, u8), u64>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// After sealing into an open segment: when its range ended (`range_ended`) with a full segment's bytes in, close it,
/// and only once the close went (the segment is a replica in sealed/) do the plain copies of its heights go. Until
/// then nothing is pruned: an open segment is not yet a replica, and losing it (a close Windows refused, a folder set
/// aside) must never lose the data.
fn close_then_prune(open: crate::arcseal::Open, full: u64, range_ended: bool, close: impl FnOnce(crate::arcseal::Open) -> Result<crate::arcseal::Replica, String>, prune: impl FnOnce(u64, u64)) -> Result<Option<crate::arcseal::Replica>, String> {
    if !range_ended || open.bytes < full {
        return Ok(None);
    }
    let r = close(open)?;
    prune(r.first, r.last);
    Ok(Some(r))
}

/// One copy on disk once a segment is closed: the sealed one (the ARCADE chain keeps its own blocks as it writes them).
fn prune_closed(node: &Node, p: &'static ChainParams, family: u8, first: u64, last: u64) -> u64 {
    // Blobs keep their plain copies here: which may go, and when, is their class's (§15 step 3).
    if family == segment::FAMILY_BLOBS || family == segment::FAMILY_BLOBS_TEMP {
        return 0;
    }
    if family == segment::FAMILY_BLOCKS {
        if crate::arcsvc::runs(p) { 0 } else { prune_sealed(node, p, first, last) }
    } else {
        node.chain.prune_journals(p.chain_no, family, first as u32, last as u32).unwrap_or(0)
    }
}

/// After a segment is sealed: its blocks' plain bodies go (the sealed copy answers for them).
pub(crate) fn prune_sealed(node: &Node, p: &'static ChainParams, first: u64, last: u64) -> u64 {
    let c = p.chain_no;
    let mut freed = 0;
    // Never a block a reorg may still undo (seal_work stays below the window too; this holds for every caller).
    let last = last.min((tip_of(node, p) as u64).saturating_sub(arcade_chaindb::db::UNDO_DEPTH as u64));
    let bs: Vec<u32> = (first..=last).filter_map(|h| Some(node.chain.header(c, &node.chain.hash_at(c, h as u32).ok()??).ok()??.b)).filter(|b| *b != 0).collect();
    freed += prune_gently(node, p, &bs).0;
    freed
}

/// Blocks pruned in commits short enough to leave the chain's write lock to the others between them: tip sync, the
/// coin-cache flush, the HTTP readers. 1,000 Litecoin blocks in one commit (millions of rows on a 766 GB file) held
/// it for minutes, back to back, and the JB20B's website hung behind it (2026-11-17). Stops early when the arcade is
/// stopping (the rest stays as plain copies). (bytes freed, whether all went).
pub fn prune_gently(node: &Node, p: &ChainParams, bs: &[u32]) -> (u64, bool) {
    const BLOCKS_PER_COMMIT: usize = 25;
    let mut freed = 0;
    for chunk in bs.chunks(BLOCKS_PER_COMMIT) {
        if arcade_chaindb::db::STOPPING.load(std::sync::atomic::Ordering::Relaxed) {
            return (freed, false);
        }
        freed += node.chain.prune_blocks(p, chunk).unwrap_or(0);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    (freed, true)
}

/// Where Earn ARCADE stands for a coin: sealed up to which height of how many.
pub fn earn_progress(node: &Node, net: &Net, p: &ChainParams) -> (u64, u64) {
    family_progress(node, net, p, segment::FAMILY_BLOCKS)
}

/// Where sealing a family of a coin stands: sealed up to which height of how many.
pub fn family_progress(node: &Node, net: &Net, p: &ChainParams, family: u8) -> (u64, u64) {
    let closed = crate::arcseal::replicas(node, net).iter().filter(|r| r.chain == p.key && r.family == family).map(|r| r.last + 1).max().unwrap_or(0).max(crate::fogkeep::released_end(p.key, family));
    // Sealed block by block: the open segment's through counts too.
    let open = crate::arcseal::opens(node, net).into_iter().filter(|o| o.chain == p.key && o.family == family && o.first == closed).find_map(|o| o.through).map(|t| t + 1);
    (open.unwrap_or(closed).max(closed), tip_of(node, p) as u64 + 1)
}

/// A family's bytes below height `to` and its bytes in all, as the catalog has measured them so far (its ranges, plus
/// the range part way measured): what a sealing bar weighs by, so an empty family (a ledger with nothing in it)
/// doesn't count as much as the blocks (2026-11-28: the bar read 86% with the blocks and the ord index a third done).
pub fn family_bytes(p: &ChainParams, family: u8, to: u64) -> (u64, u64) {
    let cuts = CUTS.lock().unwrap();
    let Some(cut) = cuts.get(&(p.chain_no, family)) else { return (0, 0) };
    bytes_below(&cut.ranges, cut.part, to)
}

/// A family's bytes from height `from` on, as the catalog has measured them per range (kept: a settled range doesn't
/// change), all measured bytes, and the height the measuring has reached. None when nothing is measured.
pub fn measured_from(p: &ChainParams, family: u8, from: u64) -> Option<(u64, u64, u64)> {
    let cuts = CUTS.lock().unwrap();
    let cut = cuts.get(&(p.chain_no, family))?;
    let reached = cut.part.map(|x| x.0).unwrap_or(cut.ranges.len() as u64 * RANGE);
    if reached == 0 {
        return None;
    }
    let (below, all) = bytes_below(&cut.ranges, cut.part, from);
    Some((all - below, all, reached))
}

fn bytes_below(ranges: &[u64], part: Option<(u64, u64)>, to: u64) -> (u64, u64) {
    let (mut below, mut all) = (0u64, 0u64);
    for (i, &b) in ranges.iter().enumerate() {
        let first = i as u64 * RANGE;
        all += b;
        below += if to >= first + RANGE { b } else if to > first { (b as u128 * (to - first) as u128 / RANGE as u128) as u64 } else { 0 };
    }
    if let Some((next, b)) = part {
        let first = ranges.len() as u64 * RANGE;
        all += b;
        if to >= next {
            below += b;
        } else if to > first && next > first {
            below += (b as u128 * (to - first) as u128 / (next - first) as u128) as u64;
        }
    }
    (below.min(all), all)
}

/// When each sealed replica waiting to register was first seen here (for the batch's timing).
static CANDIDATES: Mutex<BTreeMap<Hash, std::time::Instant>> = Mutex::new(BTreeMap::new());
/// A batch goes in once no new sealed replica has come for this long (so segments closing one
/// after another go in one batch), or the oldest has waited QUIET_MAX.
const QUIET: std::time::Duration = std::time::Duration::from_secs(60);
const QUIET_MAX: std::time::Duration = std::time::Duration::from_secs(1_800);

/// Registrations of this arcade in a row that no block took while they could be.
static UNTAKEN: AtomicU32 = AtomicU32::new(0);

/// The work a registration's stamp is made with, after `untaken` of them: where there are more than blocks and pools
/// have room for, those with the most work go first.
fn stamp_bits(untaken: u32) -> u32 {
    registry::STAMP_BITS + 2 * untaken.min(3)
}

/// Registration (§4, §14.19 1): this arcade's sealed replicas that aren't registered go in
/// one batch: a commit (anchored to the tip, its work stamp mined here), then, once the block
/// `CHALLENGE_DELAY` after the commit's is in, its proof. At most one batch an audit period.
/// Paid to this arcade's wallet on the chain.
pub fn register(node: &Node, net: &Net, p: &ChainParams, reg: &Registry, tip: u64) {
    // Test arcades (timed installs that are deleted afterwards) seal but never register: a registered replica that
    // is gone would miss its audits on the real ARCADE chain.
    if std::env::var("ARCADE_NO_REGISTER").is_ok_and(|v| v == "1") {
        return;
    }
    use arcade_arc::params::{ANSWER_WINDOW, CHALLENGE_DELAY};
    let me = node.identity.verifying_key().to_bytes();
    let Some(payout) = payout_of(node, net, p) else { return };
    let live = reg.commit_of(&me).filter(|(_, hc)| tip <= hc + CHALLENGE_DELAY + ANSWER_WINDOW);
    let past = |c: &RegCommit| tip > c.anchor + registry::ANCHOR_AGE;
    // One no block took while it could: the next is made with more work, as others' may have been.
    if live.is_some() {
        UNTAKEN.store(0, Ordering::Relaxed);
    } else if own().iter().any(|i| matches!(i, Item::RegCommit(c) if c.owner == me && past(c) && !c.replica_ids(net).iter().all(|id| reg.registered(id)))) {
        UNTAKEN.fetch_add(1, Ordering::Relaxed);
    }
    // Registration items the chain is past go.
    let stale: Vec<Item> = waiting()
        .into_iter()
        .filter(|i| match i {
            Item::RegCommit(c) => c.owner == me && (live.is_some() || c.replica_ids(net).iter().all(|id| reg.registered(id)) || past(c)),
            Item::RegProof(pr) => pr.owner == me && live.is_none(),
            _ => false,
        })
        .collect();
    forget(&stale);
    let mine = crate::arcseal::replicas(node, net);
    if let Some((pairs, hc)) = live {
        let challenge = hc + CHALLENGE_DELAY;
        if tip < challenge || own().iter().any(|i| matches!(i, Item::RegProof(x) if x.owner == me)) {
            return;
        }
        let Some((_, seed)) = reg.block_at(challenge) else { return };
        let mut held = Vec::with_capacity(pairs.len());
        for (seg, _) in &pairs {
            match mine.iter().find(|r| r.segment == *seg) {
                Some(r) => held.push(r),
                None => return eprintln!("arc: a replica of the waiting batch isn't here any more"),
            }
        }
        let leaves: Vec<u64> = held.iter().map(|r| r.leaves).collect();
        let mut opened = Vec::new();
        for (at, i) in registry::picks(net, &seed, &me, &leaves) {
            match held[at].open(&me, &[i]) {
                Ok(mut o) => opened.append(&mut o),
                Err(e) => return eprintln!("arc: opening replica of segment {}: {e}", hex::encode(held[at].segment)),
            }
        }
        add(Item::RegProof(RegProof { owner: me, leaves: opened }));
        return;
    }
    // A new batch: what is sealed here, listed (past its challenge window, §15 step 11) and not registered.
    let todo: Vec<&crate::arcseal::Replica> = mine
        .iter()
        .filter(|r| reg.catalog().get(&r.segment).is_some_and(|l| l.settled(tip + 1)) && !reg.registered(&block::replica_id(net, &r.segment, &me)))
        .take(block::MAX_BATCH)
        .collect();
    let now = std::time::Instant::now();
    let (newest, oldest) = {
        let mut seen = CANDIDATES.lock().unwrap();
        seen.retain(|seg, _| todo.iter().any(|r| r.segment == *seg));
        for r in &todo {
            seen.entry(r.segment).or_insert(now);
        }
        (seen.values().max().copied(), seen.values().min().copied())
    };
    let (Some(newest), Some(oldest)) = (newest, oldest) else { return };
    if now - newest < QUIET && now - oldest < QUIET_MAX {
        return;
    }
    let last = reg.last_batch(&me);
    if tip == 0 || (last > 0 && tip + 1 < last + net.audit_period) || own().iter().any(|i| matches!(i, Item::RegCommit(c) if c.owner == me)) {
        return;
    }
    let Some((anchor_id, _)) = reg.block_at(tip) else { return };
    let mut c = RegCommit { owner: me, payout, replicas: todo.iter().map(|r| (r.segment, r.replica_root)).collect(), anchor: tip, nonce: 0, sig: [0; 64] };
    c.finish(net, &anchor_id, stamp_bits(UNTAKEN.load(Ordering::Relaxed)), &node.identity);
    eprintln!("arc: registering a batch of {} replicas", c.replicas.len());
    add(Item::RegCommit(c));
}

/// Where this arcade registers its pay: its parent's address when it has one (crate::arcparent), else its own.
pub(crate) fn payout_of(node: &Node, net: &Net, p: &ChainParams) -> Option<block::Payout> {
    crate::arcparent::payout(node, net).or_else(|| own_payout(node, net, p))
}

/// This arcade's address on the chain (its wallet's first key), as a payout.
pub(crate) fn own_payout(node: &Node, net: &Net, p: &ChainParams) -> Option<block::Payout> {
    let (k, _) = node.app.tag_key(p, 0).ok()?;
    let pk = hex::decode(&k.pubkey).ok()?;
    let mut out = [0u8; 21];
    out[0] = net.p2pkh_version;
    out[1..].copy_from_slice(&arcade_chain::hash::hash160(&pk));
    Some(out)
}

/// What the Chains & Coins row and arc.status say about it.
pub fn status(node: &Node, net: &Net, full: u64, height: u64) -> serde_json::Value {
    let chains: Vec<serde_json::Value> = kept(node, net, height)
        .iter()
        .map(|p| {
            let fams: Vec<serde_json::Value> = families_sealed(node, p, net, height)
                .into_iter()
                .map(|f| {
                    let ranges = CUTS.lock().unwrap().get(&(p.chain_no, f)).map(|c| c.ranges.len()).unwrap_or(0);
                    serde_json::json!({"family": f, "name": family_name(f), "ranges": ranges, "segments": spans(p.chain_no, f, full).len()})
                })
                .collect();
            let ranges = CUTS.lock().unwrap().get(&(p.chain_no, segment::FAMILY_BLOCKS)).map(|c| c.ranges.len()).unwrap_or(0);
            serde_json::json!({"chain": p.key, "ranges": ranges, "segments": spans(p.chain_no, segment::FAMILY_BLOCKS, full).len(), "families": fams})
        })
        .collect();
    serde_json::json!({"kept": chains, "waiting_items": POOL.lock().unwrap().items.len()})
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_arc::params;

    fn entry(first: u64, poster: u8) -> Item {
        Item::CatalogEntry(CatalogEntry { chain: "peptest".into(), family: 0, first, last: first + RANGE - 1, bytes: 9, manifest: [0; 32], root: [poster; 32], poster: [poster; 32], sig: [0; 64] })
    }

    /// Earn ARCADE off by default (2026-12-17): an arcade from before keeps earning on the coins it kept in full with
    /// the switch untouched; a coin switched off stays off; shared and chain-only coins never earned; a new arcade
    /// (nothing saved, home chain borrowed) switches nothing on.
    #[test]
    fn earn_stays_on_only_where_it_was_earning() {
        let saved = |v: &[(&str, &str)]| v.iter().map(|(k, m)| (k.to_string(), m.to_string())).collect::<Vec<_>>();
        let all = |_: &str| true;
        assert!(earned_before(&[], None, all).is_empty(), "a new arcade");
        let s = saved(&[("doge", "full"), ("pep", "full"), ("ltc", "shared"), ("dgb", "chain")]);
        assert_eq!(earned_before(&s, Some("peptest"), all), ["doge", "pep", "peptest"]);
        assert_eq!(earned_before(&s, None, |k| k != "pep"), ["doge"], "pep was switched (off or on) by hand: left as it is");
        assert!(earned_before(&saved(&[("ltc", "shared")]), None, all).is_empty());
    }

    /// A journal file holds one segment range: a sealed segment covers whole files (prune_closed).
    #[test]
    fn journal_files_are_cut_as_segments_are() {
        assert_eq!(arcade_chaindb::jfiles::RANGE as u64, params::RANGE);
    }

    #[test]
    fn an_index_behind_its_tip_holds_sealing() {
        assert!(behind(Some(800_206), 1_312_661), "node 9's ord, 2026-11-28");
        assert!(!behind(Some(1_312_600), 1_312_661), "a few blocks behind is caught up");
        assert!(!behind(None, 1_312_661), "an index not started holds nothing");
        assert!(!behind(Some(5), 50));
    }

    #[test]
    fn a_sealing_bar_weighs_families_by_their_bytes() {
        // Two ranges measured (100 and 300 bytes) and a third part way (50 bytes to half of it).
        let part = Some((2 * RANGE + RANGE / 2, 50));
        assert_eq!(bytes_below(&[100, 300], part, 0), (0, 450));
        assert_eq!(bytes_below(&[100, 300], part, RANGE), (100, 450));
        assert_eq!(bytes_below(&[100, 300], part, RANGE + RANGE / 2), (250, 450));
        assert_eq!(bytes_below(&[100, 300], part, 2 * RANGE + RANGE / 4), (425, 450));
        assert_eq!(bytes_below(&[100, 300], part, 10 * RANGE), (450, 450));
        // An empty family weighs nothing, sealed or not.
        assert_eq!(bytes_below(&[0, 0], None, 5 * RANGE), (0, 0));
    }

    #[test]
    fn coins_go_before_their_blocks() {
        use segment::{FAMILY_BLOCKS as B, FAMILY_COINS as C};
        let j = arcade_chaindb::journal::ORD;
        assert_eq!(coins_first(vec![("pep", B), ("pep", C), ("pep", j), ("arc", B), ("doge", B), ("doge", C)], |k| k), vec![("pep", C), ("pep", B), ("pep", j), ("arc", B), ("doge", C), ("doge", B)]);
        assert_eq!(coins_first(vec![("pep", B), ("pep", j)], |k| k), vec![("pep", B), ("pep", j)], "caught-up coins: blocks as before");
        assert_eq!(coins_first(vec![("pep", C), ("doge", B)], |k| k), vec![("pep", C), ("doge", B)]);
    }

    fn tx(id: u8, ins: &[(u8, u32)], outs: &[u64]) -> arcade_chain::Tx {
        use arcade_chain::{Hash256, OutPoint, TxIn, TxOut};
        let input = |t: [u8; 32], v: u32| TxIn { prevout: OutPoint { txid: Hash256(t), vout: v }, script_sig: vec![], sequence: 0, witness: vec![] };
        let inputs = if ins.is_empty() { vec![input([0; 32], u32::MAX)] } else { ins.iter().map(|&(t, v)| input([t; 32], v)).collect() };
        arcade_chain::Tx { version: 1, time: None, inputs, outputs: outs.iter().map(|&v| TxOut { value: v, script_pubkey: vec![id, v as u8] }).collect(), lock_time: 0, txid: arcade_chain::Hash256([id; 32]), raw: vec![], hogex: false }
    }

    #[test]
    fn a_walk_makes_the_same_coins_records_as_lookups() {
        // Height 1: coinbase 1. Height 2: coinbase 2, tx 3 spends 1:0, tx 4 spends 3:1 (same block). Height 3: tx 5
        // spends 4:0, 2:0 (a coinbase) and 3:0; tx 6 spends an older coin only the store has (9:2).
        let blocks = [vec![tx(1, &[], &[50])], vec![tx(2, &[], &[50]), tx(3, &[(1, 0)], &[20, 30]), tx(4, &[(3, 1)], &[29])], vec![tx(7, &[], &[50]), tx(5, &[(4, 0), (2, 0), (3, 0)], &[90]), tx(6, &[(9, 2)], &[1])]];
        let made: Vec<(arcade_chain::Tx, u32)> = blocks.iter().enumerate().flat_map(|(h, b)| b.iter().map(move |t| (t.clone(), h as u32 + 1))).chain([(tx(9, &[(8, 0)], &[1, 2, 3]), 0)]).collect();
        let asked = std::cell::Cell::new(0);
        let mut lookup = |id: &arcade_chain::Hash256| {
            asked.set(asked.get() + 1);
            made.iter().find(|(t, _)| t.txid == *id).cloned()
        };
        let alone: Vec<_> = blocks.iter().enumerate().map(|(h, b)| coins_record_from(b, h as u32 + 1, None, &mut lookup)).collect();
        let by_lookup = asked.replace(0);
        let mut recent = Recent::default();
        let walked: Vec<_> = blocks.iter().enumerate().map(|(h, b)| coins_record_from(b, h as u32 + 1, Some(&mut recent), &mut lookup)).collect();
        assert_eq!(alone, walked);
        assert!(alone.iter().all(|r| r.is_some()));
        assert_eq!(by_lookup, 6);
        assert_eq!(asked.get(), 3, "only the two coinbase spends and the older coin are looked up");
    }

    /// Bitcoin Cash sorts a block by txid, so a spend can come before the transaction it spends: that coin comes from the
    /// block itself, never from the store (which may hold the block sealed), and a CashTokens output's record keeps its
    /// token prefix, as a coins proof compares it with the transaction.
    #[test]
    fn a_coin_made_later_in_the_same_block_is_read_from_the_block() {
        let mut token = vec![0xef];
        token.extend([7u8; 32]);
        token.extend([0x10, 0x01, 0x51]);
        // 2 spends 5, which comes after it and spends 1, made at height 3.
        let (old, child, mut parent) = (tx(1, &[(9, 0)], &[1]), tx(2, &[(5, 0)], &[2]), tx(5, &[(1, 0)], &[5]));
        parent.outputs[0].script_pubkey = token.clone();
        let mut asked = Vec::new();
        let mut lookup = |id: &arcade_chain::Hash256| {
            asked.push(id.0[0]);
            (*id == old.txid).then(|| (old.clone(), 3))
        };
        let rec = coins_record_from(&[child, parent], 8, Some(&mut Recent::default()), &mut lookup).expect("both coins found");
        assert_eq!(asked, [1], "only the older coin is looked up");
        let run = arcade_arc::segment::Run::of_bytes(&rec);
        let (a, b) = (arcade_arc::registry::coins_entry(&run, 0, 0).unwrap(), arcade_arc::registry::coins_entry(&run, 0, 1).unwrap());
        assert_eq!((a.txid[0], a.value, a.made_at, a.coinbase, a.script), (5, 5, 8, false, token));
        assert_eq!((b.txid[0], b.made_at), (1, 3));
    }

    #[test]
    fn earn_off_is_named_beside_caught_up() {
        assert_eq!(off_note(&[]), None);
        assert!(off_note(&["Pepecoin".into()]).unwrap().contains("off for Pepecoin"));
        assert!(off_note(&["Pepecoin".into(), "Dogecoin".into()]).unwrap().contains("Pepecoin, Dogecoin"));
    }

    /// Rules version 10 (docs/ARC-ROOTS.md): a merge-mined chain's blocks are cut, rooted and sealed as canonical units
    /// from the version's height (unit kind 0x80, never on the chain); a canonical block reads back as the same block
    /// with the format its kind names, and is made whole again with the AuxPoW the block's meta keeps.
    #[test]
    fn merge_mined_blocks_are_canonical_units_from_rules_version_10() {
        let net = Net { rules: &[(3, 0), (10, 500)], ..arcade_arc::params::TESTNET };
        let flop = arcade_chain::params::by_key("flop").unwrap();
        let ltc = arcade_chain::params::by_key("ltc").unwrap();
        assert_eq!((unit_kind(&net, flop, 0, 499), unit_kind(&net, flop, 0, 500)), (0, UNIT_CANON));
        assert_eq!(unit_kind(&net, flop, segment::FAMILY_COINS, 500), segment::FAMILY_COINS);
        assert_eq!(unit_kind(&net, ltc, 0, 500), 0);
        assert_eq!((listed_kind(0, true), listed_kind(0, false), listed_kind(segment::FAMILY_ORD, true)), (UNIT_CANON, 0, segment::FAMILY_ORD));
        assert!(from_chain(UNIT_CANON) && !from_chain(segment::FAMILY_ORD));
        let raw = include_bytes!("testdata/flop-335921.bin");
        let b = arcade_chain::Block::parse_with(raw, &unit_format(flop, 0)).unwrap();
        let canon = segment::canonical_block(&flop.format, raw).unwrap();
        let c = arcade_chain::Block::parse_with(&canon, &unit_format(flop, UNIT_CANON)).unwrap();
        assert!(c.auxpow.is_none() && b.auxpow.is_some());
        assert_eq!((c.id, c.txs.iter().map(|t| t.txid).collect::<Vec<_>>()), (b.id, b.txs.iter().map(|t| t.txid).collect::<Vec<_>>()));
        assert_eq!(segment::with_auxpow(&canon, &b.auxpow.unwrap().raw), raw.to_vec());
    }

    /// Beside another arcade's entry whose root isn't the one made here, this arcade's own goes once that one has waited
    /// [`RIVAL_WAIT`] blocks; never beside one it stands behind or one with the same root.
    #[test]
    fn its_own_entry_goes_beside_an_unconfirmed_one() {
        struct Twenty;
        impl arcade_arc::catalog::Weights for Twenty {
            fn weight(&self, _: &block::Key) -> u64 {
                5
            }
            fn total(&self) -> u128 {
                100
            }
        }
        let t = crate::sitesvc::tests::setup();
        let me = t.node.identity.verifying_key().to_bytes();
        // Luckycoin's ord line past the switch, its first segment measured and its root made here.
        let (net, p, family, at) = (params::TESTNET, arcade_chain::params::by_key("lky").unwrap(), segment::FAMILY_ORD, params::RULES_V12_HEIGHT + 1);
        let (bytes, root) = (segment::table_bytes(RANGE) + 500, [77u8; 32]);
        CUTS.lock().unwrap().insert((p.chain_no, family), Cut { ranges: vec![500], part: None, roots: BTreeMap::from([(0, (RANGE - 1, bytes, root))]) });
        let theirs = |who: u8, root: Hash| {
            let sk = ed25519_dalek::SigningKey::from_bytes(&[who; 32]);
            let mut e = CatalogEntry { chain: p.key.into(), family, first: 0, last: RANGE - 1, bytes, manifest: [0; 32], root, poster: sk.verifying_key().to_bytes(), sig: [0; 64] };
            e.sig = block::sign(&sk, &e.message(&net));
            Item::CatalogEntry(e)
        };
        let ours = || waiting().into_iter().find(|i| matches!(i, Item::CatalogEntry(e) if e.poster == me && e.chain == p.key));
        let offered = |c: &Catalog, height: u64| {
            offer_next(&t.node, &net, c, p, family, family, &me, height);
            let got = ours();
            forget(&got.iter().cloned().collect::<Vec<_>>());
            got
        };
        let mut c = Catalog::new(net, 1);
        assert!(offered(&c, at).is_some(), "nobody has offered it");
        c.apply(&[theirs(71, [1; 32])], at, &Twenty).unwrap();
        assert!(offered(&c, at + RIVAL_WAIT - 1).is_none(), "offered lately: the others may still confirm it");
        // One more a while later doesn't put it off again.
        c.apply(&[theirs(72, [2; 32])], at + RIVAL_WAIT - 1, &Twenty).unwrap();
        let own = offered(&c, at + RIVAL_WAIT).expect("theirs has waited: ours goes beside it");
        assert!(matches!(&own, Item::CatalogEntry(e) if (e.first, e.last, e.bytes, e.root) == (0, RANGE - 1, bytes, root)));
        // One with the root made here waits: it is attested (`round`), not offered again.
        let mut same = c.clone();
        same.apply(&[theirs(73, root)], at + RIVAL_WAIT, &Twenty).unwrap();
        assert!(offered(&same, at + 5 * RIVAL_WAIT).is_none());
        // The chain takes ours beside theirs, and then it is ours that waits.
        c.apply(&[own], at + RIVAL_WAIT, &Twenty).unwrap();
        assert!(offered(&c, at + 5 * RIVAL_WAIT).is_none(), "ours waits already");
        CUTS.lock().unwrap().remove(&(p.chain_no, family));
    }

    #[test]
    fn dogefeed_is_a_journaled_family_collections_is_not() {
        use arcade_chaindb::journal::DOGEFEED;
        assert_eq!(DOGEFEED, segment::FAMILY_DOGEFEED);
        assert_eq!(index_family("dogefeed"), Some(DOGEFEED));
        assert_eq!(family_name(DOGEFEED), "dogefeed");
        assert!(JOURNALED.contains(&(DOGEFEED, "dproto.v1")));
        assert_eq!(index_family("collections"), None);
        assert!(!segment::FAMILIES.contains(&segment::FAMILY_COLLECTIONS));
        // The families before it keep their numbers and names.
        for (ix, f) in [("ord", 1), ("ledger", 2), ("profiles", 3), ("names", 5), ("tokens", 6), ("maps", 7)] {
            assert_eq!(index_family(ix), Some(f));
        }
        assert_eq!(JOURNALED.iter().map(|j| j.0).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5, 6, 7, 8, 12, 14, 15]);
    }

    #[test]
    fn hdplay_is_family_15_ridden_with_ord_and_listed_from_rules_version_14() {
        use arcade_chaindb::journal::{rider_family, HDPLAY};
        assert_eq!((HDPLAY, segment::FAMILY_HDPLAY, rider_family("hdplay")), (15, 15, Some(15)));
        assert_eq!(family_name(HDPLAY), "hdplay");
        assert!(JOURNALED.contains(&(HDPLAY, "ord.v1")) && segment::FAMILIES.contains(&HDPLAY));
        // Kept with maps: no index of its own in Chains & Coins.
        assert_eq!(index_family("hdplay"), None);
        use arcade_arc::params::{Net, MAINNET, RULES_HDPLAY, TESTNET};
        assert_eq!(RULES_HDPLAY, 14);
        // The testnet from version 14's block; mainnet not scheduled.
        let h = arcade_arc::params::RULES_V14_HEIGHT;
        assert!(!segment::family_at(&MAINNET, HDPLAY, 0) && !segment::family_at(&TESTNET, HDPLAY, h - 1) && segment::family_at(&TESTNET, HDPLAY, h));
        const V14: Net = Net { rules: &[(3, 0), (10, 50), (14, 100)], ..TESTNET };
        assert!(!segment::family_at(&V14, HDPLAY, 99) && segment::family_at(&V14, HDPLAY, 100));
    }

    /// On Dogecoin, HDPlay's records are offered with no gap by an arcade that read both of its start blocks with a
    /// version that knows them, and not from the listings files' block on by one that went over that on an older one.
    #[test]
    fn hdplay_is_offered_only_when_both_its_start_blocks_were_read() {
        use arcade_chaindb::journal::{from_key, HDPLAY};
        use arcade_ledger::hdplay::{filled, DOGE_FROM, FILES_FROM, STATE};
        let t = crate::sitesvc::tests::setup();
        let p = arcade_chain::params::by_key("doge").unwrap();
        let c = p.chain_no;
        let node = &t.node;
        node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::ord::OrdIndexer::new(&["maps"]))).unwrap();
        let mark = |what: &[u8], v: &[u8]| node.chain.store(c).write(|w| w.put(STATE, &arcade_store::KeyBuf::new().u16(c).bytes(what).done(), v)).unwrap();
        node.chain.store(c).write(|w| w.put(arcade_chaindb::schema::STATE, &from_key(c, HDPLAY), &DOGE_FROM.to_be_bytes())).unwrap();
        let at = |h: u32| {
            node.chain.set_indexed_to(c, "ord.v1", Some(h)).unwrap();
            (journal_span(node, p, HDPLAY), filled(&node.chain, p))
        };
        mark(b"fill", b"done");
        assert_eq!(at(DOGE_FROM), (None, false), "taken up after its first block");
        mark(b"start", &DOGE_FROM.to_be_bytes());
        for h in [DOGE_FROM, FILES_FROM - 1] {
            assert_eq!(at(h), (Some((DOGE_FROM, h)), true), "before the listings files' block nothing more is asked");
        }
        for h in [FILES_FROM, FILES_FROM + 1000] {
            assert_eq!(at(h), (None, false), "gone over on an older version");
        }
        mark(b"files", &FILES_FROM.to_be_bytes());
        for h in [FILES_FROM, FILES_FROM + 1000] {
            assert_eq!(at(h), (Some((DOGE_FROM, h)), true));
        }
    }

    #[test]
    fn dunes_is_family_14_listed_from_rules_version_10() {
        use arcade_chaindb::journal::DUNES;
        assert_eq!(DUNES, segment::FAMILY_DUNES);
        assert_eq!(DUNES, 14);
        assert_eq!(index_family("dunes"), Some(DUNES));
        assert_eq!(family_name(DUNES), "dunes");
        assert!(JOURNALED.contains(&(DUNES, arcade_ledger::dunes::INDEX)));
        assert_eq!(arcade_ledger::dunes::INDEX, "dune.v2");
        assert!(segment::FAMILIES.contains(&DUNES));
        // Rules version 10 (RULES_DUNES, with arc roots): taken from the height a network schedules it at; mainnet from block 0.
        use arcade_arc::params::{Net, MAINNET, RULES_DUNES, TESTNET};
        assert_eq!(RULES_DUNES, 10);
        assert!(segment::family_at(&MAINNET, DUNES, 0) && segment::family_at(&MAINNET, DUNES, 10_000_000));
        const V10: Net = Net { rules: &[(3, 0), (9, 50), (10, 100)], ..TESTNET };
        assert!(!segment::family_at(&V10, DUNES, 99));
        assert!(segment::family_at(&V10, DUNES, 100) && segment::family_at(&V10, DUNES, 10_000_000));
        // The testnet: from RULES_V10_HEIGHT.
        let h = arcade_arc::params::RULES_V10_HEIGHT;
        assert!(!segment::family_at(&TESTNET, DUNES, h - 1) && segment::family_at(&TESTNET, DUNES, h) && segment::family_at(&TESTNET, DUNES, 10_000_000));
    }

    #[test]
    fn items_wait_once_and_go_when_a_block_holds_them() {
        let a = entry(0, 1);
        assert!(add(a.clone()));
        assert!(!add(a.clone()), "the same item once");
        let has = |blobs: &[Vec<u8>], i: &Item| {
            let e = encoded(i);
            blobs.iter().any(|b| b.windows(e.len()).any(|w| w == e.as_slice()))
        };
        // Everything due for a peer, turn after turn of its link (a turn sends at most TURN_BYTES, and other tests
        // share the pool and may have filled it).
        let all_due = |peer: &str| {
            let mut out = Vec::new();
            loop {
                let turn = due_for(peer);
                if turn.is_empty() {
                    return out;
                }
                out.extend(turn);
            }
        };
        assert!(has(&all_due("peer-x"), &a));
        // (Other tests share the pool and may add items meanwhile: what matters is that `a` isn't sent again.)
        assert!(!has(&all_due("peer-x"), &a), "an item a peer has had isn't sent again (until SEND_ALL_EVERY)");
        let b = entry(RANGE, 2);
        add(b.clone());
        let next = all_due("peer-x");
        assert!(has(&next, &b) && !has(&next, &a), "a new item goes, alone: the ones it had stay unsent");
        forget(&[a.clone(), b.clone()]);
        assert!(!waiting().contains(&a) && !waiting().contains(&b));
    }

    fn blob_of(items: &[Item]) -> Vec<u8> {
        let mut v = Vec::new();
        items.iter().for_each(|i| i.encode(&mut v));
        v
    }

    /// Room for everybody: a peer's items (their own quota each, one for each thing asked) never keep this arcade's out.
    /// (One test: the pool is shared, and only this one adds to it as a peer.)
    #[test]
    fn peers_items_have_their_own_room_and_are_judged() {
        use arcade_arc::block::{AuditCommit, BadHeader};
        use arcade_arc::segment::Run;
        let commit = |replica: u64, root: u8| {
            let mut id = [0xab; 32];
            id[..8].copy_from_slice(&replica.to_le_bytes());
            Item::AuditCommit(AuditCommit { replica: id, pick: 7, root: [root; 32], sig: [0; 64] })
        };
        let from = |peer: &str| POOL.lock().unwrap().items.iter().filter(|h| h.from.as_ref().is_some_and(|f| f.0 == peer)).count();
        let on = |peer: &str, items: &[Item], f: Fate| on_items(&Sender { name: peer.into(), known: false, link: peer.into() }, &blob_of(items), |_| f);
        // What the next block can't take isn't kept (it waits aside), and so stands in nobody's way.
        let junk = commit(1, 1);
        assert_eq!(on("junk", &[junk.clone()], Fate::Later), 0);
        assert!(!waiting().contains(&junk));
        // It is judged again at the next block, and kept when that one could take it.
        judge_again(|i| if *i == junk { Fate::Keep } else { Fate::Later });
        assert!(waiting().contains(&junk));
        // Only one for the same pick from peers; this arcade's own goes in all the same.
        let (second, ours) = (commit(1, 2), commit(1, 3));
        assert_eq!(on("other", &[second.clone()], Fate::Keep), 0);
        assert!(add(ours.clone()));
        assert!(own().contains(&ours) && !own().contains(&junk));
        // An item gone bad goes at the next block, a peer's or ours.
        judge_again(|_| Fate::Later);
        assert!(!waiting().contains(&junk) && !waiting().contains(&ours));
        // The room is shared between senders: a full one makes place for whoever has less there.
        let many = |n: std::ops::Range<u64>| n.map(|i| commit(i, 1)).collect::<Vec<_>>();
        let others = Room::Others.size();
        assert_eq!(on("greedy", &many(1_000..1_600), Fate::Keep), others);
        assert_eq!(on("second", &many(2_000..2_600), Fate::Keep), others / 2);
        assert!(on("third", &many(3_000..3_600), Fate::Keep) >= others / 3 - 1);
        assert_eq!(from("greedy") + from("second") + from("third"), others);
        // However many senders there are, an arcade the chain knows has room.
        for n in 0..2 * others as u64 {
            on(&format!("made up {n}"), &[commit(10_000 + n, 1)], Fate::Keep);
        }
        let known = Sender { name: "known".into(), known: true, link: "known".into() };
        assert_eq!(on_items(&known, &blob_of(&many(6_000..6_050)), |_| Fate::Keep), 50);
        // New owners' registrations wait in a room of their own; when it's full, the ones with the most work stay.
        let new = Room::New.size();
        for n in 0..new as u64 {
            assert_eq!(on(&format!("maker {n}"), &[commit(20_000 + n, 1)], Fate::New(20)), 1);
        }
        assert_eq!(on("one more", &[commit(21_000, 1)], Fate::New(20)), 0);
        assert_eq!(on("worked more", &[commit(21_001, 1)], Fate::New(21)), 1);
        assert_eq!(on("maker 1", &many(22_000..22_010), Fate::New(30)), 10, "by work");
        assert_eq!(on("maker 2", &[commit(23_000, 1)], Fate::New(20)), 1, "and by share");
        assert!(from("worked more") == 1 && POOL.lock().unwrap().items.iter().filter(|h| h.from.as_ref().is_some_and(|f| f.1 == Room::New)).count() == new);
        assert!(add(commit(4_000, 1)), "ours still goes in");
        assert!(post(commit(4_000, 1)), "and is known to wait");
        judge_again(|_| Fate::Drop);
        assert_eq!(from("greedy") + from("second"), 0);
        // What can't be judged here waits apart.
        let run = || Run::of_bytes(&[1]);
        // As many senders as places, one item each: a new one still gets in, for the oldest.
        for n in 0..=Room::Unsure.size() as u8 {
            let i = Item::BadHeader(Box::new(BadHeader { segment: [n; 32], height: 2, row: run(), header: run() }));
            assert_eq!(on(&format!("one each {n}"), &[i], Fate::Unsure), 1);
        }
        assert_eq!((from("one each 0"), from("one each 1")), (0, 1));
        judge_again(|_| Fate::Drop);
        let unsure: Vec<Item> = (0..20).map(|n| Item::BadHeader(Box::new(BadHeader { segment: [n; 32], height: 1, row: run(), header: run() }))).collect();
        assert_eq!(on("unsure", &unsure, Fate::Unsure), unsure.len());
        // This arcade's own proof stays through blocks that can't take it yet.
        let proof = Item::BadHeader(Box::new(BadHeader { segment: [0xcd; 32], height: 1, row: run(), header: run() }));
        assert!(add(proof.clone()));
        judge_again(|_| Fate::Later);
        assert!(waiting().contains(&proof) && from("unsure") == 0);
        forget(&[proof]);
        // Judging costs work: a peer whose items keep failing is left unread for the rest of the minute.
        let mut judged = 0;
        let flood = |link: &str| Sender { name: "one block of addresses".into(), known: false, link: link.into() };
        on_items(&flood("flood"), &blob_of(&many(5_000..6_000)), |_| { judged += 1; Fate::Drop });
        assert_eq!(judged, PEER_FAILS);
        // Ones this arcade just doesn't keep count against nobody: what comes behind them is read.
        let old = many(8_000..8_000 + 2 * PEER_FAILS as u64 + 1);
        let last = old.last().unwrap().clone();
        assert_eq!(on_items(&flood("passed over"), &blob_of(&old), |i| if *i == last { Fate::Keep } else { Fate::Pass }), 1);
        // That one alone: its neighbour is still read.
        assert_eq!(on_items(&flood("neighbour"), &blob_of(&many(7_000..7_005)), |_| Fate::Keep), 5);
        judge_again(|_| Fate::Drop);
    }

    #[test]
    fn a_registration_left_out_is_made_again_with_more_work() {
        assert_eq!([0, 1, 2, 3, 40].map(stamp_bits), [20, 22, 24, 26, 26]);
    }

    #[test]
    fn senders_are_counted_by_their_addresses() {
        assert_eq!(address_block("203.0.113.5:8421"), address_block("203.0.113.77:9"));
        assert_ne!(address_block("203.0.113.5:8421"), address_block("203.0.114.5:8421"));
        assert_eq!(address_block("::ffff:203.0.113.5:8421"), address_block("203.0.113.5:1"));
        assert_eq!(address_block("2001:db8:1:2:3:4:5:6:8421"), address_block("[2001:db8:1:2::9]:1"));
        assert_eq!(address_block("seed.example.org:8421"), None);
    }

    #[test]
    fn an_entry_far_ahead_isnt_kept() {
        let e = |first: u64, last: u64| CatalogEntry { chain: "peptest".into(), family: 0, first, last, bytes: 1, manifest: [0; 32], root: [0; 32], poster: [0; 32], sig: [0; 64] };
        assert!(soon(1_000, &e(1_000, 1_999)) && soon(1_000, &e(0, 999)) && soon(1_000, &e(3_000, 3_999)));
        assert!(!soon(1_000, &e(9_000, 9_999)) && !soon(0, &e(u64::MAX - 10, u64::MAX - 1)) && !soon(5, &e(9, 2)));
    }

    #[test]
    fn an_item_is_judged_against_the_next_block() {
        use arcade_arc::block::AuditCommit;
        let sk = ed25519_dalek::SigningKey::from_bytes(&[41; 32]);
        let me = sk.verifying_key().to_bytes();
        let net = params::TESTNET;
        let mut address = [1; 21];
        address[0] = net.p2pkh_version;
        let reg = Registry::new(&net, &[(me, 1 << 30, address)], 1).unwrap();
        let mut j = Judge::new(arcade_chain::Hash256([0; 32]), 1, &reg);
        let Item::CatalogEntry(mut e) = entry(0, 41) else { unreachable!() };
        e.poster = me;
        e.last = RANGE - 1;
        e.bytes = 1 << 34;
        assert_eq!(j.fate(&net, &Item::CatalogEntry(e.clone())), Fate::Drop, "not signed");
        e.sig = block::sign(&sk, &e.message(&net));
        assert_eq!(j.fate(&net, &Item::CatalogEntry(e)), Fate::Keep);
        // Two blocks signed on one parent: kept of a writer with something on the chain, not of a key just made.
        let cheat = |sk: &ed25519_dalek::SigningKey| {
            let h = |time: u64| {
                let mut h = block::Header {
                    version: 1, height: 9, prev: arcade_chain::Hash256([2; 32]), time, tx_root: [0; 32], storage_root: [0; 32], difficulty: 1 << 40,
                    writer: [0; 32], weight: 1 << 30, vrf_proof: [3; 80], pot: block::TimeProof { output: vec![1; 8], proof: vec![2; 8] }, draw_seed: None, blob_root: [0; 32], sig: [0; 64],
                };
                h.sign(&net, sk);
                h
            };
            Item::Equivocation(Box::new(block::Equivocation { a: h(1_000), b: h(1_001) }))
        };
        assert_eq!(j.fate(&net, &cheat(&sk)), Fate::Keep);
        assert_eq!(j.fate(&net, &cheat(&ed25519_dalek::SigningKey::from_bytes(&[42; 32]))), Fate::Drop);
        // An answer to an audit there isn't.
        assert_eq!(j.fate(&net, &Item::AuditCommit(AuditCommit { replica: [1; 32], pick: 1, root: [0; 32], sig: [0; 64] })), Fate::Later);
    }

    #[test]
    fn a_pool_over_a_frame_goes_out_in_several_frames_and_comes_back_whole() {
        // Distinct entries until the pool is well past one mesh frame (each about 200 bytes; the pool keeps 500).
        let items: Vec<Item> = (0..400u64).map(|i| entry(RANGE * (1_000 + i), 7)).collect();
        for i in &items {
            add(i.clone());
        }
        // Turn after turn of the peer's link, until nothing is left for it.
        let mut blobs = Vec::new();
        loop {
            let turn = due_for("peer-big");
            if turn.is_empty() {
                break;
            }
            assert!(turn.iter().map(|b| b.len()).sum::<usize>() <= TURN_BYTES, "no more than TURN_BYTES in one turn");
            blobs.extend(turn);
        }
        assert!(blobs.len() > 1, "cut into several frames");
        assert!(blobs.iter().all(|b| b.len() <= ITEMS_FRAME), "each under the frame limit");
        // Every item comes back out whole, in order, from the blobs one after another.
        let mut back = Vec::new();
        for b in &blobs {
            let mut r = Reader::new(b);
            while !r.is_empty() {
                back.push(Item::decode(&mut r).unwrap());
            }
        }
        let mine: Vec<Item> = back.into_iter().filter(|i| items.contains(i)).collect();
        assert_eq!(mine, items);
        forget(&items);
    }

    /// An open segment from height 0 under `arc` with `n` small units sealed.
    fn open_with(arc: &std::path::Path, owner: &[u8; 32], n: usize) -> crate::arcseal::Open {
        let mut o = crate::arcseal::Open::start_at(arc, &params::TESTNET, "peptest", 0, 0, false, &mut |a, b| std::fs::rename(a, b)).unwrap();
        let units: Vec<Vec<u8>> = (0..n).map(|i| vec![i as u8; 40 + i % 7]).collect();
        o.append(owner, &units).unwrap();
        o
    }

    /// The plain copies of a segment's heights stay until its close has gone: nothing is pruned while it's open, nor
    /// when its close fails; they go once, for exactly its heights, when it's a replica.
    #[test]
    fn plain_copies_stay_until_the_segment_is_closed() {
        let arc = std::env::temp_dir().join(format!("arcseg-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&arc);
        let owner = [3u8; 32];
        let o = open_with(&arc, &owner, 20);
        let pruned = std::cell::RefCell::new(Vec::new());
        let prune = |a: u64, b: u64| pruned.borrow_mut().push((a, b));
        // The range hasn't ended, or the bytes aren't a full segment yet: no close, nothing pruned.
        assert!(close_then_prune(o.clone(), 1, false, |_| panic!("not closed before the range ends"), prune).unwrap().is_none());
        assert!(close_then_prune(o.clone(), o.bytes + 1, true, |_| panic!("not closed short of a full segment"), prune).unwrap().is_none());
        assert!(pruned.borrow().is_empty());
        // The close fails (Windows refused the move): nothing pruned, and the open segment still answers for every unit.
        let net = params::TESTNET;
        let failed = close_then_prune(o.clone(), o.bytes, true, |x| x.close_at(&arc, &net, &owner, &mut |_, _| Err(std::io::Error::other("refused"))), prune);
        assert!(failed.is_err());
        assert!(pruned.borrow().is_empty(), "plain copies kept while the close hasn't gone");
        for h in 0..20u64 {
            assert!(o.unit(&owner, h).is_ok(), "unit {h} still sealed in the open segment");
        }
        // It goes: pruned once, for its heights.
        let r = close_then_prune(o.clone(), o.bytes, true, |x| x.close_at(&arc, &net, &owner, &mut |a, b| std::fs::rename(a, b)), prune).unwrap().unwrap();
        assert_eq!(*pruned.borrow(), vec![(r.first, r.last)]);
        assert_eq!((r.first, r.last), (0, 19));
        std::fs::remove_dir_all(&arc).unwrap();
    }

    /// A crash between a batch's seal and its prune, or one that loses the batch's open.json (the state as it was
    /// before the batch comes back), leaves every height readable: from its plain copy or from the open segment as
    /// open.json says it is. Plain copies go one batch behind (append_batch), never this batch's own heights.
    #[test]
    fn a_crash_between_seal_and_prune_loses_no_height() {
        let arc = std::env::temp_dir().join(format!("arcseg-crash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&arc);
        let owner = [5u8; 32];
        let net = params::TESTNET;
        let unit = |h: u64| vec![(h % 251) as u8; 30 + (h % 11) as usize];
        let start = || crate::arcseal::Open::start_at(&arc, &net, "peptest", 3, 0, false, &mut |a, b| std::fs::rename(a, b)).unwrap();
        let mut plain: std::collections::BTreeMap<u64, Vec<u8>> = (0..60u64).map(|h| (h, unit(h))).collect();
        let readable = |plain: &std::collections::BTreeMap<u64, Vec<u8>>, o: &crate::arcseal::Open, h: u64| plain.get(&h).cloned().or_else(|| o.unit(&owner, h).ok());
        let mut open = start();
        for (batch, crash) in [(0u64, 0u8), (1, 1), (2, 2), (3, 1), (4, 0), (5, 2)] {
            let dir = open.dir.clone();
            let before = std::fs::read(dir.join("open.json")).unwrap();
            let next = open.through.map_or(0, |t| t + 1);
            let units: Vec<Vec<u8>> = (next..next + 7).map(|h| readable(&plain, &open, h).unwrap()).collect();
            let durable = append_batch(&mut open, &owner, &units).unwrap();
            match crash {
                // Crash after the seal, before the prune.
                1 => {}
                // The prune went, then the crash lost this batch's open.json.
                2 => {
                    if let Some(t) = durable {
                        plain.retain(|h, _| *h > t);
                    }
                    std::fs::write(dir.join("open.json"), &before).unwrap();
                }
                _ => {
                    if let Some(t) = durable {
                        plain.retain(|h, _| *h > t);
                    }
                }
            }
            // The restart: the open segment as open.json has it.
            open = start();
            for h in 0..60u64 {
                assert_eq!(readable(&plain, &open, h), Some(unit(h)), "height {h} after batch {batch} (crash {crash})");
            }
        }
        assert!(plain.len() < 60, "plain copies did go");
        std::fs::remove_dir_all(&arc).unwrap();
    }

    /// Measuring stops when its time is up, mid-range too, and the next call goes on where it stopped: the sums come
    /// out the same as measured in one go.
    #[test]
    fn measuring_stops_at_its_time_and_goes_on_where_it_stopped() {
        let size = |h: u64| Some(h % 13 + 1);
        let settled = 3 * RANGE + 5;
        let whole = tally(0, None, settled, usize::MAX, None, size);
        assert_eq!(whole.ranges.len(), 3);
        assert!(!whole.more, "nothing past settled");
        // A slow disk: each unit takes a while; every call has a few milliseconds.
        let slow = |h: u64| {
            std::thread::sleep(Duration::from_micros(200));
            size(h)
        };
        let (mut ranges, mut part, mut calls) = (Vec::new(), None, 0);
        loop {
            let t0 = Instant::now();
            let t = tally(ranges.len() as u64, part, settled, usize::MAX, Some(Instant::now() + Duration::from_millis(5)), slow);
            assert!(t0.elapsed() < Duration::from_millis(200), "a call keeps to its time");
            calls += 1;
            ranges.extend(t.ranges);
            part = t.part;
            if !t.more {
                break;
            }
            assert!(part.is_some() || !ranges.is_empty(), "stopped part way: where it is is kept");
        }
        assert!(calls > 3, "it took several calls");
        assert_eq!(ranges, whole.ranges);
        // A unit not here stops it there, kept as part way, nothing more now.
        let t = tally(0, None, settled, usize::MAX, None, |h| (h < 7).then_some(1));
        assert_eq!((t.ranges.len(), t.part, t.more), (0, Some((7, 7)), false));
        // `most` ranges at a time still holds.
        let t = tally(0, None, settled, 2, None, size);
        assert_eq!((t.ranges.len(), t.more), (2, true));
    }

    /// A round's measuring with years of ranges left keeps to the round's time.
    #[test]
    fn a_round_with_measuring_left_keeps_to_its_time() {
        let t0 = Instant::now();
        // A family with years of ranges left, on a slow disk: the round's time stops it.
        let t = tally(0, None, u64::MAX / 2, usize::MAX, Some(Instant::now() + MEASURE_BUDGET), |_| {
            std::thread::sleep(Duration::from_micros(100));
            Some(1)
        });
        assert!(t.more && t.part.is_some());
        assert!(t0.elapsed() < MEASURE_BUDGET + Duration::from_secs(1), "the round ends near its time, the next goes on");
    }

    /// Each state is reachable and says which it is: sealing over everything, then waiting for space, a failed run,
    /// more to seal, measuring, the first round not run yet, idle.
    #[test]
    fn earn_states_tell_sealing_measuring_queued_and_waiting_apart() {
        let code = |sealing, sealer, measuring| state_of(sealing, None, sealer, measuring, "waiting for disk space to seal Pepecoin blocks").0;
        assert_eq!(code(Some("pep blocks 0..=999"), Sealer::Queued, Some("Pepecoin coins")), "sealing");
        assert_eq!(state_of(Some("pep blocks 0..=999"), None, Sealer::Queued, None, "").1, "sealing pep blocks 0..=999");
        assert_eq!(code(None, Sealer::Space, Some("Pepecoin coins")), "waiting_space");
        assert!(state_of(None, None, Sealer::Space, None, "waiting for disk space to seal Pepecoin blocks").1.contains("disk space"));
        assert_eq!(code(None, Sealer::Failed, None), "seal_failed");
        assert_eq!(code(None, Sealer::Queued, Some("Pepecoin coins")), "queued");
        assert_eq!(code(None, Sealer::CaughtUp, Some("Pepecoin coins")), "measuring");
        assert!(state_of(None, None, Sealer::CaughtUp, Some("Pepecoin coins"), "").1.contains("Pepecoin coins"));
        assert_eq!(code(None, Sealer::NotYet, None), "starting");
        assert_eq!(code(None, Sealer::CaughtUp, None), "idle");
    }

    /// While a chain installs, the state says what it waits for, over everything but a run finishing its batch.
    #[test]
    fn an_install_says_what_sealing_waits_for() {
        let (code, why) = state_of(None, Some("Litecoin"), Sealer::Queued, Some("Pepecoin coins"), "");
        assert_eq!(code, "waiting_install");
        assert!(why.contains("Litecoin"), "{why}");
        assert_eq!(state_of(None, Some("Litecoin"), Sealer::Space, None, "low").0, "waiting_install");
        assert_eq!(state_of(Some("pep blocks 0..=999"), Some("Litecoin"), Sealer::Queued, None, "").0, "sealing", "a batch under way ends first");
        assert_eq!(state_of(None, None, Sealer::Queued, None, "").0, "queued", "once the install is done, sealing goes on");
    }

    /// A segment through its range's end with a full segment's bytes is one whose close is still owed.
    #[test]
    fn a_full_open_segment_is_known_as_owing_its_close() {
        let mut o = crate::arcseal::Open { chain: "peptest".into(), family: 0, canon: false, first: 0, through: Some(RANGE - 1), bytes: 100, mask: [0; 32], dir: std::path::PathBuf::new() };
        assert!(o.is_full(RANGE, 100));
        assert!(!o.is_full(RANGE, 101), "short of a full segment: goes on into the next range");
        o.through = Some(RANGE - 2);
        assert!(!o.is_full(RANGE, 1));
        o.through = None;
        assert!(!o.is_full(RANGE, 0));
    }
}
