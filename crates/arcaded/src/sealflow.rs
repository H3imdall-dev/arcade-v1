//! Seal as you go: what keeps the plain data waiting to be sealed bounded, so a
//! chain's data is never kept twice for long.
//!
//! The settled journal records leave the chain's database for the journal files (arcade_chaindb::jfiles, #441) on the
//! chain's own thread (crate::chains), and sealing a range deletes its files (ChainDb::prune_journals). On top of that,
//! the "seal flow" thread, every 15 s, for each coin kept in full (sealing and its holds only for coins with Earn
//! ARCADE on, the operator's switch, on by default; a coin switched off is only paused by a nearly full drive):
//! - measures the plain data waiting to be sealed: the block bodies in the database and each family's journal files;
//! - holds back the producer of a family at its limit (block download for the blocks, the index for its journals)
//!   until sealing brings it to half the limit; never block download or an index within 1,000 blocks
//!   of the height it follows. History that was waiting when a coin was first seen here with Earn on is a backlog,
//!   sealed at the lowest priority without holding anything: the limit counts only what waits past it. A hold
//!   that sealing can't work off (no progress for 15 minutes) is let go, said;
//! - holds back block download and indexing on a drive with less free space than the floor, until it has the floor
//!   + 5 GB again; sealing goes on, as it frees space;
//! - wakes the sealer when a segment's worth more is waiting; logs a summary every 10 minutes and a stall
//!   when work waits and no segment has closed for 30 minutes.
//!
//! The sealer (crate::arcseg) asks here which family to seal first, whether a family may be tried again after a
//! failure, and at which priority to run.

use crate::node::Node;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(15);
/// Within this many blocks of the height it follows, nothing is held for sealing.
const NEAR_TIP: u64 = 1_000;
/// Downloads resume once the drive has this much more than the floor.
const RESUME_MARGIN: u64 = 5 << 30;
/// A family held at its limit goes on once its waiting data is this far under the limit: half the limit, at most 5 GB
/// (so a small limit on a low-RAM machine always has a point to resume at).
const LIMIT_MARGIN: u64 = 5 << 30;
const DEFAULT_FLOOR: u64 = 10 << 30;
const SUMMARY_EVERY: Duration = Duration::from_secs(600);
const STALL_AFTER: Duration = Duration::from_secs(1800);
/// A hold for sealing that sealing hasn't moved for this long is let go (it can't take that family yet).
const GIVE_UP_HOLD: Duration = Duration::from_secs(900);
/// Free-space samples kept per drive (one per pass): about 30 minutes.
const SAMPLES: usize = 120;
/// About a segment's worth (the network's segment size): more than this newly waiting wakes the sealer.
const KICK_BYTES: u64 = 16 << 20;

const LIMIT_KEY: &[u8] = b"sealflow:limit";
const AUTO_COMPACT_KEY: &[u8] = b"sealflow:auto_compact";
/// A chain's file is compacted on its own when this much of it is free pages (and the share below).
const COMPACT_MIN_FREE: u64 = 20 << 30;
const COMPACT_SHARE: f64 = 0.15;
/// At most one automatic compaction per chain in this long.
const COMPACT_EVERY: Duration = Duration::from_secs(6 * 3600);
/// Room kept on the drive beyond the compacted copy's size.
const COMPACT_ROOM: u64 = 10 << 30;
const FLOOR_KEY: &[u8] = b"sealflow:floor";
/// sealflow:compacted:<chain key>: when its last automatic compaction started (unix seconds), so a restart keeps to
/// COMPACT_EVERY.
const COMPACTED_KEY: &str = "sealflow:compacted:";
/// sealflow:backlog:<chain key>:<family>: the history waiting from before seal as you go (bytes), [`backlog_now`].
const BACKLOG_KEY: &str = "sealflow:backlog:";
/// A backlog is saved again once sealing has brought it down by this much (or to nothing).
const BACKLOG_STEP: u64 = 256 << 20;

/// The backlog of a family now that `waiting` waits, from the one saved (`saved`; None the first time the coin is
/// seen with Earn on): all of what waits the first time, then never more than what waits (sealing works it down,
/// and it never grows back). Whether to save it again with it.
fn backlog_now(saved: Option<u64>, waiting: u64) -> (u64, bool) {
    match saved {
        None => (waiting, true),
        Some(b) if waiting < b => (waiting, b - waiting >= BACKLOG_STEP || waiting == 0),
        Some(b) => (b, false),
    }
}

/// What of `waiting` counts against the limit: what waits past the backlog.
fn past_backlog(waiting: u64, backlog: u64) -> u64 {
    waiting.saturating_sub(backlog)
}

/// What of a family's `waiting` counts against the limit: nothing when Earn ARCADE is off for its coin (it isn't
/// sealed, so its producers are never held for sealing), else what waits past its backlog.
fn counted(earn: bool, waiting: u64, backlog: u64) -> u64 {
    if earn {
        past_backlog(waiting, backlog)
    } else {
        0
    }
}

fn last_compacted(node: &Node, key: &str) -> Option<u64> {
    read_u64(node, format!("{COMPACTED_KEY}{key}").as_bytes())
}

fn note_compacted(node: &Node, key: &str, at: u64) {
    let k = format!("{COMPACTED_KEY}{key}");
    if let Err(e) = node.app.store.write(|w| w.put(arcade_app::META, k.as_bytes(), at.to_string().as_bytes())) {
        eprintln!("seal flow: {key}: the time of its automatic compaction wasn't saved: {e}");
    }
}

/// How long until chain `key` may be compacted automatically again, from the last start (unix seconds), at `now`.
fn compact_wait(last: Option<u64>, now: u64) -> Option<Duration> {
    let since = now.saturating_sub(last?);
    (since < COMPACT_EVERY.as_secs()).then(|| Duration::from_secs(COMPACT_EVERY.as_secs() - since))
}

/// The default limit: an eighth of the RAM, so the data waiting stays in the page cache and is sealed from memory
///. 1 GB at least.
pub fn default_limit() -> u64 {
    crate::initsync::mem_total().map(|m| m / 8).unwrap_or(4 << 30).max(1 << 30)
}

fn read_u64(node: &Node, k: &[u8]) -> Option<u64> {
    node.app.store.read(|r| r.get(arcade_app::META, k)).ok().flatten().and_then(|v| String::from_utf8(v).ok()).and_then(|s| s.parse().ok())
}

/// Data waiting to be sealed per chain and family before its producer waits (bytes).
pub fn limit(node: &Node) -> u64 {
    read_u64(node, LIMIT_KEY).unwrap_or_else(default_limit)
}

/// Where a family held at `limit` goes on: [`LIMIT_MARGIN`] under it, or half of it when that is less.
pub fn resume_at(limit: u64) -> u64 {
    limit - LIMIT_MARGIN.min(limit / 2)
}

/// Whether chain files are compacted automatically after large seals (on unless turned off).
pub fn auto_compact(node: &Node) -> bool {
    node.app.store.read(|r| r.get(arcade_app::META, AUTO_COMPACT_KEY)).ok().flatten().is_none_or(|v| v.as_slice() != b"0")
}

/// Free space under which a drive's chains stop downloading and indexing (bytes).
pub fn floor(node: &Node) -> u64 {
    read_u64(node, FLOOR_KEY).unwrap_or(DEFAULT_FLOOR)
}

/// seal.flow_set: limit_gb and floor_gb (either; "default" or null puts it back to the default).
pub fn set(node: &Node, req: &Value) -> Result<Value, String> {
    let put = |k: &[u8], v: &Value, least: f64, name: &str| -> Result<(), String> {
        if v.is_null() || v.as_str() == Some("default") {
            return node.app.store.write(|w| w.del(arcade_app::META, k).map(|_| ())).map_err(|e| e.to_string());
        }
        let gb = v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).ok_or_else(|| format!("{name}: a number of GB"))?;
        if !(gb >= least && gb <= 1_000_000.0) {
            return Err(format!("{name}: at least {least} GB"));
        }
        let bytes = (gb * (1u64 << 30) as f64) as u64;
        node.app.store.write(|w| w.put(arcade_app::META, k, bytes.to_string().as_bytes())).map_err(|e| e.to_string())
    };
    let (l, f, a) = (req.get("limit_gb"), req.get("floor_gb"), req.get("auto_compact"));
    if l.is_none() && f.is_none() && a.is_none() {
        return Err("limit_gb, floor_gb or auto_compact required".into());
    }
    if let Some(v) = a {
        let on = v.as_bool().ok_or("auto_compact: true or false")?;
        node.app.store.write(|w| w.put(arcade_app::META, AUTO_COMPACT_KEY, if on { b"1" } else { b"0" })).map_err(|e| e.to_string())?;
    }
    if let Some(v) = l {
        put(LIMIT_KEY, v, 0.5, "limit_gb")?;
    }
    if let Some(v) = f {
        put(FLOOR_KEY, v, 1.0, "floor_gb")?;
    }
    eprintln!("seal flow: limit {:.1} GB, drive floor {:.1} GB, automatic compaction {}", gb(limit(node)), gb(floor(node)), if auto_compact(node) { "on" } else { "off" });
    Ok(json!({"limit": limit(node), "floor": floor(node), "auto_compact": auto_compact(node)}))
}

fn gb(b: u64) -> f64 {
    b as f64 / (1u64 << 30) as f64
}

/// One chain as the last pass saw it.
#[derive(Clone, Default)]
struct View {
    name: &'static str,
    c: u16,
    /// Block bodies still in the database (not sealed yet), journal rows still in the table, journal files per family.
    blocks: u64,
    rows: u64,
    files: Vec<(u8, u64)>,
    db_file: u64,
    live: u64,
    /// The chain's index folder: copied with the file when it is moved or compacted.
    index_files: u64,
    sealed: u64,
    tip: u64,
    best: u64,
    drive: String,
    hold_blocks: Option<String>,
    hold_index: BTreeMap<String, String>,
    notes: Vec<String>,
    /// Its blocks and coins wait for its own install or index build.
    blocks_wait: bool,
    /// What other arcades report this chain takes with its indexes, less its database now: what is left to come.
    left: u64,
    /// Automatic compaction: what the Manage box says about it.
    compact: String,
    /// When its last automatic compaction started (unix seconds, saved).
    last_compacted: Option<u64>,
    /// Earn ARCADE is on for it (the operator's switch, on by default): only then is it sealed, and held for sealing.
    earn: bool,
    /// Read before the flow's lock is taken: by family that may be held, the height sealed through, and for a
    /// journal family how far its index is.
    progress: BTreeMap<u8, u64>,
    indexed: BTreeMap<u8, u64>,
    /// An address build or bulk index build runs on it.
    building: bool,
    /// By family: the history that was waiting when seal as you go first saw the coin with Earn on, as sealing has
    /// worked it down (saved, [`backlog_now`]). Sealed at the lowest priority without holding anything; the limit
    /// holds apply to what waits past it.
    backlog: BTreeMap<u8, u64>,
}

/// An automatic compaction started: when, the chain, and its file's size before.
struct Compaction {
    started: Instant,
    c: u16,
    before: u64,
    running: bool,
    /// What the last one gave back and how long it took (shown under the setting).
    last: Option<String>,
}

#[derive(Default)]
struct Drive {
    free: u64,
    total: u64,
    paused: bool,
    samples: VecDeque<(Instant, u64)>,
}

struct Failure {
    tries: u32,
    until: Instant,
    why: String,
}

struct Flow {
    chains: BTreeMap<String, View>,
    /// Families over their limit now (they stay so until under half of it).
    over: BTreeSet<(u16, u8)>,
    /// Holds for sealing, since when, and the sealed position then: (since, sealed through).
    holding: BTreeMap<(u16, u8), (Instant, u64)>,
    /// Holds let go because sealing couldn't take the family: why.
    let_go: BTreeMap<(u16, u8), String>,
    drives: BTreeMap<String, Drive>,
    failures: BTreeMap<(String, u8), Failure>,
    /// Segments closed: (when, chain, family, bytes), the last hour.
    closed: VecDeque<(Instant, String, u8, u64)>,
    last_close: Option<Instant>,
    /// Bytes the sealer read, and of those from the drive, since the last summary.
    read_units: u64,
    read_disk: u64,
    /// Listed segments that differ from this arcade's copy (crate::arcfraud): when each was last logged.
    mismatches: BTreeMap<String, Instant>,
    over_any: bool,
    waiting_at_kick: u64,
    compactions: BTreeMap<String, Compaction>,
}

static FLOW: Mutex<Flow> = Mutex::new(Flow {
    chains: BTreeMap::new(),
    over: BTreeSet::new(),
    holding: BTreeMap::new(),
    let_go: BTreeMap::new(),
    drives: BTreeMap::new(),
    failures: BTreeMap::new(),
    closed: VecDeque::new(),
    last_close: None,
    read_units: 0,
    read_disk: 0,
    mismatches: BTreeMap::new(),
    over_any: false,
    waiting_at_kick: 0,
    compactions: BTreeMap::new(),
});

// ---------------- asked by the chain threads and the sealer ----------------

/// Why chain `c`'s block download waits now (None: it doesn't).
pub fn hold_blocks(c: u16) -> Option<String> {
    FLOW.lock().unwrap().chains.values().find(|v| v.c == c).and_then(|v| v.hold_blocks.clone())
}

/// Why chain `c`'s index `indexer` (ord.v1, ledger.v1, ...) waits now.
pub fn hold_index(c: u16, indexer: &str) -> Option<String> {
    FLOW.lock().unwrap().chains.values().find(|v| v.c == c).and_then(|v| v.hold_index.get(indexer).cloned())
}

/// Data waiting to be sealed of a chain's family, as last measured (the sealer takes the most first). The
/// coins family counts with the blocks: they are sealed together.
pub fn waiting_of(key: &str, family: u8) -> u64 {
    let f = FLOW.lock().unwrap();
    let Some(v) = f.chains.get(key) else { return 0 };
    if family == arcade_arc::segment::FAMILY_BLOCKS || family == arcade_arc::segment::FAMILY_COINS {
        return v.blocks;
    }
    v.files.iter().find(|x| x.0 == family).map(|x| x.1).unwrap_or(0)
}

/// Whether a family may be sealed now: not while it waits out a failure.
pub fn may_try(key: &str, family: u8) -> bool {
    FLOW.lock().unwrap().failures.get(&(key.to_string(), family)).is_none_or(|f| Instant::now() >= f.until)
}

pub fn seal_ok(key: &str, family: u8) {
    FLOW.lock().unwrap().failures.remove(&(key.to_string(), family));
}

/// A seal of this family failed: how long until it is tried again (1, 5, then 15 minutes).
pub fn seal_failed(key: &str, family: u8, why: &str) -> Duration {
    let mut f = FLOW.lock().unwrap();
    let e = f.failures.entry((key.to_string(), family)).or_insert(Failure { tries: 0, until: Instant::now(), why: String::new() });
    e.tries += 1;
    let wait = Duration::from_secs(match e.tries {
        1 => 60,
        2 => 300,
        _ => 900,
    });
    e.until = Instant::now() + wait;
    e.why = why.to_string();
    wait
}

/// The sealing thread's priority: the lowest, or the CPU level's own while data waiting to be sealed is over its
/// limit somewhere. The cores it takes are the CPU level's either way (crate::cpu::cores).
pub fn set_seal_priority() {
    if !FLOW.lock().unwrap().over_any {
        crate::rulecheck::lowest_priority();
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let tid = crate::rulecheck::thread_id();
        if tid > 0 {
            unsafe {
                libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, crate::cpu::level().nice());
                // ioprio_set(IOPRIO_WHO_PROCESS, tid, IOPRIO_CLASS_BE << 13 | 4): the normal class.
                libc::syscall(libc::SYS_ioprio_set, 1, tid as libc::c_long, ((2 << 13) | 4) as libc::c_long);
            }
        }
    }
}

/// Bytes this thread has read from the drive so far (Linux; 0 elsewhere).
pub fn thread_read_bytes() -> u64 {
    std::fs::read_to_string("/proc/thread-self/io")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("read_bytes: ").and_then(|v| v.trim().parse().ok())))
        .unwrap_or(0)
}

/// The sealer read `units` bytes of plain data, `disk` of them from the drive.
pub fn note_read(units: u64, disk: u64) {
    let mut f = FLOW.lock().unwrap();
    f.read_units += units;
    f.read_disk += disk.min(units);
}

/// A segment closed (its plain copy goes).
pub fn note_close(chain: &str, family: u8, bytes: u64) {
    let mut f = FLOW.lock().unwrap();
    let now = Instant::now();
    f.closed.push_back((now, chain.to_string(), family, bytes));
    while f.closed.front().is_some_and(|c| now.duration_since(c.0) > Duration::from_secs(3600)) {
        f.closed.pop_front();
    }
    f.last_close = Some(now);
}

/// A listed segment differs from this arcade's copy (crate::arcfraud): whether to log it now (once an hour each).
pub fn mismatch(what: &str) -> bool {
    let mut f = FLOW.lock().unwrap();
    let now = Instant::now();
    match f.mismatches.get(what) {
        Some(t) if now.duration_since(*t) < Duration::from_secs(3600) => false,
        _ => {
            f.mismatches.insert(what.to_string(), now);
            true
        }
    }
}

// ---------------- the thread ----------------

/// When the flow started: with no segment closed since, the stall check counts from here.
static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

pub fn start(node: Arc<Node>) {
    let _ = STARTED.set(Instant::now());
    let _ = std::thread::Builder::new().name("seal flow".into()).spawn(move || {
        std::thread::sleep(Duration::from_secs(30));
        let mut last_summary = Instant::now();
        // The first stall check comes STALL_AFTER after the start (it fired 12 s after one).
        let mut last_stall = Instant::now();
        loop {
            if arcade_chaindb::db::STOPPING.load(Ordering::Relaxed) {
                return;
            }
            pass(&node);
            if last_summary.elapsed() >= SUMMARY_EVERY {
                summary(&node);
                last_summary = Instant::now();
            }
            if last_stall.elapsed() >= STALL_AFTER && stalled(&node) {
                last_stall = Instant::now();
            }
            std::thread::sleep(EVERY);
        }
    });
}

/// The coins kept here in full with their runs (not the ARCADE chain: it seals its own as it writes).
fn kept_runs(node: &Node) -> Vec<Arc<crate::chains::ChainRun>> {
    node.extra
        .lock()
        .unwrap()
        .values()
        .filter(|r| r.mode == "full" && !crate::arcsvc::runs(r.params))
        .cloned()
        .collect()
}

fn pass(node: &Arc<Node>) {
    let lim = limit(node);
    let fl = floor(node);
    let net = crate::arcseg::listing_at().map(|x| x.0);
    let replicas = net.as_ref().map(|n| crate::arcseal::replicas(node, n)).unwrap_or_default();
    let mut views = BTreeMap::new();
    let mut drives_seen: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let runs = kept_runs(node);
    let keep: BTreeSet<String> = runs.iter().map(|r| r.params.key.to_string()).collect();
    for run in runs {
        let p = run.params;
        let c = p.chain_no;
        let key = p.key;
        if crate::chaindrive::moving(key) || run.stop.load(Ordering::Relaxed) {
            continue;
        }
        let mut v = View { name: p.name, c, ..Default::default() };
        // An index taken in as a copy (its journals don't run from its start) can't be sealed here.
        for &(fam, _) in crate::arcseg::journaled() {
            if node.chain.journal_from(c, fam).ok().flatten().is_some() && crate::arcseg::journal_span(node, p, fam).is_none() {
                v.notes.push(format!("the {} index came from a copy: rebuild it to seal and earn it", crate::arcseg::family_name(fam)));
            }
        }
        if let Ok((blocks, rows, files)) = node.chain.waiting_bytes(c) {
            (v.blocks, v.rows, v.files) = (blocks, rows, files);
        }
        v.db_file = node.chain.file_bytes(c);
        v.live = node.chain.live_bytes(c).unwrap_or(0);
        v.last_compacted = last_compacted(node, key);
        v.earn = crate::arcseg::earn_on(node, key);
        let mut fams: Vec<(u8, u64)> = vec![(arcade_arc::segment::FAMILY_BLOCKS, 0)];
        fams.extend(v.files.iter().copied());
        for (fam, _) in fams {
            let k = format!("{BACKLOG_KEY}{key}:{fam}");
            if !v.earn {
                // Switched off: switched on again later, what waits then is history again.
                if read_u64(node, k.as_bytes()).is_some() {
                    let _ = node.app.store.write(|w| w.del(arcade_app::META, k.as_bytes()).map(|_| ()));
                }
                continue;
            }
            // (The blocks' waiting bytes are measured below.)
            v.backlog.insert(fam, read_u64(node, k.as_bytes()).unwrap_or(u64::MAX));
        }
        v.index_files = crate::initsync::dir_bytes(&node.chain.own_dir(c).join(arcade_chaindb::ixset::DIR));
        v.sealed = replicas.iter().filter(|r| r.chain == key).map(|r| r.bytes).sum();
        v.blocks_wait = crate::arcseg::blocks_held(node, c);
        v.left = install_left(node, key, &run.indexes, v.db_file);
        v.tip = node.chain.tip(c).ok().flatten().map(|t| t.height as u64).unwrap_or(0);
        // Once blocks are sealed, their stubs stay in the block table and its pages don't shrink, so the
        // table's size overstates what waits. Measure by heights instead: the bytes of the blocks from the sealed
        // point up to the tip, from the catalog's per-range measure (kept per range of 10,000), the part not
        // measured yet at the measured part's average. Never more than the table.
        if let Some(n) = net.as_ref() {
            v.blocks = blocks_waiting(node, n, p, v.tip, v.blocks);
        }
        // The backlog as sealing has worked it down (saved when it moves).
        let waiting: Vec<(u8, u64)> = std::iter::once((arcade_arc::segment::FAMILY_BLOCKS, v.blocks)).chain(v.files.iter().copied()).collect();
        for (fam, w) in waiting {
            let Some(saved) = v.backlog.get(&fam).copied() else { continue };
            let (b, save) = backlog_now((saved != u64::MAX).then_some(saved), w);
            if save {
                let k = format!("{BACKLOG_KEY}{key}:{fam}");
                if let Err(e) = node.app.store.write(|wr| wr.put(arcade_app::META, k.as_bytes(), b.to_string().as_bytes())) {
                    eprintln!("seal flow: {key}: its backlog wasn't saved: {e}");
                }
            }
            v.backlog.insert(fam, b);
        }
        // What deciding its holds needs from the disks, read here, outside the flow's lock: only for the families
        // that may be over their limit.
        for (fam, w) in std::iter::once((arcade_arc::segment::FAMILY_BLOCKS, v.blocks)).chain(v.files.iter().copied()) {
            if counted(v.earn, w, v.backlog.get(&fam).copied().unwrap_or(0)) <= resume_at(lim) {
                continue;
            }
            v.progress.insert(fam, net.as_ref().map(|n| crate::arcseg::family_progress(node, n, p, fam).0).unwrap_or(0));
            if let Some(&(_, ix)) = crate::arcseg::journaled().iter().find(|j| j.0 == fam) {
                v.indexed.insert(fam, node.chain.indexed_to(c, ix).ok().flatten().unwrap_or(0) as u64);
            }
        }
        v.building = crate::addrsvc::building(c) || crate::ixinitsvc::building(c);
        if !v.earn {
            v.notes.push(format!("Earn ARCADE is off for {}: it isn't sealed here, and nothing waits for sealing (only a nearly full drive pauses it)", p.name));
        } else {
            let history: u64 = v.backlog.values().sum();
            if history >= 1 << 30 {
                v.notes.push(format!("{:.1} GB of history from before seal as you go is sealed at the lowest priority without holding downloads or indexing; the limit holds what comes past it", gb(history)));
            }
        }
        let header = node.chain.best_header(c).ok().flatten().and_then(|h| node.chain.header(c, &h).ok().flatten()).map(|r| r.height as u64).unwrap_or(0);
        let lent = node.offers_for(key).iter().map(|o| o.3).max().unwrap_or(0);
        v.best = header.max(lent).max(run.peer_tip.load(Ordering::Relaxed) as u64);
        let dir = node.chain.own_dir(c);
        let probe = dir.ancestors().find(|a| a.exists()).map(|a| a.to_path_buf()).unwrap_or_else(|| node.home.clone());
        if let Some((total, free)) = crate::diskfree::space(&probe) {
            let id = mount_of(&probe);
            drives_seen.insert(id.clone(), (free, total));
            v.drive = id;
        }
        views.insert(key.to_string(), (v, run.clone()));
    }

    // Read before the flow's lock: the chain threads ask it every loop (hold_blocks), so it is held only to read
    // and write its state; the disks, the store and the events are touched outside it.
    let auto = auto_compact(node);
    let earn_why = crate::arcseg::earn_state()["why"].as_str().unwrap_or("").to_string();
    let sealing_now = crate::arcseal::sealing().map(|s| s.0);
    let finished: Vec<(String, u16)> = FLOW.lock().unwrap().compactions.iter().filter(|(k, x)| x.running && !crate::chaindrive::moving(k)).map(|(k, x)| (k.clone(), x.c)).collect();
    let after_sizes: BTreeMap<String, u64> = finished.into_iter().map(|(k, c)| (k, node.chain.file_bytes(c))).collect();
    let mut events: Vec<String> = Vec::new();
    // Drives: free space, its trend, and the floor.
    let mut f = FLOW.lock().unwrap();
    let now = Instant::now();
    for (id, (free, total)) in &drives_seen {
        let d = f.drives.entry(id.clone()).or_default();
        (d.free, d.total) = (*free, *total);
        d.samples.push_back((now, *free));
        while d.samples.len() > SAMPLES {
            d.samples.pop_front();
        }
        let was = d.paused;
        d.paused = if was { *free < fl + RESUME_MARGIN } else { *free < fl };
        if d.paused != was {
            let line = if d.paused {
                format!("drive {id} almost full ({:.1} GB free, under {:.0} GB): block downloads and indexing on it are paused; sealing goes on. Free some space or move a chain to another drive.", gb(*free), gb(fl))
            } else {
                format!("drive {id} has {:.1} GB free again: block downloads and indexing on it go on", gb(*free))
            };
            eprintln!("seal flow: {line}");
            events.push(line);
        }
    }
    let mut over_any = false;
    let mut waiting_all = 0u64;
    let mut to_compact = Vec::new();
    // Automatic compactions that have finished: say what came back.
    for (k, after) in after_sizes {
        if let Some(x) = f.compactions.get_mut(&k).filter(|x| x.running) {
            x.running = false;
            let took = x.started.elapsed().as_secs();
            let line = format!(
                "{k}: automatic compaction done in {}h {:02}m: database file {:.1} GB (was {:.1} GB, {:.1} GB back)",
                took / 3600,
                took % 3600 / 60,
                gb(after),
                gb(x.before),
                gb(x.before.saturating_sub(after))
            );
            x.last = Some(line.clone());
            eprintln!("seal flow: {line}");
            events.push(format!("seal flow: {line}"));
        }
    }
    for (key, (mut v, run)) in views {
        let p = run.params;
        let c = v.c;
        if v.earn {
            waiting_all += v.blocks + v.files.iter().map(|x| x.1).sum::<u64>() + v.rows;
        }
        let disk_paused = f.drives.get(&v.drive).is_some_and(|d| d.paused);
        // Families and their waiting data: the blocks, each journal family (its files, the table's rows with the biggest).
        let mut fams: Vec<(u8, u64)> = vec![(arcade_arc::segment::FAMILY_BLOCKS, v.blocks)];
        fams.extend(v.files.iter().copied());
        for (fam, w) in fams.clone() {
            let k = (c, fam);
            let was = f.over.contains(&k);
            // Earn off: never held for sealing (it isn't sealed). The history from before counts for nothing.
            let w = counted(v.earn, w, v.backlog.get(&fam).copied().unwrap_or(0));
            let now_over = if was { w > resume_at(lim) } else { w >= lim };
            if now_over {
                f.over.insert(k);
            } else {
                f.over.remove(&k);
                f.holding.remove(&k);
                f.let_go.remove(&k);
            }
        }
        // Blocks: download waits while the blocks waiting are over the limit, unless the chain is
        // near the height it follows, or the blocks can't be sealed yet (an install or index build first).
        let blocks_over = f.over.contains(&(c, arcade_arc::segment::FAMILY_BLOCKS));
        let near = v.tip + NEAR_TIP >= v.best;
        let sealed_through = |fam: u8| v.progress.get(&fam).copied().unwrap_or(0);
        if blocks_over {
            if v.blocks_wait {
                v.notes.push(format!("{:.1} GB of blocks wait to be sealed: they are sealed once {} has finished installing and building its indexes", gb(v.blocks), p.name));
            } else if !near {
                if let Some(why) = hold_or_let_go(&mut f, &mut events, &earn_why, (c, arcade_arc::segment::FAMILY_BLOCKS), sealed_through(arcade_arc::segment::FAMILY_BLOCKS), p.name, "blocks") {
                    v.hold_blocks = Some(format!("paused: sealing catching up ({:.1} of {:.1} GB of new blocks waiting; goes on at {:.1} GB) {why}", gb(past_backlog(v.blocks, v.backlog.get(&arcade_arc::segment::FAMILY_BLOCKS).copied().unwrap_or(0))), gb(lim), gb(resume_at(lim))).trim_end().to_string());
                    over_any = true;
                }
            }
        }
        // Each journal family's index: waits while its files are over the limit, unless it is near the tip.
        for (fam, w) in v.files.clone() {
            if !f.over.contains(&(c, fam)) {
                continue;
            }
            let Some(&(_, ix)) = crate::arcseg::journaled().iter().find(|j| j.0 == fam) else { continue };
            let at = v.indexed.get(&fam).copied().unwrap_or(0);
            if at + NEAR_TIP >= v.tip {
                continue;
            }
            let what = crate::arcseg::family_name(fam);
            if let Some(why) = hold_or_let_go(&mut f, &mut events, &earn_why, (c, fam), sealed_through(fam), p.name, what) {
                v.hold_index.insert(ix.to_string(), format!("paused: sealing catching up ({:.1} of {:.1} GB of the {what} journal waiting; goes on at {:.1} GB) {why}", gb(past_backlog(w, v.backlog.get(&fam).copied().unwrap_or(0))), gb(lim), gb(resume_at(lim))).trim_end().to_string());
                over_any = true;
            }
        }
        // The drive's floor holds everything on it, near the tip too.
        if disk_paused {
            let free = f.drives.get(&v.drive).map(|d| d.free).unwrap_or(0);
            let why = format!("paused: drive almost full ({:.1} GB free; goes on at {:.0} GB free). Free some space or move a chain to another drive.", gb(free), gb(fl + RESUME_MARGIN));
            v.hold_blocks = Some(why.clone());
            for i in &run.indexes {
                let n = crate::chains::indexer_name(i);
                if !n.is_empty() {
                    v.hold_index.insert(n.to_string(), why.clone());
                }
            }
            v.hold_index.insert("ord.v1".into(), why);
        }
        // Compact the file on its own when sealing has left much of it free pages.
        v.compact = compact_check(&mut f, &key, &v, auto, fl, sealing_now.as_deref(), &mut to_compact);
        // A bulk index build (ixbulk) waits at its next save point.
        arcade_chaindb::ixbulk::set_index_hold(c, v.hold_index.get("ord.v1").cloned());
        for (k, why) in f.let_go.iter().filter(|(k, _)| k.0 == c) {
            v.notes.push(format!("{} not held: {why}", crate::arcseg::family_name(k.1)));
        }
        f.chains.insert(key, v);
    }
    f.over_any = over_any;
    // Chains no longer kept (a chain moving keeps its last view).
    f.chains.retain(|k, _| keep.contains(k));
    // Wake the sealer when a segment's worth more is waiting, or anything is held for it.
    let kick = over_any || waiting_all >= f.waiting_at_kick + KICK_BYTES;
    if kick || waiting_all < f.waiting_at_kick {
        f.waiting_at_kick = waiting_all;
    }
    drop(f);
    for line in events {
        let _ = node.app.event("chains", &line);
    }
    start_compactions(node, to_compact);
    if kick && crate::arcseal::sealing().is_none() {
        crate::arcseg::kick();
    }
}

/// Start an automatic compaction of a chain's file when it is due, and what the Manage box says about it. Due
/// when the free pages inside the file pass max(COMPACT_MIN_FREE, COMPACT_SHARE of the file), no install or index build
/// runs on the chain, the drive has room for the compacted copy, and none ran on it for COMPACT_EVERY.
fn compact_check(f: &mut Flow, key: &str, v: &View, auto: bool, fl: u64, sealing_now: Option<&str>, start: &mut Vec<(String, u16, u64, u64)>) -> String {
    let inside = v.db_file.saturating_sub(v.live);
    let threshold = COMPACT_MIN_FREE.max((v.db_file as f64 * COMPACT_SHARE) as u64);
    if let Some(x) = f.compactions.get(key).filter(|x| x.running) {
        return format!("compacting automatically now (started {} min ago)", x.started.elapsed().as_secs() / 60);
    }
    if !auto {
        return format!("automatic compaction is off ({:.1} GB of free pages inside the file)", gb(inside));
    }
    let when = format!("compacts automatically when more than {:.0} GB of its file is free pages (now {:.1} GB)", gb(threshold), gb(inside));
    if inside <= threshold || v.db_file == 0 {
        return when;
    }
    if v.blocks_wait || v.building {
        return format!("{:.1} GB of free pages inside the file: compacts automatically once its install and index builds are done", gb(inside));
    }
    // At most once per COMPACT_EVERY, across restarts too (the start is saved), and a refusal this run waits as long.
    let this_run = f.compactions.get(key).and_then(|x| COMPACT_EVERY.checked_sub(x.started.elapsed()));
    if let Some(left) = this_run.max(compact_wait(v.last_compacted, arcade_app::now())) {
        return format!("{:.1} GB of free pages inside the file: compacts again in {} min (at most once every 6 hours)", gb(inside), left.as_secs() / 60);
    }
    let free = f.drives.get(&v.drive).map(|d| d.free).unwrap_or(0);
    // The copy is the live pages, and the journal and index files copied beside it (ChainDb::relocate).
    let copy = v.live + v.files.iter().map(|x| x.1).sum::<u64>() + v.index_files;
    if free < copy + COMPACT_ROOM + fl {
        return format!("{:.1} GB of free pages inside the file, but the drive has {:.1} GB free and the compacted copy needs about {:.1} GB: waiting for room", gb(inside), gb(free), gb(copy + COMPACT_ROOM));
    }
    // Not in the middle of sealing one of its segments: the next pass.
    if sealing_now.is_some_and(|s| s.starts_with(&format!("{key} "))) {
        return format!("{:.1} GB of free pages inside the file: compacts automatically once the segment being sealed is done", gb(inside));
    }
    start.push((key.to_string(), v.c, v.db_file, v.live));
    "starting an automatic compaction".into()
}

/// Start the automatic compactions decided this pass (outside the flow's lock: the move stops and restarts the chain).
fn start_compactions(node: &Arc<Node>, start: Vec<(String, u16, u64, u64)>) {
    for (key, c, before, live) in start {
        let inside = before.saturating_sub(live);
        let r = crate::chaindrive::start(node, &key, "compact");
        if r.is_ok() {
            note_compacted(node, &key, arcade_app::now());
        }
        let running = match &r {
            Ok(_) => {
                let line = format!("{key}: automatic compaction: {:.1} GB of its {:.1} GB file is free pages after sealing; writing a compacted copy (about {:.1} GB)", gb(inside), gb(before), gb(live));
                eprintln!("seal flow: {line}");
                let _ = node.app.event("chains", &format!("seal flow: {line}"));
                true
            }
            Err(e) => {
                // Not tried again for COMPACT_EVERY (a refusal is said once).
                eprintln!("seal flow: {key}: automatic compaction not started: {e}");
                false
            }
        };
        FLOW.lock().unwrap().compactions.insert(key, Compaction { started: Instant::now(), c, before, running, last: None });
    }
}

/// Blocks waiting to be sealed by heights: `table` (the block table's size) while nothing is sealed or measured.
fn blocks_waiting(node: &Node, net: &arcade_arc::params::Net, p: &arcade_chain::params::ChainParams, tip: u64, table: u64) -> u64 {
    let fam = arcade_arc::segment::FAMILY_BLOCKS;
    let sealed = crate::arcseg::family_progress(node, net, p, fam).0;
    if sealed == 0 {
        return table;
    }
    let Some((above, all, reached)) = crate::arcseg::measured_from(p, fam, sealed) else { return table };
    let end = tip + 1;
    let measured_heights = reached.saturating_sub(sealed);
    let per = if measured_heights > 0 { above / measured_heights } else { all / reached.max(1) };
    let rest = end.saturating_sub(reached.max(sealed));
    above.saturating_add(rest.saturating_mul(per)).min(table)
}

/// A family held for sealing: still held (Some, with a note), or let go because sealing hasn't moved it for
/// GIVE_UP_HOLD (None; said once). A hold that sealing works off stays.
fn hold_or_let_go(f: &mut Flow, events: &mut Vec<String>, earn_why: &str, k: (u16, u8), sealed: u64, name: &str, what: &str) -> Option<String> {
    if f.let_go.contains_key(&k) {
        return None;
    }
    let now = Instant::now();
    let e = f.holding.entry(k).or_insert((now, sealed));
    if sealed > e.1 {
        *e = (now, sealed);
    }
    if now.duration_since(e.0) < GIVE_UP_HOLD {
        return Some(String::new());
    }
    let why = format!(
        "sealing hasn't moved {name} {what} for {} minutes ({}): going on without the limit until it does",
        GIVE_UP_HOLD.as_secs() / 60,
        earn_why
    );
    eprintln!("seal flow: {why}");
    events.push(format!("seal flow: {why}"));
    f.let_go.insert(k, why);
    f.holding.remove(&k);
    None
}

/// What other arcades report a chain takes in full with these indexes (crate::sizes), less its database here now: the
/// install's size left to come (0 when unknown or reached). Fix F2.
fn install_left(node: &Node, key: &str, indexes: &[String], have: u64) -> u64 {
    let z = crate::sizes::for_chain(node, key);
    let Some(full) = z["modes"]["full"].as_u64() else { return 0 };
    let ix: u64 = indexes.iter().filter_map(|i| z["indexes"][i.as_str()]["bytes"].as_u64()).sum();
    (full + ix).saturating_sub(have)
}

/// The installs' size left on a drive, and whether it fits with room to spare (the limit and the floor).
fn left_on(f: &Flow, drive: &str, lim: u64, fl: u64) -> (u64, bool) {
    let left: u64 = f.chains.values().filter(|v| v.drive == drive).map(|v| v.left).sum();
    let free = f.drives.get(drive).map(|d| d.free).unwrap_or(0);
    (left, free > left + lim + fl)
}

/// The mount point holding `p` (the drive), from /proc/mounts; the path itself elsewhere.
fn mount_of(p: &std::path::Path) -> String {
    let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    mounts
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter(|m| p.starts_with(m))
        .max_by_key(|m| m.len())
        .map(|m| m.to_string())
        .unwrap_or_else(|| p.display().to_string())
}

/// Free space lost per hour on a drive over the samples kept, and the hours until it is full at that pace.
fn trend(d: &Drive) -> (Option<f64>, Option<f64>) {
    let (Some(a), Some(b)) = (d.samples.front(), d.samples.back()) else { return (None, None) };
    let secs = b.0.duration_since(a.0).as_secs_f64();
    if secs < 120.0 {
        return (None, None);
    }
    let per_hour = (a.1 as f64 - b.1 as f64) / secs * 3600.0;
    let full_in = (per_hour > 1e6).then(|| b.1 as f64 / per_hour);
    (Some(per_hour), full_in)
}

fn summary(node: &Node) {
    let (lim, fl) = (limit(node), floor(node));
    let mut f = FLOW.lock().unwrap();
    let now = Instant::now();
    let recent: Vec<&(Instant, String, u8, u64)> = f.closed.iter().filter(|c| now.duration_since(c.0) <= SUMMARY_EVERY).collect();
    let sealed: u64 = recent.iter().map(|c| c.3).sum();
    let mut parts = Vec::new();
    for (k, v) in &f.chains {
        let files: u64 = v.files.iter().map(|x| x.1).sum();
        let mut s = format!("{k}: blocks {:.2} GB, journals {:.2} GB waiting", gb(v.blocks), gb(files + v.rows));
        if v.hold_blocks.is_some() || !v.hold_index.is_empty() {
            s.push_str(" (held)");
        }
        parts.push(s);
    }
    let from_disk = if f.read_units > 0 { format!("{:.0}% of what it read came from the drive", f.read_disk as f64 * 100.0 / f.read_units as f64) } else { "nothing read".into() };
    let drives: Vec<String> = f
        .drives
        .iter()
        .map(|(id, d)| {
            let (left, fits) = left_on(&f, id, lim, fl);
            let installs = if left == 0 { String::new() } else if fits { format!(", installs need about {:.0} GB more: they fit", gb(left)) } else { format!(", installs need about {:.0} GB more: they won't fit", gb(left)) };
            match trend(d) {
                (Some(r), Some(h)) if !(left > 0 && fits) => format!("{id} {:.0} GB free, {:.1} GB/h used, full in about {:.0} h at this rate{installs}", gb(d.free), r / (1u64 << 30) as f64, h),
                (Some(r), _) => format!("{id} {:.0} GB free, {:.1} GB/h used{installs}", gb(d.free), r / (1u64 << 30) as f64),
                _ => format!("{id} {:.0} GB free{installs}", gb(d.free)),
            }
        })
        .collect();
    eprintln!(
        "seal flow: last 10 min {} segment{} sealed ({:.2} GB), {from_disk}; limit {:.1} GB; {}; {}",
        recent.len(),
        if recent.len() == 1 { "" } else { "s" },
        gb(sealed),
        gb(lim),
        if parts.is_empty() { "no coin kept in full".into() } else { parts.join("; ") },
        drives.join("; ")
    );
    f.read_units = 0;
    f.read_disk = 0;
}

/// Work waits and no segment has closed for STALL_AFTER: say why. Whether it said so.
fn stalled(node: &Node) -> bool {
    let f = FLOW.lock().unwrap();
    let waiting: u64 = f.chains.values().filter(|v| v.earn).map(|v| v.blocks + v.files.iter().map(|x| x.1).sum::<u64>()).sum();
    let since = f.last_close.or_else(|| STARTED.get().copied()).unwrap_or_else(Instant::now);
    if waiting < KICK_BYTES || since.elapsed() < STALL_AFTER || crate::arcseal::sealing().is_some() {
        return false;
    }
    let failures: Vec<String> = f.failures.iter().map(|((k, fam), e)| format!("{k} {}: {}", crate::arcseg::family_name(*fam), e.why)).collect();
    drop(f);
    let st = crate::arcseg::earn_state();
    let line = format!(
        "seal flow: {:.1} GB waits to be sealed and no segment has closed for 30 minutes or more: {}{}",
        gb(waiting),
        st["why"].as_str().unwrap_or("?"),
        if failures.is_empty() { String::new() } else { format!("; failed: {}", failures.join("; ")) }
    );
    eprintln!("{line}");
    let _ = node.app.event("chains", &line);
    true
}

// ---------------- what the Manage tab shows ----------------

/// seal.flow: the settings, each coin kept in full (database, waiting, sealed, holds), the drives, the sealer.
pub fn status(node: &Node) -> Result<Value, String> {
    let (lim, fl, auto) = (limit(node), floor(node), auto_compact(node));
    let f = FLOW.lock().unwrap();
    let chains: Vec<Value> = f
        .chains
        .iter()
        .map(|(k, v)| {
            let files: BTreeMap<String, u64> = v.files.iter().map(|(fam, b)| (crate::arcseg::family_name(*fam).to_string(), *b)).collect();
            let failed: Vec<Value> = f
                .failures
                .iter()
                .filter(|((key, _), _)| key == k)
                .map(|((_, fam), e)| json!({"family": crate::arcseg::family_name(*fam), "why": e.why, "tries": e.tries, "next_try_s": e.until.saturating_duration_since(Instant::now()).as_secs()}))
                .collect();
            json!({
                "key": k, "name": v.name,
                "db_file": v.db_file, "db_live": v.live,
                "waiting": {"blocks": v.blocks, "journal_rows": v.rows, "journal_files": files,
                            "total": v.blocks + v.rows + v.files.iter().map(|x| x.1).sum::<u64>()},
                "sealed": v.sealed, "install_left": v.left, "blocks_wait_for_install": v.blocks_wait,
                "tip": v.tip, "best": v.best, "drive": v.drive,
                "held": {"blocks": v.hold_blocks, "indexes": v.hold_index}, "compact": v.compact,
                "notes": v.notes, "failed": failed,
            })
        })
        .collect();
    let drives: Vec<Value> = f
        .drives
        .iter()
        .map(|(id, d)| {
            let (rate, full_in) = trend(d);
            let (left, fits) = left_on(&f, id, lim, fl);
            json!({"drive": id, "free": d.free, "total": d.total, "paused": d.paused, "used_per_hour": rate, "full_in_hours": full_in, "installs_left": left, "installs_fit": fits})
        })
        .collect();
    let now = Instant::now();
    let last_hour: Vec<Value> = f.closed.iter().map(|c| json!({"chain": c.1, "family": crate::arcseg::family_name(c.2), "bytes": c.3, "ago_s": now.duration_since(c.0).as_secs()})).collect();
    let mismatches = f.mismatches.len();
    let compactions: Vec<Value> = f
        .compactions
        .iter()
        .map(|(k, x)| json!({"chain": k, "running": x.running, "started_ago_s": x.started.elapsed().as_secs(), "last": x.last}))
        .collect();
    let mem = crate::initsync::mem_total();
    drop(f);
    Ok(json!({
        "limit": lim, "limit_default": default_limit(), "resume_at": resume_at(lim), "ram": mem,
        "floor": fl, "floor_default": DEFAULT_FLOOR, "floor_resume": fl + RESUME_MARGIN, "auto_compact": auto,
        "note": "Data waiting to be sealed is kept in your RAM's cache so sealing reads it from memory. A larger limit seals in bigger batches but takes memory from the rest of your system: don't set more than your machine can spare.",
        "chains": chains,
        "drives": drives,
        "sealer": crate::arcseg::earn_state(),
        "sealing": crate::arcseal::sealing().map(|s| json!({"what": s.0, "done": s.1, "of": s.2})),
        "sealed_last_hour": last_hour,
        "listed_segments_differing": mismatches,
        "compactions": compactions,
        "compact_rule": format!(
            "A chain's file is compacted on its own when more than {:.0} GB and {:.0}% of it is free pages, once nothing installs or builds on it, at most once every {} hours, and only with room on the drive for the copy. It pauses that chain while it runs (about 1 GB a minute).",
            gb(COMPACT_MIN_FREE),
            COMPACT_SHARE * 100.0,
            COMPACT_EVERY.as_secs() / 3600
        ),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_family_always_has_a_point_to_go_on_at() {
        // A low-RAM machine (7 GB: an eighth is under 1 GB): half the limit.
        let small = 7u64 * (1 << 30) / 8;
        assert_eq!(resume_at(small), small - small / 2);
        assert!(resume_at(small) > 0 && resume_at(small) < small);
        // 1 GB, the least the limit can be.
        assert_eq!(resume_at(1 << 30), 512 << 20);
        // A big machine (64 GB: 8 GB limit): 4 GB under it; a 16 GB limit: 5 GB under it.
        assert_eq!(resume_at(8 << 30), 4 << 30);
        assert_eq!(resume_at(16 << 30), 11 << 30);
    }

    /// An arcade updating with years of plain history isn't held at once: what waits the first time is backlog,
    /// worked down by sealing and never grown back; the limit holds only what comes past it.
    #[test]
    fn history_from_before_is_backlog_and_only_new_data_is_held() {
        let gb = 1u64 << 30;
        let lim = 8 * gb;
        // First seen with 400 GB waiting: all of it is backlog, nothing past it.
        let (b, save) = backlog_now(None, 400 * gb);
        assert!(save);
        assert_eq!(past_backlog(400 * gb, b), 0);
        // Sealing works it down to 300 GB: the backlog follows (saved).
        let (b, save) = backlog_now(Some(b), 300 * gb);
        assert_eq!((b, save), (300 * gb, true));
        // A small step isn't saved each time, and the backlog never grows back.
        assert_eq!(backlog_now(Some(b), 300 * gb - (1 << 20)), (300 * gb - (1 << 20), false));
        assert_eq!(backlog_now(Some(b), 305 * gb), (300 * gb, false));
        // New data past it: under the limit nothing holds, at it the producer waits.
        assert!(past_backlog(305 * gb, b) < lim);
        assert!(past_backlog(308 * gb, b) >= lim);
        // Worked off to nothing: saved as 0, and the limit counts everything again.
        assert_eq!(backlog_now(Some(b), 0), (0, true));
        assert_eq!(past_backlog(9 * gb, 0), 9 * gb);
        // Earn switched off by the operator: nothing of it counts, however much waits.
        assert_eq!(counted(false, 900 * gb, 0), 0);
        assert_eq!(counted(true, 9 * gb, 0), 9 * gb);
    }

    /// The 6-hour spacing of automatic compactions counts from the saved start, so a restart doesn't compact again.
    #[test]
    fn a_compaction_waits_its_hours_from_the_saved_start() {
        let every = COMPACT_EVERY.as_secs();
        assert_eq!(compact_wait(None, 1_000_000), None, "never compacted: due");
        assert_eq!(compact_wait(Some(1_000_000), 1_000_000 + 60), Some(Duration::from_secs(every - 60)));
        assert_eq!(compact_wait(Some(1_000_000), 1_000_000 + every), None);
        // A clock set back doesn't make it wait longer than the spacing.
        assert_eq!(compact_wait(Some(1_000_000), 999_000), Some(COMPACT_EVERY));
    }
}
