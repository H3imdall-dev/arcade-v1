//! The genesis bulletin (docs/ARCADECHAIN.md §10): the list block 0 is made from, kept over the mesh before there is
//! a chain. The rules of the list are arcade-arc `genesis.rs`; this is the arcade's side of it.
//!
//! - **One bulletin per arcade**, of records: items (catalog entries, registration commits, proofs, audit commits,
//!   openings, in arcade-arc's item bytes), the assembler's **receipts** for them, and its signed **closed** hash. New
//!   records are passed on once over every link ("gb" frames) and kept in `<home>/arc/genesis-<net>/board.bin`.
//! - **The assembler** (named in the settings) gives a receipt only for an item that reached it in its window. Everyone
//!   builds the closed list and the final list from **receipted items only**, so every arcade gets the same lists, and
//!   a receipt for an item missing from someone's list proves it was left out.
//! - **Taking part follows Earn ARCADE:** an arcade with the switch on for a listed chain it keeps seals that chain's
//!   segments, posts their catalog entries and one commit of its replicas while the list is open, then answers both
//!   beacons from its sealed copies by itself.
//! - **The final list** is written to `final.json` beside the board once the last window closes: the network's block 0
//!   is made from it (its hash is `Genesis::final_list`).
//!
//! Settings (`--arc-genesis <file>`):
//!
//! ```text
//! {"net": "arctest", "assembler": "<node id>", "segment_bytes": 16777216,
//!  "opens": t, "closes": t, "beacon_1": t, "answers_1_by": t, "beacon_2": t, "answers_2_by": t,   (UTC seconds)
//!  "beacon_chain": "btc", "beacon_depth": 6,
//!  "fixed_beacons": ["<hex>", "<hex>"]}            (closed test networks only: no chain to take them from)
//! ```

use crate::node::Node;
use arcade_arc::block::{self, AuditCommit, AuditOpening, CatalogEntry, Item, Key, RegCommit, RegProof, Sig};
use arcade_chain::Reader;
use arcade_arc::catalog::Catalog;
use arcade_arc::genesis::{self, Answers, ClosedList, FinalList, Struck};
use arcade_arc::merkle::{self, Hash};
use arcade_arc::params::{self, Net};
use arcade_arc::{draw, registry, tagged};
use arcade_mesh::link::{Frame, Link, LinkError};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub struct Settings {
    pub net: Net,
    pub assembler: Key,
    pub segment_bytes: u64,
    pub opens: u64,
    pub closes: u64,
    pub beacon_1: u64,
    pub answers_1_by: u64,
    pub beacon_2: u64,
    pub answers_2_by: u64,
    pub beacon_chain: String,
    pub beacon_depth: u32,
    pub fixed_beacons: Option<(Hash, Hash)>,
    /// Block 0's time and first difficulty, its `clock` ("vdf"), and the rest of the chain settings (`"block_0"`): with them the final step
    /// also writes `block0.json`, chain settings to start the network from (`--arc-local`, or built into a release).
    pub block_0: Option<Value>,
    /// The list built into this release (mainnet's, [`MAINNET_SETTINGS`]), kept by every arcade with no flag: it takes
    /// part only with the replicas it already sealed on the testnet (carried over, crate::arcseal::adopt) and seals
    /// nothing new for it, so no operator's disk or CPU is spent on mainnet by surprise. `--arc-genesis <file>` (the
    /// assembler, or an operator who wants to seal for mainnet too) keeps the full behaviour.
    pub carry_only: bool,
    /// The launch decisions still open (`"launch_open"`, one line each, "key: what to decide"): while any is left,
    /// mainnet's block 0 isn't written ([`launch_hold`]). The list itself still opens, takes commits and closes;
    /// only block 0 waits. Martin takes a line out once he has set or confirmed its value.
    pub launch_open: Vec<String>,
}

/// Why mainnet's block 0 can't be written yet, if it can't: the settings don't name the first code release (§15 step
/// 17), or launch decisions are still open ([`Settings::launch_open`]). Other networks (the testnet, a rehearsal) never wait.
pub fn launch_hold(s: &Settings) -> Option<String> {
    if s.net != params::MAINNET {
        return None;
    }
    if s.block_0.as_ref().is_some_and(|b| b["code"].as_str().is_none_or(|c| c.len() != 64)) {
        return Some("block 0 isn't written: the settings' block_0.code doesn't name the first code release".into());
    }
    let n = s.launch_open.len();
    (n > 0).then(|| format!("block 0 isn't written: {n} launch decision{} still open, first: {}", if n == 1 { "" } else { "s" }, s.launch_open[0]))
}

/// Mainnet's genesis list (docs/ARCADECHAIN.md §10), built in: every arcade keeps its bulletin and takes part from the
/// testnet replicas it holds, with no flag and no update (`--no-arc-genesis` turns it off).
pub const MAINNET_SETTINGS: &str = include_str!("../arcmain-genesis.json");

static SET: OnceLock<Settings> = OnceLock::new();

fn hex32(v: &Value) -> Option<[u8; 32]> {
    v.as_str().and_then(|s| hex::decode(s).ok()).and_then(|b| b.try_into().ok())
}

impl Settings {
    pub fn parse(text: &str) -> Result<Settings, String> {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("genesis settings: {e}"))?;
        let net = match v["net"].as_str() {
            Some("arctest") => params::TESTNET,
            Some("arc") => params::MAINNET,
            _ => return Err("genesis settings: net must be \"arc\" or \"arctest\"".into()),
        };
        let t = |k: &str| v[k].as_u64().ok_or(format!("genesis settings: {k} (UTC seconds) missing"));
        let s = Settings {
            carry_only: v["carry_only"].as_bool().unwrap_or(false),
            launch_open: match &v["launch_open"] {
                Value::Null => vec![],
                Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_string).ok_or("genesis settings: launch_open is a list of lines")).collect::<Result<_, _>>()?,
                _ => return Err("genesis settings: launch_open is a list of lines".into()),
            },
            block_0: v.get("block_0").filter(|b| b.is_object()).cloned(),
            net,
            assembler: hex32(&v["assembler"]).ok_or("genesis settings: assembler must be an arcade id")?,
            segment_bytes: v["segment_bytes"].as_u64().unwrap_or(params::SEGMENT_BYTES),
            opens: t("opens")?,
            closes: t("closes")?,
            beacon_1: t("beacon_1")?,
            answers_1_by: t("answers_1_by")?,
            beacon_2: t("beacon_2")?,
            answers_2_by: t("answers_2_by")?,
            beacon_chain: v["beacon_chain"].as_str().unwrap_or("btc").to_string(),
            beacon_depth: v["beacon_depth"].as_u64().unwrap_or(6) as u32,
            fixed_beacons: match &v["fixed_beacons"] {
                Value::Null => None,
                b => Some((hex32(&b[0]).ok_or("genesis settings: fixed_beacons are two hashes")?, hex32(&b[1]).ok_or("genesis settings: fixed_beacons are two hashes")?)),
            },
        };
        // block_0 becomes the chain's settings (block0.json): the proof of time's speed must be in it, or no arcade can
        // start the chain from it (a rehearsal found mainnet's list without it).
        if s.block_0.as_ref().is_some_and(|b| b["steps_per_second"].as_u64().is_none_or(|v| v < 1)) {
            return Err("genesis settings: block_0.steps_per_second (the proof of time's steps a second) missing".into());
        }
        let order = [s.opens, s.closes, s.beacon_1, s.answers_1_by, s.beacon_2, s.answers_2_by];
        if order.windows(2).any(|w| w[1] <= w[0]) {
            return Err("genesis settings: the times must rise: opens, closes, beacon_1, answers_1_by, beacon_2, answers_2_by".into());
        }
        Ok(s)
    }
}

/// Where the list stands at `now`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Before,
    Open,
    /// Closed, waiting for beacon 1.
    Closed,
    /// Beacon 1 known: proofs and audit commits.
    Answers1,
    /// Waiting for beacon 2.
    Between,
    /// Beacon 2 known: openings.
    Answers2,
    Final,
}

fn phase(s: &Settings, now: u64, b1: bool, b2: bool) -> Phase {
    if now < s.opens {
        Phase::Before
    } else if now < s.closes {
        Phase::Open
    } else if now < s.answers_1_by {
        if now >= s.beacon_1 && b1 { Phase::Answers1 } else { Phase::Closed }
    } else if now < s.answers_2_by {
        if now >= s.beacon_2 && b2 { Phase::Answers2 } else { Phase::Between }
    } else {
        Phase::Final
    }
}

/// One record of the bulletin.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Record {
    Item(Item),
    /// The assembler's receipt for an item (by its id).
    Receipt(Hash, Sig),
    /// The assembler's closed hash.
    Closed(Hash, Sig),
    /// The assembler's final list hash: what an arcade checks its own final list against before it starts the network
    /// from it by itself ([`agreed_block0`]), so an arcade whose bulletin missed records never starts a block 0 of its own.
    Final(Hash, Sig),
}

const R_ITEM: u8 = 0;
const R_RECEIPT: u8 = 1;
const R_CLOSED: u8 = 2;
const R_FINAL: u8 = 3;

impl Record {
    fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        let kind = match self {
            Record::Item(i) => {
                i.encode(&mut body);
                R_ITEM
            }
            Record::Receipt(id, sig) => {
                body.extend_from_slice(id);
                body.extend_from_slice(sig);
                R_RECEIPT
            }
            Record::Closed(h, sig) => {
                body.extend_from_slice(h);
                body.extend_from_slice(sig);
                R_CLOSED
            }
            Record::Final(h, sig) => {
                body.extend_from_slice(h);
                body.extend_from_slice(sig);
                R_FINAL
            }
        };
        let mut out = vec![kind];
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// The records in `blob`, as far as they read.
    fn decode_all(blob: &[u8]) -> Vec<Record> {
        let mut out = Vec::new();
        let mut at = 0usize;
        while at + 5 <= blob.len() {
            let kind = blob[at];
            let len = u32::from_le_bytes(blob[at + 1..at + 5].try_into().expect("4 bytes")) as usize;
            let Some(body) = blob.get(at + 5..at + 5 + len) else { break };
            at += 5 + len;
            let r = match kind {
                R_ITEM => Item::decode(&mut Reader::new(body)).ok().map(Record::Item),
                R_RECEIPT | R_CLOSED | R_FINAL if body.len() == 96 => {
                    let (h, s): ([u8; 32], [u8; 64]) = (body[..32].try_into().expect("32"), body[32..].try_into().expect("64"));
                    Some(match kind {
                        R_RECEIPT => Record::Receipt(h, s),
                        R_CLOSED => Record::Closed(h, s),
                        _ => Record::Final(h, s),
                    })
                }
                _ => None,
            };
            match r {
                Some(r) => out.push(r),
                None => break,
            }
        }
        out
    }
}

/// An item's id on the bulletin (what a receipt names).
pub fn item_id(net: &Net, item: &Item) -> Hash {
    let mut b = Vec::new();
    item.encode(&mut b);
    tagged::hash(net, "genesis item", &[&b])
}

fn receipt_message(net: &Net, id: &Hash) -> Vec<u8> {
    tagged::message(net, "genesis receipt", &[id])
}

fn closed_message(net: &Net, h: &Hash) -> Vec<u8> {
    tagged::message(net, "genesis closed", &[h])
}

fn final_message(net: &Net, h: &Hash) -> Vec<u8> {
    tagged::message(net, "genesis final", &[h])
}

#[derive(Default)]
struct Board {
    /// Every record, in the order it was taken in (each link is sent the ones after the last it got).
    records: Vec<Vec<u8>>,
    seen: HashSet<Vec<u8>>,
    items: BTreeMap<Hash, Item>,
    receipts: HashMap<Hash, Sig>,
    closed: Option<(Hash, Sig)>,
    final_hash: Option<(Hash, Sig)>,
    told: HashMap<String, usize>,
    file: Option<PathBuf>,
}

static BOARD: LazyBoard = LazyBoard(OnceLock::new());
struct LazyBoard(OnceLock<Mutex<Board>>);
impl LazyBoard {
    fn get(&self) -> std::sync::MutexGuard<'_, Board> {
        self.0.get_or_init(|| Mutex::new(Board::default())).lock().unwrap()
    }
}

/// Most records a bulletin keeps (a commit, proof and audits per owner: room for many thousands of arcades).
const MAX_RECORDS: usize = 1_000_000;

/// Take a record in: checked as far as it can be on its own, kept, saved, passed on. Whether it was new.
fn take(rec: Record) -> bool {
    let Some(s) = SET.get() else { return false };
    let net = &s.net;
    let ok = match &rec {
        Record::Item(i) => match i {
            Item::CatalogEntry(e) => check_entry(s, e),
            Item::RegCommit(c) => genesis::check_commit(net, c).is_ok(),
            // Checked in full against the closed list and the beacons when the final list is made.
            Item::RegProof(_) | Item::AuditCommit(_) | Item::AuditOpening(_) => true,
            _ => false,
        },
        Record::Receipt(id, sig) => block::verify(&s.assembler, &receipt_message(net, id), sig),
        Record::Closed(h, sig) => block::verify(&s.assembler, &closed_message(net, h), sig),
        Record::Final(h, sig) => block::verify(&s.assembler, &final_message(net, h), sig),
    };
    if !ok {
        return false;
    }
    let bytes = rec.encode();
    let mut b = BOARD.get();
    if b.records.len() >= MAX_RECORDS || !b.seen.insert(bytes.clone()) {
        return false;
    }
    match &rec {
        Record::Item(i) => {
            b.items.insert(item_id(net, i), i.clone());
        }
        Record::Receipt(id, sig) => {
            b.receipts.insert(*id, *sig);
        }
        Record::Closed(h, sig) => b.closed = Some((*h, *sig)),
        Record::Final(h, sig) => b.final_hash = Some((*h, *sig)),
    }
    if let Some(f) = &b.file {
        if let Ok(mut out) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
            let _ = out.write_all(&bytes);
        }
    }
    b.records.push(bytes);
    true
}

fn check_entry(s: &Settings, e: &CatalogEntry) -> bool {
    let least = (e.last - e.first + 1).checked_mul(arcade_arc::segment::ROW).and_then(|t| t.checked_add(s.segment_bytes));
    s.net.is_listed_at(&e.chain, 0)
        && arcade_arc::segment::family_at(&s.net, e.family, 0)
        // As the catalog: packed ord rows only from rules version 9 (arcade_arc::catalog, `offer`).
        && !(e.family == arcade_arc::segment::FAMILY_ORD
            && !params::rules_v9(&s.net, 0)
            && arcade_chain::params::ord_packs_from(&e.chain).is_some_and(|h| e.last >= h as u64))
        && arcade_arc::segment::whole_ranges(e.first, e.last)
        && least.is_some_and(|l| e.bytes >= l)
        && block::verify(&e.poster, &e.message(&s.net), &e.sig)
}

/// The window an item kind is received in, by the assembler's clock.
fn in_window(s: &Settings, item: &Item, ph: Phase) -> bool {
    match item {
        Item::CatalogEntry(_) | Item::RegCommit(_) => ph == Phase::Open,
        Item::RegProof(_) | Item::AuditCommit(_) => ph == Phase::Answers1,
        Item::AuditOpening(_) => ph == Phase::Answers2,
        _ => {
            let _ = s;
            false
        }
    }
}

/// Post an item of our own: on our bulletin (and so to every link), receipted at once if we are the assembler.
fn post(node: &Node, item: Item) {
    let s = SET.get().expect("set");
    let id = item_id(&s.net, &item);
    if take(Record::Item(item)) {
        eprintln!("arc genesis: posted item {}", hex::encode(&id[..8]));
    }
    assemble(node);
}

/// As the assembler: a receipt for every item on the board that came in its window and has none yet; the closed hash
/// once the list closes.
fn assemble(node: &Node) {
    let s = SET.get().expect("set");
    if node.identity.verifying_key().to_bytes() != s.assembler {
        return;
    }
    let ph = current_phase(node);
    let todo: Vec<Hash> = {
        let b = BOARD.get();
        b.items.iter().filter(|(id, i)| !b.receipts.contains_key(*id) && in_window(s, i, ph)).map(|(id, _)| *id).collect()
    };
    for id in todo {
        let sig = block::sign(&node.identity, &receipt_message(&s.net, &id));
        take(Record::Receipt(id, sig));
    }
    let closing = arcade_app::now() >= s.closes && BOARD.get().closed.is_none();
    if closing {
        let mut l = closed_list();
        // Rehearsals of the correction (§15 step 16): an assembler that leaves a receipted commit out.
        if std::env::var_os("ARCADE_GENESIS_TEST_LEAVE_OUT").is_some() {
            let me = node.identity.verifying_key().to_bytes();
            if let Some(at) = l.commits.iter().rposition(|c| c.owner != me) {
                let c = l.commits.remove(at);
                eprintln!("arc genesis: (test) leaving out the receipted commit of {}", hex::encode(&c.owner[..8]));
            }
        }
        let h = l.hash(&s.net);
        let sig = block::sign(&node.identity, &closed_message(&s.net, &h));
        take(Record::Closed(h, sig));
        eprintln!("arc genesis: the list closed: {}", hex::encode(h));
    }
}

/// The closed list's hash, as every arcade makes it from the receipted items on its bulletin (§10, §15 step 16). The
/// assembler's signed closed hash is only a check: a receipt proves its item belongs in the list, so a list the
/// assembler closed without a receipted item is corrected here, by everyone alike, and the seeds, the final list and
/// block 0 all follow the corrected one.
fn closed_hash(net: &Net) -> Hash {
    closed_list().hash(net)
}

/// The closed list: receipted catalog entries and commits.
fn closed_list() -> ClosedList {
    let b = BOARD.get();
    let mut l = ClosedList::default();
    for (id, i) in &b.items {
        if !b.receipts.contains_key(id) {
            continue;
        }
        match i {
            Item::CatalogEntry(e) => l.entries.push(e.clone()),
            Item::RegCommit(c) => l.commits.push(c.clone()),
            _ => {}
        }
    }
    l
}

/// The beacons as far as they are known: fixed (test networks), or the first block of the beacon chain with a header
/// time at or after the beacon's moment, once `beacon_depth` blocks deep.
fn beacons(node: &Node) -> (Option<Hash>, Option<Hash>) {
    let s = SET.get().expect("set");
    if let Some((a, b)) = s.fixed_beacons {
        let now = arcade_app::now();
        return ((now >= s.beacon_1).then_some(a), (now >= s.beacon_2).then_some(b));
    }
    let Some(p) = arcade_chain::params::by_key(&s.beacon_chain) else { return (None, None) };
    let Ok(Some(tip)) = node.chain.tip(p.chain_no) else { return borrowed_beacons(node, s, p) };
    let time_at = |h: u32| -> Option<u64> {
        let id = node.chain.hash_at(p.chain_no, h).ok().flatten()?;
        Some(node.chain.header(p.chain_no, &id).ok().flatten()?.header.time as u64)
    };
    let find = |t: u64| -> Option<Hash> {
        // The first height whose time is at or after t (times are near enough to rising: a binary search, then a walk back).
        let (mut lo, mut hi) = (0u32, tip.height);
        if time_at(hi)? < t {
            return None;
        }
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if time_at(mid)? >= t { hi = mid } else { lo = mid + 1 }
        }
        while lo > 0 && time_at(lo - 1)? >= t {
            lo -= 1;
        }
        if tip.height < lo + s.beacon_depth {
            return None;
        }
        Some(node.chain.hash_at(p.chain_no, lo).ok().flatten()?.0)
    };
    let now = arcade_app::now();
    ((now >= s.beacon_1).then(|| find(s.beacon_1)).flatten(), (now >= s.beacon_2).then(|| find(s.beacon_2)).flatten())
}

/// Easiest target a lent beacon header may have: Bitcoin's difficulty 1 divided by ten trillion (its difficulty is
/// over a hundred trillion now), so a made-up header costs about a tenth of a Bitcoin block's work, and the beacon
/// takes seven of them.
fn easiest_beacon_target() -> arcade_chain::pow::U256 {
    arcade_chain::pow::target_from_bits(0x1d00ffff).expect("difficulty 1").div_u64(10_000_000_000_000)
}

/// The beacons for an arcade without the beacon chain (no Bitcoin here): from its lenders, checked
/// (crate::borrow::beacon_from_lenders). Each is looked up once found, and tried at most once a minute until then.
fn borrowed_beacons(node: &Node, s: &Settings, p: &'static arcade_chain::params::ChainParams) -> (Option<Hash>, Option<Hash>) {
    static FOUND: Mutex<[Option<Hash>; 2]> = Mutex::new([None, None]);
    static TRIED: Mutex<[u64; 2]> = Mutex::new([0, 0]);
    let now = arcade_app::now();
    let mut out = *FOUND.lock().unwrap();
    for (k, t) in [s.beacon_1, s.beacon_2].into_iter().enumerate() {
        if out[k].is_some() || now < t || now < TRIED.lock().unwrap()[k] + 60 {
            continue;
        }
        TRIED.lock().unwrap()[k] = now;
        match crate::borrow::beacon_from_lenders(node, p, t, s.beacon_depth, &easiest_beacon_target()) {
            Ok(id) => {
                eprintln!("arc genesis: beacon {} from lenders of {}: {}", k + 1, p.name, id.to_hex());
                out[k] = Some(id.0);
                FOUND.lock().unwrap()[k] = Some(id.0);
            }
            Err(e) => *NOTE.lock().unwrap() = format!("beacon {} from lenders of {}: {e}", k + 1, p.name),
        }
    }
    (out[0], out[1])
}

fn current_phase(node: &Node) -> Phase {
    let s = SET.get().expect("set");
    let (b1, b2) = beacons(node);
    phase(s, arcade_app::now(), b1.is_some(), b2.is_some())
}

/// Every owner's receipted answers, gathered.
fn answers() -> BTreeMap<Key, Answers> {
    let s = SET.get().expect("set");
    let b = BOARD.get();
    let mut proofs: BTreeMap<Key, RegProof> = BTreeMap::new();
    let mut commits: BTreeMap<Hash, AuditCommit> = BTreeMap::new();
    let mut opens: BTreeMap<Hash, AuditOpening> = BTreeMap::new();
    for (id, i) in &b.items {
        if !b.receipts.contains_key(id) {
            continue;
        }
        match i {
            Item::RegProof(p) => {
                proofs.entry(p.owner).or_insert_with(|| p.clone());
            }
            Item::AuditCommit(c) => {
                commits.entry(c.replica).or_insert_with(|| c.clone());
            }
            Item::AuditOpening(o) => {
                opens.entry(o.replica).or_insert_with(|| o.clone());
            }
            _ => {}
        }
    }
    let closed = {
        let mut l = ClosedList::default();
        for (id, i) in &b.items {
            if let (true, Item::RegCommit(c)) = (b.receipts.contains_key(id), i) {
                l.commits.push(c.clone());
            }
        }
        l
    };
    drop(b);
    let mut out = BTreeMap::new();
    for c in &closed.commits {
        let Some(proof) = proofs.get(&c.owner) else { continue };
        let audits = c
            .replicas
            .iter()
            .filter_map(|(seg, _)| {
                let id = block::replica_id(&s.net, seg, &c.owner);
                Some((commits.get(&id)?.clone(), opens.get(&id)?.clone()))
            })
            .collect();
        out.insert(c.owner, Answers { proof: proof.clone(), audits });
    }
    out
}

/// The final list as this arcade makes it from its bulletin (once both beacons are known).
pub fn final_list(node: &Node) -> Option<(FinalList, Vec<Struck>)> {
    let s = SET.get()?;
    let (Some(b1), Some(b2)) = beacons(node) else { return None };
    Some(genesis::finalize(&s.net, s.segment_bytes, &closed_list(), &b1, &b2, &answers()))
}

// ---------------- this arcade taking part ----------------

/// What this arcade has posted, so it posts each thing once.
#[derive(Default)]
struct Mine {
    entries: HashSet<Hash>,
    committed: bool,
    answered_1: bool,
    answered_2: bool,
    /// Audit leaves made after beacon 1, kept for the openings.
    leaves: HashMap<Hash, Vec<Hash>>,
}

static MINE: Mutex<Option<Mine>> = Mutex::new(None);
/// Why this arcade isn't taking part as it should, for arc.genesis (empty when all is well).
static NOTE: Mutex<String> = Mutex::new(String::new());

/// The replicas a genesis batch names: those of families block 0's catalog takes (`segment::family_at` at height 0,
/// what `genesis::check_entry` asks of an entry). A family sealed and kept here before the catalog lists it (dunes,
/// family 14, before rules version 10: docs/DUNES.md) is left out of the entries and of the commit alike. Its entry
/// would be refused, and at assembly a commit naming a segment that isn't on the list strikes the owner's whole
/// batch, the listed replicas with it.
fn batch_replicas(net: &Net, replicas: Vec<crate::arcseal::Replica>) -> Vec<crate::arcseal::Replica> {
    replicas.into_iter().filter(|r| arcade_arc::segment::family_at(net, r.family, 0)).collect()
}

/// A replica's catalog entry, posted and signed by this arcade.
fn entry_of(net: &Net, identity: &ed25519_dalek::SigningKey, r: &crate::arcseal::Replica) -> CatalogEntry {
    let mut e = CatalogEntry { chain: r.chain.clone(), family: r.family, first: r.first, last: r.last, bytes: r.bytes, manifest: [0; 32], root: r.root, poster: identity.verifying_key().to_bytes(), sig: [0; 64] };
    e.sig = block::sign(identity, &e.message(net));
    e
}

/// What the one commit names of a batch ([`batch_replicas`]): (segment, replica root), a batch's most.
fn commit_pairs(replicas: &[crate::arcseal::Replica]) -> Vec<(Hash, Hash)> {
    replicas.iter().map(|r| (r.segment, r.replica_root)).take(block::MAX_BATCH).collect()
}

fn take_part(node: &Arc<Node>) {
    let s = SET.get().expect("set");
    let net = s.net;
    let me = node.identity.verifying_key().to_bytes();
    let ph = current_phase(node);
    let mut guard = MINE.lock().unwrap();
    let mine = guard.get_or_insert_with(Mine::default);
    // Before the list closes: carry over the replicas this arcade already sealed on the chain it runs (the testnet),
    // which are replicas here as they stand (one seal domain, params::Net::seal_tag), then seal what Earn ARCADE is on
    // for (the same sealing as on the chain; block 0's listed chains), unless this is the built-in list, which only
    // carries over.
    if matches!(ph, Phase::Before | Phase::Open) {
        carry_over(node, &net);
        if !s.carry_only {
            crate::arcseg::auto_seal(node, &net, &Catalog::new(net, s.segment_bytes), 0);
        }
    }
    let replicas = batch_replicas(&net, crate::arcseal::replicas(node, &net).into_iter().filter(|r| crate::arcseg::earn_on(node, &r.chain)).collect());
    match ph {
        Phase::Open => {
            for r in &replicas {
                if mine.entries.contains(&r.segment) {
                    continue;
                }
                let e = entry_of(&net, &node.identity, r);
                if e.segment(&net) == r.segment {
                    post(node, Item::CatalogEntry(e));
                    mine.entries.insert(r.segment);
                }
            }
            // The commit once sealing has caught up (nothing sealing now), or in the last tenth of the window regardless.
            let late = arcade_app::now() + (s.closes - s.opens) / 10 >= s.closes;
            if !mine.committed && !replicas.is_empty() && (crate::arcseal::sealing().is_none() || late) {
                let Some(payout) = payout(node, &net) else {
                    *NOTE.lock().unwrap() = "no wallet here: make one (or restore it) so this arcade has an address to be paid at".into();
                    return;
                };
                NOTE.lock().unwrap().clear();
                let mut c = RegCommit { owner: me, payout, replicas: commit_pairs(&replicas), anchor: 0, nonce: 0, sig: [0; 64] };
                c.finish(&net, &genesis::list_anchor(&net), registry::STAMP_BITS, &node.identity);
                eprintln!("arc genesis: committing {} replicas", c.replicas.len());
                post(node, Item::RegCommit(c));
                mine.committed = true;
            }
        }
        Phase::Answers1 if !mine.answered_1 => {
            let (Some(b1), _) = beacons(node) else { return };
            let Some(c) = my_commit(&me) else { return };
            let closed = closed_hash(&net);
            let pseed = genesis::proof_seed(&net, &closed, &b1);
            let held: Option<Vec<&crate::arcseal::Replica>> = c.replicas.iter().map(|(seg, _)| replicas.iter().find(|r| r.segment == *seg)).collect();
            let Some(held) = held else { return eprintln!("arc genesis: a replica of our commit isn't here any more") };
            let counts: Vec<u64> = held.iter().map(|r| r.leaves).collect();
            let mut opened = Vec::new();
            for (at, i) in registry::picks(&net, &pseed, &me, &counts) {
                match held[at].open(&me, &[i]) {
                    Ok(mut o) => opened.append(&mut o),
                    Err(e) => return eprintln!("arc genesis: opening a replica: {e}"),
                }
            }
            post(node, Item::RegProof(RegProof { owner: me, leaves: opened }));
            for r in &held {
                let id = block::replica_id(&net, &r.segment, &me);
                let Ok(leaves) = crate::arcaudit::audit_leaves(&net, r, &pseed) else { continue };
                let Ok(root) = merkle::root(&leaves) else { continue };
                let mut ac = AuditCommit { replica: id, pick: 0, root, sig: [0; 64] };
                ac.sig = block::sign(&node.identity, &ac.message(&net, &genesis::audit_pick_id(&pseed)));
                post(node, Item::AuditCommit(ac));
                mine.leaves.insert(id, leaves);
            }
            mine.answered_1 = true;
        }
        Phase::Answers2 if !mine.answered_2 => {
            let (_, Some(b2)) = beacons(node) else { return };
            let Some(c) = my_commit(&me) else { return };
            let closed = closed_hash(&net);
            let oseed = genesis::open_seed(&net, &closed, &b2);
            for (seg, _) in &c.replicas {
                let Some(r) = replicas.iter().find(|r| r.segment == *seg) else { continue };
                let id = block::replica_id(&net, seg, &me);
                let Some(leaves) = mine.leaves.get(&id) else { continue };
                let at: Vec<u64> = (0..params::AUDIT_OPENINGS as u32).map(|k| draw::leaf_pick(&net, &oseed, &id, k, r.leaves)).collect();
                let Ok(opened) = r.open(&me, &at) else { continue };
                let paths: Result<Vec<Vec<Hash>>, _> = at.iter().map(|&i| merkle::path(leaves, i)).collect();
                let Ok(paths) = paths else { continue };
                post(node, Item::AuditOpening(AuditOpening { replica: id, leaves: opened.into_iter().zip(paths).collect() }));
            }
            mine.answered_2 = true;
        }
        Phase::Final => {
            // The assembler signs the final list it made, for every arcade to check its own against (agreed_block0).
            if me == s.assembler && BOARD.get().final_hash.is_none() {
                if let Some((list, _)) = final_list(node) {
                    let h = list.hash(&net);
                    take(Record::Final(h, block::sign(&node.identity, &final_message(&net, &h))));
                    eprintln!("arc genesis: signed the final list {}", hex::encode(h));
                }
            }
            let dir = board_dir(node, &net);
            let out = dir.join("final.json");
            // final.json is written once; block0.json as soon as nothing holds it (launch_hold), so a release that
            // fills in the last launch values still writes it after final.json.
            if !dir.join("block0.json").exists() {
                if let Some((list, struck)) = final_list(node) {
                    let fj = final_json(&net, &list, &struck);
                    if !out.exists() {
                        let _ = std::fs::write(&out, fj.to_string());
                        eprintln!("arc genesis: final list {} ({} owners, {} entries, {} struck) written to {}", hex::encode(list.hash(&net)), list.owners.len(), list.entries.len(), struck.len(), out.display());
                    }
                    let hold = launch_hold(s);
                    if let Some(h) = &hold {
                        *NOTE.lock().unwrap() = h.clone();
                    }
                    if let (Some(b0), (Some(b1), Some(b2)), None) = (&s.block_0, beacons(node), hold) {
                        let closed = closed_hash(&net);
                        let mut chain = b0.clone();
                        chain["net"] = json!(net.key);
                        chain["genesis"] = json!({"time": b0["time"], "difficulty": b0["difficulty"], "closed_list": hex::encode(closed),
                            "final_list": hex::encode(list.hash(&net)), "beacon_1": hex::encode(b1), "beacon_2": hex::encode(b2)});
                        // Mainnet: block 0 names the first code release (§15 step 17), from the settings' block_0.
                        if let Some(code) = b0["code"].as_str() {
                            chain["genesis"]["code"] = json!(code);
                        }
                        chain["segment_bytes"] = json!(s.segment_bytes);
                        chain["list"] = json!({"entries": fj["entries"], "owners": fj["owners"]});
                        // In block_0 "time" is block 0's moment; in chain settings it names the clock ("clock" here).
                        if let Some(o) = chain.as_object_mut() {
                            o.remove("difficulty");
                            match o.remove("clock") {
                                Some(c) => o.insert("time".into(), c),
                                None => o.remove("time"),
                            };
                        }
                        let _ = std::fs::write(dir.join("block0.json"), chain.to_string());
                        eprintln!("arc genesis: block 0 written to {}", dir.join("block0.json").display());
                    }
                }
            }
        }
        _ => {}
    }
}

/// How often the testnet's sealed folders are looked over for replicas to carry over (each seal on the testnet adds one).
const CARRY_EVERY: u64 = 120;
static CARRIED_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Carry over to this list's network the replicas sealed on the chain this arcade runs (crate::arcseal::adopt): those
/// of a chain Earn ARCADE is on for, listed at block 0, of a family block 0 takes, in the form block 0 lists them in
/// (a merge-mined chain's canonical form only where `net` lists it so, rules version 10), and whose entry would pass
/// this list's checks. A merge-mined chain whose form differs (mainnet before version 10) isn't carried: it would be
/// sealed again, so it waits for the operator (`--arc-genesis`) or for block 0's rules to take the canonical form.
fn carry_over(node: &Node, net: &Net) {
    let now = arcade_app::now();
    if now < CARRIED_AT.load(std::sync::atomic::Ordering::Relaxed) + CARRY_EVERY {
        return;
    }
    let Some((from, _, _)) = crate::arcsvc::defined_net() else { return };
    CARRIED_AT.store(now, std::sync::atomic::Ordering::Relaxed);
    let s = SET.get().expect("set");
    let n = crate::arcseal::adopt(
        node,
        &from,
        net,
        |r| {
            crate::arcseg::earn_on(node, &r.chain)
                && r.canon == arcade_arc::segment::canonical_at(net, &r.chain, r.family, 0)
                && check_entry(s, &entry_of(net, &node.identity, r))
        },
        |r| entry_of(net, &node.identity, r).segment(net),
    );
    if n > 0 {
        eprintln!("arc genesis: carried {n} replicas over from {} to {}", from.key, net.key);
    }
}

/// Block 0's chain settings once this arcade's own final list is the one the assembler signed: the path of
/// `block0.json`, to start the network from with no release (main.rs, at the next start from block 0's time on).
/// Refused while the lists differ, so an arcade whose bulletin missed records never starts a chain of its own.
pub fn agreed_block0(node: &Node) -> Result<PathBuf, String> {
    let s = SET.get().ok_or("no genesis list here")?;
    let dir = board_dir(node, &s.net);
    let b0 = dir.join("block0.json");
    if !b0.exists() {
        return Err("block 0 isn't written here yet".into());
    }
    let fj: Value = serde_json::from_slice(&std::fs::read(dir.join("final.json")).map_err(|e| format!("final.json: {e}"))?).map_err(|e| format!("final.json: {e}"))?;
    let own = fj["final_list"].as_str().and_then(|h| hex::decode(h).ok()).ok_or("final.json names no final list")?;
    match BOARD.get().final_hash {
        Some((h, _)) if h[..] == own[..] => Ok(b0),
        Some((h, _)) => Err(format!("this arcade's final list {} isn't the assembler's {}: not starting block 0 from it", hex::encode(&own[..8]), hex::encode(&h[..8]))),
        None => Err("the assembler hasn't signed the final list yet".into()),
    }
}

/// `ARCADE_GENESIS_REHEARSAL=1`: a rehearsal of the list and the move on a closed network (arcades with --no-seeds):
/// block 0's time is the one the list's block0.json names instead of mainnet's 2027-01-01, so it can happen now.
pub fn rehearsal() -> bool {
    std::env::var_os("ARCADE_GENESIS_REHEARSAL").is_some_and(|v| v == "1")
}

/// Block 0's time the move waits for: mainnet's, or in a rehearsal the agreed block0.json's.
fn main_time(dir: &std::path::Path) -> Option<u64> {
    if rehearsal() {
        let v: Value = serde_json::from_slice(&std::fs::read(dir.join("block0.json")).ok()?).ok()?;
        return v["genesis"]["time"].as_u64();
    }
    params::MAINNET.genesis_time
}

/// `--stay-on-testnet`: this arcade doesn't move to mainnet at block 0 (it keeps taking part in the list).
pub static STAY_ON_TESTNET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Written beside `block0.json` once this arcade's final list is the one the assembler signed ([`agreed_block0`]):
/// from block 0's time on, the arcade starts on mainnet ([`mainnet_at_start`]).
const AGREED: &str = "agreed";
/// Written once the welcome to mainnet was shown ([`welcome`]).
const WELCOMED: &str = "welcomed";
/// Written when mainnet couldn't start from the agreed block 0 ([`move_failed`]): the arcade stays on the testnet and
/// doesn't restart for the move again (each start would fail the same way) until the file is gone.
const MOVE_FAILED: &str = "move-failed";

/// The move to mainnet failed at this start: say so, once, and keep the arcade from restarting for it again.
pub fn move_failed(node: &Node, why: &str) {
    let dir = main_board(&node.home);
    let first = !dir.join(MOVE_FAILED).exists();
    let _ = std::fs::write(dir.join(MOVE_FAILED), why);
    if first {
        let _ = node.app.event("arcade", &format!("ARCADE mainnet couldn't start here ({why}): this arcade stays on the testnet; an update with the fix moves it"));
    }
}

fn main_board(home: &std::path::Path) -> PathBuf {
    home.join("arc").join(format!("genesis-{}", params::MAINNET.key))
}

/// The block 0 settings to start this arcade on mainnet from, at its start: once its final list was agreed with the
/// assembler's ([`AGREED`]) and block 0's time has come. Read from the folder alone (no list loaded yet).
pub fn mainnet_at_start(home: &std::path::Path) -> Option<String> {
    let dir = main_board(home);
    if !dir.join(AGREED).exists() || dir.join(MOVE_FAILED).exists() || arcade_app::now() < main_time(&dir)? {
        return None;
    }
    std::fs::read_to_string(dir.join("block0.json")).ok()
}

/// Every round of the list: mark the agreed block 0, and at block 0's time move this arcade from the testnet to
/// mainnet: the clean stop and start an update makes (crate::request_restart), after which [`mainnet_at_start`]
/// picks mainnet. Same folder, same key, same sealed copies, same coin data: nothing is copied or sealed again.
fn switch_check(node: &Node) {
    let s = SET.get().expect("set");
    if s.net != params::MAINNET {
        return;
    }
    let dir = board_dir(node, &s.net);
    if !dir.join(AGREED).exists() {
        if let Ok(_b0) = agreed_block0(node) {
            let fin = BOARD.get().final_hash.map(|x| hex::encode(x.0)).unwrap_or_default();
            if std::fs::write(dir.join(AGREED), fin).is_ok() {
                eprintln!("arc genesis: block 0 agreed with the assembler's final list: this arcade moves to mainnet at block 0");
                let _ = node.app.event("arcade", "ARCADE mainnet's block 0 is agreed: this arcade moves to mainnet at block 0's time (2027-01-01 00:00 UTC) by itself, with the same folder, keys and sealed copies; start it with --stay-on-testnet to stay");
            }
        }
        return;
    }
    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let on_testnet = crate::arcsvc::defined_net().is_some_and(|d| d.0.key == params::TESTNET.key);
    if on_testnet
        && !dir.join(MOVE_FAILED).exists()
        && !STAY_ON_TESTNET.load(std::sync::atomic::Ordering::Relaxed)
        && main_time(&dir).is_some_and(|t| arcade_app::now() >= t)
        && !ASKED.swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        eprintln!("arc genesis: block 0's time: restarting onto ARCADE mainnet");
        let _ = node.app.event("arcade", "ARCADE mainnet has started: this arcade is restarting onto it");
        crate::request_restart();
    }
}

/// What an operator does on mainnet first, shown once after the move (the ledger starts fresh there: no @tag, profile
/// or arcade record carries over from the testnet).
pub const WELCOME: &str = "Welcome to ARCADE mainnet. Your arcade moved over by itself with its keys, sealed copies and coin data, \
and it keeps earning. Your name and pages start fresh here, so publish them again once your first ARCADE has come in: \
1) claim your @tag on ARCADE mainnet (the Claim @tag screen; tag.claim); \
2) publish your profile under it (People, Publish profile; ledger.announce); \
3) inscribe your arcade's pages and .arcade names again (Inscribe; the testnet's stay on the testnet). \
The testnet keeps running on arcades that stayed on it.";

/// After this arcade started on mainnet: the welcome, once (an event the app shows, and the log).
pub fn welcome(node: &Node) {
    let dir = main_board(&node.home);
    if dir.join(WELCOMED).exists() {
        return;
    }
    let _ = node.app.event("arcade", WELCOME);
    eprintln!("arcade: {WELCOME}");
    let _ = std::fs::write(dir.join(WELCOMED), b"1");
}

/// Whether the built-in list ([`MAINNET_SETTINGS`]) is kept at `now`: from now until a week after its block 0.
pub fn builtin_wanted(now: u64) -> bool {
    Settings::parse(MAINNET_SETTINGS).ok().and_then(|s| s.block_0?["time"].as_u64()).is_some_and(|t| now < t + 7 * 24 * 3600)
}

fn my_commit(me: &Key) -> Option<RegCommit> {
    let b = BOARD.get();
    b.items.iter().find_map(|(id, i)| match i {
        Item::RegCommit(c) if c.owner == *me && b.receipts.contains_key(id) => Some(c.clone()),
        _ => None,
    })
}

/// This arcade's address on the network (its wallet's first key on the home chain), as a payout.
fn payout(node: &Node, net: &Net) -> Option<block::Payout> {
    crate::arcseg::own_payout(node, net, node.params)
}

fn final_json(net: &Net, list: &FinalList, struck: &[Struck]) -> Value {
    json!({
        "final_list": hex::encode(list.hash(net)),
        "entries": list.entries.iter().map(|e| {
            let mut b = Vec::new();
            Item::CatalogEntry(e.clone()).encode(&mut b);
            json!({"segment": hex::encode(e.segment(net)), "chain": e.chain, "family": e.family, "first": e.first, "last": e.last, "item": hex::encode(b)})
        }).collect::<Vec<_>>(),
        "owners": list.owners.iter().map(|o| json!({"owner": hex::encode(o.owner), "payout": hex::encode(o.payout),
            "replicas": o.replicas.iter().map(|(s, r)| [hex::encode(s), hex::encode(r)]).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "struck": struck.iter().map(|s| json!({"owner": hex::encode(s.owner), "segment": s.segment.map(hex::encode), "why": s.why})).collect::<Vec<_>>(),
    })
}

fn board_dir(node: &Node, net: &Net) -> PathBuf {
    node.home.join("arc").join(format!("genesis-{}", net.key))
}

// ---------------- start, mesh, API ----------------

/// Whether a genesis list is kept here.
pub fn active() -> bool {
    SET.get().is_some()
}

/// **The mainnet launch is on hold** (no launch date yet): while this is true no arcade keeps, joins or assembles
/// mainnet's genesis list, whatever the settings' dates say and whether or not they were given with `--arc-genesis`.
/// Without a list there is no final list and no block 0.
///
/// To lift it: set every date in `arcmain-genesis.json` for the new launch, move `genesis-arc` out of the assembler's
/// `<home>/arc` if a list was begun on the old dates (its board would be read back into the new list), then make this
/// false in the same release.
pub const MAINNET_ON_HOLD: bool = true;

/// Why `net`'s genesis list isn't kept, if it isn't ([`MAINNET_ON_HOLD`]). The testnet is never held, nor is a
/// rehearsal on a closed network (`ARCADE_GENESIS_REHEARSAL=1`).
fn held(net: &Net, rehearsal: bool) -> Option<&'static str> {
    (MAINNET_ON_HOLD && net.key == params::MAINNET.key && !rehearsal)
        .then_some("the ARCADE mainnet launch is on hold until a new date is set: mainnet's genesis list isn't open")
}

/// Set when a list was asked for here and [`held`] kept it shut, for `arc.genesis` to say so.
static HELD: OnceLock<&'static str> = OnceLock::new();

/// `--arc-genesis <settings>`: keep the bulletin of that list, and take part in it.
pub fn start(node: &Arc<Node>, settings: &std::path::Path) -> Result<(), String> {
    let text = std::fs::read_to_string(settings).map_err(|e| format!("{}: {e}", settings.display()))?;
    start_text(node, &text, false)
}

/// Keep and take part in the list `text` names; `carry_only`: the built-in one ([`Settings::carry_only`]).
pub fn start_text(node: &Arc<Node>, text: &str, carry_only: bool) -> Result<(), String> {
    let mut s = Settings::parse(text)?;
    s.carry_only = carry_only;
    let dir = board_dir(node, &s.net);
    // Not an error: the arcade runs on without the list (an assembler's service would otherwise restart for ever).
    if let Some(why) = held(&s.net, std::env::var("ARCADE_GENESIS_REHEARSAL").is_ok_and(|v| v == "1")) {
        eprintln!("arc genesis: {why}");
        let _ = HELD.set(why);
        return Ok(());
    }
    let _ = SET.set(s);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join("board.bin");
    let saved = std::fs::read(&file).unwrap_or_default();
    BOARD.get().file = None; // replaying: not written again
    let mut n = 0;
    for r in Record::decode_all(&saved) {
        n += take(r) as usize;
    }
    BOARD.get().file = Some(file);
    eprintln!("arc genesis: bulletin of {} with {n} records", SET.get().expect("set").net.key);
    if let Some(h) = launch_hold(SET.get().expect("set")) {
        eprintln!("arc genesis: {h}");
    }
    let node = node.clone();
    std::thread::Builder::new()
        .name("arc genesis".into())
        .spawn(move || loop {
            assemble(&node);
            take_part(&node);
            switch_check(&node);
            std::thread::sleep(Duration::from_secs(2));
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Records this link hasn't been sent.
pub fn tick(peer: &str, link: &mut Link) -> Result<(), LinkError> {
    let Some(s) = SET.get() else { return Ok(()) };
    let due: Vec<u8> = {
        let mut b = BOARD.get();
        let from = b.told.get(peer).copied().unwrap_or(0);
        if from >= b.records.len() {
            return Ok(());
        }
        // At most ~1 MB a frame; the rest next time.
        let mut out = Vec::new();
        let mut to = from;
        while to < b.records.len() && out.len() < (1 << 20) {
            out.extend_from_slice(&b.records[to]);
            to += 1;
        }
        b.told.insert(peer.to_string(), to);
        out
    };
    let mut f = Frame::new(json!({"t": "gb", "op": "r", "net": s.net.key}));
    f.blob = due;
    link.send(&f)
}

/// A "gb" frame: records from a peer.
pub fn on_frame(node: &Node, f: &Frame) {
    let Some(s) = SET.get() else { return };
    if f.head["net"] != s.net.key {
        return;
    }
    let mut new = 0;
    for r in Record::decode_all(&f.blob) {
        new += take(r) as usize;
    }
    if new > 0 {
        assemble(node);
    }
}

/// `arc.genesis`: where the list stands here.
pub fn status(node: &Node) -> Result<Value, String> {
    let s = SET.get().ok_or_else(|| HELD.get().copied().unwrap_or("no genesis list here (start with --arc-genesis)"))?;
    let (b1, b2) = beacons(node);
    let ph = current_phase(node);
    let me = node.identity.verifying_key().to_bytes();
    let closed = closed_list();
    let b = BOARD.get();
    let mine_receipted = b.items.iter().filter(|(id, i)| b.receipts.contains_key(*id) && matches!(i, Item::RegCommit(c) if c.owner == me)).count();
    let assembler_closed = b.closed.map(|x| hex::encode(x.0));
    let assembler_final = b.final_hash.map(|x| hex::encode(x.0));
    let (records, items, receipts) = (b.records.len(), b.items.len(), b.receipts.len());
    drop(b);
    let fin = (ph == Phase::Final).then(|| final_list(node)).flatten();
    Ok(json!({
        "net": s.net.key, "phase": format!("{ph:?}"), "assembler": hex::encode(s.assembler), "i_am_assembler": me == s.assembler,
        "records": records, "items": items, "receipts": receipts,
        "closed": {"entries": closed.entries.len(), "commits": closed.commits.len(), "hash_here": hex::encode(closed.hash(&s.net)), "hash_assembler": assembler_closed.clone(),
                   // The assembler's list left a receipted item out (or took an unreceipted one): corrected (§15 step 16).
                   "corrected": assembler_closed.is_some_and(|a| a != hex::encode(closed.hash(&s.net)))},
        "beacons": [b1.map(hex::encode), b2.map(hex::encode)],
        "my_commit_receipted": mine_receipted > 0,
        "note": NOTE.lock().unwrap().clone(),
        // The built-in list (mainnet's, no flag): taking part with carried-over testnet replicas only.
        "carry_only": s.carry_only,
        // Mainnet's launch decisions still open; block 0 waits for them (launch_hold).
        "launch_open": s.launch_open, "launch_hold": launch_hold(&s),
        "carried": crate::arcseal::replicas(node, &s.net).len(),
        "final_assembler": assembler_final,
        // Block 0 here is the one the assembler signed (agreed_block0): what a release may start the network from.
        "block0_agreed": agreed_block0(node).map(|p| p.display().to_string()).map_err(|e| e),
        "final": fin.map(|(l, st)| json!({"hash": hex::encode(l.hash(&s.net)), "owners": l.owners.len(), "entries": l.entries.len(), "struck": st.len()})),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The assembler's final hash travels as its own record and reads back as one.
    #[test]
    fn mainnet_block_0_waits_for_the_launch_sign_off() {
        let mut v: Value = serde_json::from_str(MAINNET_SETTINGS).unwrap();
        // Released as posted: the decisions are open, so block 0 waits.
        let s = Settings::parse(&v.to_string()).unwrap();
        assert!(!s.launch_open.is_empty() && launch_hold(&s).is_some(), "mainnet's list ships waiting for the launch sign-off");
        assert!(s.launch_open.iter().all(|l| l.contains(": ")), "each open line is \"key: what to decide\"");
        // The code release named but decisions left: still waits, naming the first one.
        v["block_0"]["code"] = json!("ab".repeat(32));
        let s = Settings::parse(&v.to_string()).unwrap();
        assert!(launch_hold(&s).unwrap().contains(&s.launch_open[0]));
        // Every decision taken out: block 0 can be written.
        v["launch_open"] = json!([]);
        assert_eq!(launch_hold(&Settings::parse(&v.to_string()).unwrap()), None);
        // No code release: waits even with nothing open.
        v["block_0"]["code"] = Value::Null;
        assert!(launch_hold(&Settings::parse(&v.to_string()).unwrap()).unwrap().contains("block_0.code"));
        // The testnet (and a rehearsal) never waits on it.
        v["net"] = json!("arctest");
        v["launch_open"] = json!(["x: y"]);
        assert_eq!(launch_hold(&Settings::parse(&v.to_string()).unwrap()), None);
        v["launch_open"] = json!("not a list");
        assert!(Settings::parse(&v.to_string()).is_err());
    }

    #[test]
    fn final_record_round_trips() {
        let recs = vec![Record::Closed([1; 32], [2; 64]), Record::Final([3; 32], [4; 64]), Record::Receipt([5; 32], [6; 64])];
        let blob: Vec<u8> = recs.iter().flat_map(|r| r.encode()).collect();
        assert_eq!(Record::decode_all(&blob), recs);
    }

    /// A lent beacon header must carry real work: Bitcoin's headers of 2025-26 pass, an easy made-up one doesn't.
    #[test]
    fn lent_beacon_headers_need_real_work() {
        let easiest = easiest_beacon_target();
        let today = arcade_chain::pow::target_from_bits(0x1702_3a04).unwrap(); // a Bitcoin block of late 2025
        assert!(today <= easiest);
        assert!(arcade_chain::pow::target_from_bits(0x1d00ffff).unwrap() > easiest);
        assert!(arcade_chain::pow::target_from_bits(0x1b00ffff).unwrap() > easiest, "difficulty 65,536 is far too easy");
    }

    /// An arcade starts on mainnet only with an agreed block 0 and only from block 0's time.
    #[test]
    fn mainnet_only_from_an_agreed_block_0_at_its_time() {
        let home = std::env::temp_dir().join(format!("arcgenesis-switch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let dir = main_board(&home);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("block0.json"), "{}").unwrap();
        assert_eq!(mainnet_at_start(&home), None, "no agreed block 0");
        std::fs::write(dir.join(AGREED), "ab").unwrap();
        let due = arcade_app::now() >= params::MAINNET.genesis_time.unwrap();
        assert_eq!(mainnet_at_start(&home).is_some(), due, "from block 0's time only");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The built-in list is mainnet's, parses, and is kept until a week after its block 0.
    #[test]
    fn builtin_list_is_mainnets() {
        let s = Settings::parse(MAINNET_SETTINGS).expect("arcmain-genesis.json parses");
        assert_eq!(s.net, params::MAINNET);
        assert!(!s.carry_only, "parsed settings are the full kind; the built-in start sets carry_only");
        let t = s.block_0.as_ref().and_then(|b| b["time"].as_u64()).unwrap();
        assert!(builtin_wanted(s.opens - 1) && builtin_wanted(t) && !builtin_wanted(t + 7 * 24 * 3600));
    }
    use arcade_arc::segment;
    use crate::arcseal::Replica;

    #[test]
    fn mainnets_list_is_held_and_no_other() {
        // The settings Martin's assembler starts from, whatever their dates.
        let main = Settings::parse(include_str!("../arcmain-genesis.json")).unwrap();
        assert_eq!(held(&main.net, false).is_some(), MAINNET_ON_HOLD);
        assert!(held(&main.net, true).is_none(), "a closed rehearsal can still run");
        assert!(held(&params::TESTNET, false).is_none(), "the testnet is never held");
    }

    fn replica(net: &Net, key: &ed25519_dalek::SigningKey, family: u8, first: u64) -> Replica {
        let mut r = Replica {
            chain: net.listed[0].to_string(),
            family,
            first,
            last: first + params::RANGE - 1,
            bytes: 1 << 30,
            leaves: 8,
            segment: [0; 32],
            root: [family.wrapping_add(first as u8).wrapping_add(1); 32],
            replica_root: [family ^ 0x5a; 32],
            mask: [0; 32],
            dir: PathBuf::new(),
            canon: false,
        };
        r.segment = entry_of(net, key, &r).segment(net);
        r
    }

    /// 2026-12-07 (the dunes review): an arcade seals its dunes journals (family 14) before the catalog takes them.
    /// Named in the genesis commit, that one segment "isn't on the list" and the owner's whole batch is struck.
    #[test]
    fn a_sealed_family_the_catalog_does_not_take_is_left_out_of_the_genesis_batch() {
        let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        // Mainnet lists dunes from block 0 now (rules version 10 there): a mainnet-like network without version 10 keeps
        // an unlisted family to test.
        const MAIN_BEFORE_V10: Net = Net { rules: &[(2, 0)], ..params::MAINNET };
        for net in [params::TESTNET, MAIN_BEFORE_V10] {
            let listed = vec![replica(&net, &key, segment::FAMILY_BLOCKS, 0), replica(&net, &key, segment::FAMILY_ORD, 0), replica(&net, &key, segment::FAMILY_BLOCKS, params::RANGE)];
            let mut with_dunes = listed.clone();
            // Among the others, as arcseal::replicas sorts them (chain, family, first).
            with_dunes.insert(2, replica(&net, &key, segment::FAMILY_DUNES, 0));
            with_dunes.push(replica(&net, &key, segment::FAMILY_DUNES, params::RANGE));
            assert!(!segment::family_at(&net, segment::FAMILY_DUNES, 0), "this test is about an unlisted family");

            let (plain, batch) = (batch_replicas(&net, listed.clone()), batch_replicas(&net, with_dunes.clone()));
            assert_eq!(plain.len(), 3, "every listed family's replica stays");
            // The entries posted and the one commit are those of the arcade without the dunes replicas, byte for byte.
            let entries = |v: &[Replica]| v.iter()
                .map(|r| {
                    let mut o = Vec::new();
                    Item::CatalogEntry(entry_of(&net, &key, r)).encode(&mut o);
                    o
                })
                .collect::<Vec<_>>();
            assert_eq!(entries(&batch), entries(&plain));
            assert_eq!(commit_pairs(&batch), commit_pairs(&plain));
            let dunes: Vec<Hash> = with_dunes.iter().filter(|r| r.family == segment::FAMILY_DUNES).map(|r| r.segment).collect();
            assert_eq!(dunes.len(), 2);
            assert!(commit_pairs(&batch).iter().all(|(seg, _)| !dunes.contains(seg)), "no dunes segment in the commit");
            // Every entry of the batch is one block 0's catalog takes; the commit names only segments with an entry.
            assert!(batch.iter().all(|r| segment::family_at(&net, r.family, 0)));
            let posted: HashSet<Hash> = batch.iter().map(|r| entry_of(&net, &key, r).segment(&net)).collect();
            assert!(commit_pairs(&batch).iter().all(|(seg, _)| posted.contains(seg)));
        }
    }
}
