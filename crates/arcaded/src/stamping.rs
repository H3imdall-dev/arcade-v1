//! Work stamps from this arcade (docs/ARCADECHAIN.md §14.27, rules version 8): a CPU miner for any lane (RandomX is
//! the CPU's lane; Scrypt and SHA-256 on a CPU are for tests) and a stratum server (v1) so Scrypt and SHA-256 ASICs on
//! the network mine stamps with their stock firmware. Found stamps wait with the other storage items (crate::arcseg)
//! and travel the mesh with them; a writer puts up to 8 of each lane into its block.
//!
//! Nothing here is a rule: the chain checks every stamp (`Registry::stamp_item`). This is the operator's side: off
//! until switched on (`stamps.mine`, `stamps.stratum`), kept across restarts.

use crate::node::Node;
use arcade_arc::block::{Item, Payout};
use arcade_arc::merkle::Hash;
use arcade_arc::params::{self, Net};
use arcade_arc::stamps::{self, Lane, Stamp};
use arcade_chain::hash::sha256d;
use arcade_chain::Hash256;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const KEY: &[u8] = b"stamps.cfg";
/// A stratum miner is asked for about one share this often: its share difficulty rises past the lane's until then.
const SHARE_SECS: f64 = 10.0;
/// Most of this arcade's own stamps of one lane waiting at once: more than two blocks take is work for nothing.
const OWN_WAITING: usize = 2 * params::MAX_STAMPS_PER_LANE;
/// The stratum header version (BIP 9 top bits); miners may roll the bits in [`VERSION_MASK`].
const VERSION: u32 = 0x2000_0000;
const VERSION_MASK: u32 = 0x1fff_e000;

/// What the operator chose.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub mine: Option<Mine>,
    pub stratum: Option<Stratum>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mine {
    pub lane: Lane,
    pub threads: u64,
    /// The ARCADE address the stamps pay.
    pub address: String,
    /// RandomX with its 2 GB dataset (about eight times faster) instead of the 256 MB cache.
    pub full: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stratum {
    pub scrypt_port: u16,
    pub sha256d_port: u16,
}

impl Config {
    fn to_json(&self) -> Value {
        json!({
            "mine": self.mine.as_ref().map(|m| json!({"lane": m.lane.name(), "threads": m.threads, "address": m.address, "full": m.full})),
            "stratum": self.stratum.as_ref().map(|s| json!({"scrypt_port": s.scrypt_port, "sha256d_port": s.sha256d_port})),
        })
    }

    fn from_json(v: &Value) -> Config {
        let mine = v["mine"].as_object().and_then(|m| {
            Some(Mine {
                lane: Lane::by_name(m.get("lane")?.as_str()?)?,
                threads: m.get("threads")?.as_u64()?.max(1),
                address: m.get("address")?.as_str()?.to_string(),
                full: m.get("full").and_then(Value::as_bool).unwrap_or(false),
            })
        });
        let stratum = v["stratum"].as_object().and_then(|s| {
            Some(Stratum { scrypt_port: s.get("scrypt_port")?.as_u64()? as u16, sha256d_port: s.get("sha256d_port")?.as_u64()? as u16 })
        });
        Config { mine, stratum }
    }
}

fn load(node: &Node) -> Config {
    node.app.store.read(|r| r.get(arcade_app::META, KEY)).ok().flatten().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(|v| Config::from_json(&v)).unwrap_or_default()
}

fn save(node: &Node, c: &Config) {
    let _ = node.app.store.write(|w| w.put(arcade_app::META, KEY, c.to_json().to_string().as_bytes()));
}

// ---------------- the job ----------------

/// What a stamp is mined on now: the tip, the lanes' targets for the next block, its RandomX key.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub net: Net,
    pub prev: Hash256,
    /// The next block's height.
    pub height: u64,
    pub bits: [u32; stamps::LANES],
    pub rx_key: Hash,
    /// Whether the next block takes stamps (rules version 8).
    pub open: bool,
}

/// The job on this arcade's ARCADE copy, if it runs here.
pub fn job() -> Option<Job> {
    let s = crate::arcsvc::svc()?;
    let net = s.net();
    s.with_chain(|c| {
        let t = c.tip();
        let h = t.height + 1;
        let reg = c.storage();
        Some(Job { net, prev: t.id, height: h, bits: Lane::ALL.map(|l| reg.work().bits(&net, l)), rx_key: reg.rx_key(h), open: params::rules_v8(&net, h) })
    })
}

/// An ARCADE address as a stamp's payout (version byte and key hash), on `net`.
pub fn payout_of(net: &Net, address: &str) -> Result<Payout, String> {
    let (v, h) = arcade_ledger::address::decode_base58check(address.trim()).ok_or_else(|| format!("{address} isn't an address"))?;
    if h.len() != 20 || (v != net.p2pkh_version && v != net.p2sh_version) {
        return Err(format!("{address} isn't an ARCADE address of this network"));
    }
    let mut p = [0u8; 21];
    p[0] = v;
    p[1..].copy_from_slice(&h);
    Ok(p)
}

/// Whether a stamp could go into the next block on this arcade's copy: its form, mined on one of the last blocks,
/// not in the branch yet, and its lane's work. (Cheap enough for every stamp a peer sends; the chain checks again.)
pub fn usable(s: &Stamp) -> bool {
    let Some(svc) = crate::arcsvc::svc() else { return false };
    let net = svc.net();
    if s.form(&net).is_err() {
        return false;
    }
    let (on_branch, seen, bits, key) = svc.with_chain(|c| {
        let h = c.tip().height + 1;
        let reg = c.storage();
        let first = h.saturating_sub(params::STAMP_WINDOW).max(1);
        let prev = s.prev();
        (params::rules_v8(&net, h) && (first..h).any(|x| reg.block_at(x).is_some_and(|(id, _)| id == prev)), reg.work().seen(&s.id()), reg.work().bits(&net, s.lane), reg.rx_key(h))
    });
    on_branch && !seen && s.hash(&key).is_some_and(|h| stamps::meets(&h, bits))
}

/// Stamps waiting that no next block can take any more (their block fell out of the window, or a block holds them).
pub fn forget_stale() {
    let stale: Vec<Item> = crate::arcseg::waiting().into_iter().filter(|i| matches!(i, Item::Stamp(s) if !usable(s))).collect();
    if !stale.is_empty() {
        crate::arcseg::forget(&stale);
    }
}

/// Hand a stamp found here to the waiting items (and so to the mesh). Whether it was taken.
fn found(s: Stamp) -> bool {
    let lane = s.lane;
    // (This arcade's own: other arcades' stamps don't keep its finds out.)
    let waiting = crate::arcseg::own().iter().filter(|i| matches!(i, Item::Stamp(x) if x.lane == lane)).count();
    if waiting >= OWN_WAITING || !usable(&s) {
        return false;
    }
    let ok = crate::arcseg::add(Item::Stamp(s));
    if ok {
        STATS.found.fetch_add(1, Ordering::Relaxed);
    }
    ok
}

// ---------------- the CPU miner ----------------

struct Stats {
    hashes: AtomicU64,
    found: AtomicU64,
    shares: AtomicU64,
    stamps_in: AtomicU64,
}

static STATS: Stats = Stats { hashes: AtomicU64::new(0), found: AtomicU64::new(0), shares: AtomicU64::new(0), stamps_in: AtomicU64::new(0) };
/// The running miner: its settings and the switch its threads watch.
static MINER: Mutex<Option<(Mine, Arc<AtomicBool>, Instant)>> = Mutex::new(None);
/// Why the miner waits, when it does.
static WAITING: Mutex<Option<String>> = Mutex::new(None);
/// The RandomX miner for a key (one cache or dataset shared by the threads).
type RxShared = Option<(Hash, bool, Arc<stamps::rx::Miner>)>;
static RX: Mutex<RxShared> = Mutex::new(None);

fn rx_for(key: &Hash, full: bool) -> Option<Arc<stamps::rx::Miner>> {
    let mut g = RX.lock().unwrap();
    if let Some((k, f, m)) = g.as_ref() {
        if k == key && *f == full {
            return Some(m.clone());
        }
    }
    *g = None;
    let m = Arc::new(stamps::rx::Miner::new(key, full)?);
    *g = Some((*key, full, m.clone()));
    Some(m)
}

fn start_miner(m: Mine) {
    stop_miner();
    let stop = Arc::new(AtomicBool::new(false));
    *MINER.lock().unwrap() = Some((m.clone(), stop.clone(), Instant::now()));
    STATS.hashes.store(0, Ordering::Relaxed);
    for t in 0..m.threads {
        let (m, stop) = (m.clone(), stop.clone());
        let _ = std::thread::Builder::new().name(format!("stamp miner {t}")).spawn(move || mine_thread(m, t as u8, stop));
    }
}

fn stop_miner() {
    if let Some((_, stop, _)) = MINER.lock().unwrap().take() {
        stop.store(true, Ordering::Relaxed);
    }
}

fn wait(why: &str) {
    *WAITING.lock().unwrap() = Some(why.to_string());
    std::thread::sleep(Duration::from_secs(2));
}

fn mine_thread(m: Mine, thread: u8, stop: Arc<AtomicBool>) {
    let mut extra: u32 = 0;
    while !stop.load(Ordering::Relaxed) {
        let Some(cur) = job() else {
            wait("the ARCADE chain doesn't run here");
            continue;
        };
        if !cur.open {
            wait("the next ARCADE block doesn't take stamps yet (rules version 8)");
            continue;
        }
        let Ok(pay) = payout_of(&cur.net, &m.address) else {
            wait("the payout address isn't an ARCADE address of this network");
            continue;
        };
        let machine = match m.lane {
            Lane::RandomX => match rx_for(&cur.rx_key, m.full).and_then(|r| r.machine()) {
                Some(x) => Some(x),
                None => {
                    wait("RandomX couldn't start (not enough memory?)");
                    continue;
                }
            },
            _ => None,
        };
        *WAITING.lock().unwrap() = None;
        let mut body = stamps::body_head(&cur.net, m.lane, &pay);
        body.push(thread);
        body.extend_from_slice(&extra.to_le_bytes());
        extra = extra.wrapping_add(1);
        let root = sha256d(&body);
        let bits = cur.bits[m.lane as usize];
        let time = arcade_app::now() as u32;
        // How often a thread looks for a new tip: about every second or two of its hashing.
        let every: u32 = match m.lane {
            Lane::Sha256d => 1 << 20,
            Lane::Scrypt => 1 << 14,
            Lane::RandomX => 1 << 7,
        };
        let mut n: u32 = 0;
        loop {
            let header = stamps::header(VERSION, &cur.prev, &root, time, bits, n);
            let h = match (&machine, m.lane) {
                (Some(x), _) => x.hash(&header).map(Hash256),
                (None, lane) => stamps::work_hash(lane, &header, &cur.rx_key),
            };
            if h.is_some_and(|h| stamps::meets(&h, bits)) {
                found(Stamp { lane: m.lane, header, body: body.clone() });
                break;
            }
            n = n.wrapping_add(1);
            if n.is_multiple_of(every) {
                STATS.hashes.fetch_add(every as u64, Ordering::Relaxed);
                if stop.load(Ordering::Relaxed) || n == 0 || job().is_none_or(|j| j.prev != cur.prev) {
                    break;
                }
            }
        }
    }
}

// ---------------- the stratum server ----------------

static STRATUM: Mutex<Option<(Stratum, Arc<AtomicBool>)>> = Mutex::new(None);
static CONNS: AtomicU64 = AtomicU64::new(0);
static EXTRANONCE: AtomicU64 = AtomicU64::new(1);

/// Stratum's "difficulty 1" target for a lane, in hashes (2^256 ÷ the target): Bitcoin's 0xffff·2^208 for SHA-256;
/// for Scrypt the Litecoin pools' 0xffff·2^224, 65,536 times easier.
fn diff1_hashes(lane: Lane) -> f64 {
    let t = 65_535.0 * 2f64.powi(if lane == Lane::Scrypt { 224 } else { 208 });
    2f64.powi(256) / t
}

/// The share difficulty that means `hashes` a share, for `lane`.
fn difficulty(lane: Lane, hashes: f64) -> f64 {
    hashes / diff1_hashes(lane)
}

/// The 4-byte words of a hash, each reversed: how stratum sends a header's previous block.
fn swap32_hex(h: &Hash256) -> String {
    let mut b = h.0;
    for w in b.chunks_mut(4) {
        w.reverse();
    }
    hex::encode(b)
}

fn start_stratum(s: Stratum) -> Result<(), String> {
    stop_stratum();
    let stop = Arc::new(AtomicBool::new(false));
    for (lane, port) in [(Lane::Scrypt, s.scrypt_port), (Lane::Sha256d, s.sha256d_port)] {
        if port == 0 {
            continue;
        }
        let l = TcpListener::bind(("0.0.0.0", port)).map_err(|e| format!("stratum port {port}: {e}"))?;
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        let stop = stop.clone();
        std::thread::Builder::new()
            .name(format!("stratum {}", lane.name()))
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match l.accept() {
                        Ok((c, _)) => {
                            let stop = stop.clone();
                            let _ = std::thread::Builder::new().name("stratum miner".into()).spawn(move || {
                                CONNS.fetch_add(1, Ordering::Relaxed);
                                let _ = serve(c, lane, &stop);
                                CONNS.fetch_sub(1, Ordering::Relaxed);
                            });
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(200)),
                    }
                }
            })
            .map_err(|e| e.to_string())?;
    }
    *STRATUM.lock().unwrap() = Some((s, stop));
    Ok(())
}

fn stop_stratum() {
    if let Some((_, stop)) = STRATUM.lock().unwrap().take() {
        stop.store(true, Ordering::Relaxed);
    }
}

/// One stratum miner's connection.
struct Conn {
    lane: Lane,
    out: TcpStream,
    en1: [u8; 4],
    payout: Option<Payout>,
    /// Jobs sent, newest last: (id, job, coinbase 1).
    jobs: VecDeque<(String, Job, Vec<u8>)>,
    next_job: u64,
    /// The share difficulty sent, and the shares since it was.
    diff: f64,
    shares: VecDeque<Instant>,
    rolling: bool,
}

impl Conn {
    fn send(&mut self, v: Value) -> std::io::Result<()> {
        let mut line = v.to_string();
        line.push('\n');
        self.out.write_all(line.as_bytes())
    }

    /// Send the job on the tip (and the share difficulty, when it changes).
    fn notify(&mut self, job: Job, clean: bool) -> std::io::Result<()> {
        let Some(pay) = self.payout else { return Ok(()) };
        let lane_diff = difficulty(self.lane, stamps::hashes_for(job.bits[self.lane as usize]));
        let want = lane_diff.max(self.diff_floor());
        if (want - self.diff).abs() > f64::EPSILON * want {
            self.diff = want;
            // The rate is measured afresh at the new difficulty.
            self.shares.clear();
            self.send(json!({"id": null, "method": "mining.set_difficulty", "params": [want]}))?;
        }
        let coinb1 = stamps::body_head(&job.net, self.lane, &pay);
        self.next_job += 1;
        let id = format!("{:x}", self.next_job);
        let bits = job.bits[self.lane as usize];
        let params = json!([id, swap32_hex(&job.prev), hex::encode(&coinb1), "", [], format!("{VERSION:08x}"), format!("{bits:08x}"), format!("{:08x}", arcade_app::now() as u32), clean]);
        self.jobs.push_back((id, job, coinb1));
        if self.jobs.len() > 8 {
            self.jobs.pop_front();
        }
        self.send(json!({"id": null, "method": "mining.notify", "params": params}))
    }

    /// The share difficulty that keeps this miner near one share every [`SHARE_SECS`]: shares came faster lately, so
    /// raise it in proportion; otherwise the lane's.
    fn diff_floor(&self) -> f64 {
        let n = self.shares.len();
        match self.shares.front() {
            Some(first) if n >= 6 => {
                let secs = first.elapsed().as_secs_f64().max(1.0);
                let rate = secs / n as f64;
                if rate < SHARE_SECS / 2.0 {
                    self.diff * SHARE_SECS / rate
                } else {
                    0.0
                }
            }
            _ => 0.0,
        }
    }

    fn handle(&mut self, v: &Value) -> std::io::Result<()> {
        let id = v["id"].clone();
        let p = v["params"].as_array().cloned().unwrap_or_default();
        let s = |i: usize| p.get(i).and_then(Value::as_str).unwrap_or("").to_string();
        match v["method"].as_str().unwrap_or("") {
            "mining.subscribe" => self.send(json!({"id": id, "result": [[["mining.set_difficulty", "1"], ["mining.notify", "1"]], hex::encode(self.en1), 4], "error": null})),
            "mining.configure" => {
                self.rolling = p.first().and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| x == "version-rolling"));
                let r = if self.rolling { json!({"version-rolling": true, "version-rolling.mask": format!("{VERSION_MASK:08x}")}) } else { json!({}) };
                self.send(json!({"id": id, "result": r, "error": null}))
            }
            "mining.authorize" => {
                let user = s(0);
                let address = user.split('.').next().unwrap_or("");
                let net = job().map(|j| j.net);
                match net.map(|n| payout_of(&n, address)) {
                    Some(Ok(pay)) => {
                        self.payout = Some(pay);
                        self.send(json!({"id": id, "result": true, "error": null}))?;
                        if let Some(j) = job() {
                            self.notify(j, true)?;
                        }
                        Ok(())
                    }
                    Some(Err(e)) => self.send(json!({"id": id, "result": false, "error": [24, format!("the user name must be an ARCADE address (address.worker): {e}"), null]})),
                    None => self.send(json!({"id": id, "result": false, "error": [24, "the ARCADE chain doesn't run on this arcade", null]})),
                }
            }
            "mining.submit" => {
                let r = self.submit(&s(1), &s(2), &s(3), &s(4), p.get(5).and_then(Value::as_str));
                match r {
                    Ok(()) => self.send(json!({"id": id, "result": true, "error": null})),
                    Err((code, why)) => self.send(json!({"id": id, "result": false, "error": [code, why, null]})),
                }
            }
            "mining.extranonce.subscribe" | "mining.suggest_difficulty" | "mining.suggest_target" => self.send(json!({"id": id, "result": true, "error": null})),
            _ => self.send(json!({"id": id, "result": null, "error": [20, "not supported", null]})),
        }
    }

    fn submit(&mut self, job_id: &str, en2: &str, ntime: &str, nonce: &str, vbits: Option<&str>) -> Result<(), (u32, &'static str)> {
        let (_, job, coinb1) = self.jobs.iter().find(|(id, _, _)| id == job_id).cloned().ok_or((21, "job not found (stale)"))?;
        let en2 = hex::decode(en2).map_err(|_| (20, "bad extranonce2"))?;
        if en2.len() != 4 {
            return Err((20, "extranonce2 is 4 bytes"));
        }
        let num = |h: &str| u32::from_str_radix(h, 16).map_err(|_| (20, "bad number"));
        let (ntime, nonce) = (num(ntime)?, num(nonce)?);
        let version = match vbits {
            Some(v) if self.rolling => (VERSION & !VERSION_MASK) | (num(v)? & VERSION_MASK),
            _ => VERSION,
        };
        let mut body = coinb1;
        body.extend_from_slice(&self.en1);
        body.extend_from_slice(&en2);
        let bits = job.bits[self.lane as usize];
        let header = stamps::header(version, &job.prev, &sha256d(&body), ntime, bits, nonce);
        let h = stamps::work_hash(self.lane, &header, &job.rx_key).ok_or((20, "can't hash"))?;
        // A share at the difficulty sent; within the lane's target it is a stamp.
        let share_hashes = self.diff * diff1_hashes(self.lane);
        let target_ok = |hashes: f64| arcade_chain::pow::bits_from_target(arcade_chain::pow::U256::MAX.div_u64(hashes.max(1.0) as u64));
        if !stamps::meets(&h, target_ok(share_hashes * 0.999)) && !stamps::meets(&h, bits) {
            return Err((23, "low difficulty share"));
        }
        STATS.shares.fetch_add(1, Ordering::Relaxed);
        self.shares.push_back(Instant::now());
        if self.shares.len() > 12 {
            self.shares.pop_front();
        }
        if stamps::meets(&h, bits) && found(Stamp { lane: self.lane, header, body }) {
            STATS.stamps_in.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

fn serve(c: TcpStream, lane: Lane, stop: &AtomicBool) -> std::io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(1)))?;
    let en1 = (EXTRANONCE.fetch_add(1, Ordering::Relaxed) as u32).to_be_bytes();
    let mut conn = Conn { lane, out: c.try_clone()?, en1, payout: None, jobs: VecDeque::new(), next_job: 0, diff: 0.0, shares: VecDeque::new(), rolling: false };
    let mut reader = BufReader::new(c);
    let mut line = String::new();
    let mut last = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return Ok(()),
            Ok(_) => {
                last = Instant::now();
                if line.len() > 16 * 1024 {
                    return Ok(());
                }
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                    conn.handle(&v)?;
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                if last.elapsed() > Duration::from_secs(600) {
                    return Ok(());
                }
            }
            Err(e) => return Err(e),
        }
        // A new tip (or a new share difficulty): a new job.
        if conn.payout.is_some() {
            if let Some(j) = job() {
                let tip_changed = conn.jobs.back().is_none_or(|(_, last, _)| last.prev != j.prev || last.bits != j.bits);
                let floor = conn.diff_floor();
                if tip_changed || floor > conn.diff * 1.5 {
                    conn.notify(j, tip_changed)?;
                }
            }
        }
    }
}

// ---------------- commands ----------------

/// At start: what the operator switched on before.
pub fn start(node: &Node) {
    let c = load(node);
    if let Some(m) = c.mine {
        start_miner(m);
    }
    if let Some(s) = c.stratum {
        if let Err(e) = start_stratum(s) {
            eprintln!("stamps: {e}");
        }
    }
}

/// What an address's stamps earned and wait to be paid, and the block that pays it next.
fn earned(address: &str) -> Option<Value> {
    let s = crate::arcsvc::svc()?;
    let net = s.net();
    let pay = payout_of(&net, address).ok()?;
    let e = arcade_arc::registry::Earner::Work(pay);
    s.with_chain(|c| {
        let h = c.tip().height;
        Some(json!({"address": address, "accrued": c.storage().accrued_of(&e), "next_turn": arcade_arc::registry::next_turn(&net, &e, h)}))
    })
}

/// stamps.info {address?}
pub fn info(node: &Node, address: Option<&str>) -> Value {
    let c = load(node);
    let job = job();
    let waiting = crate::arcseg::waiting();
    let lanes: Vec<Value> = Lane::ALL
        .iter()
        .map(|&l| {
            let (pot, counted) = crate::arcsvc::svc().map(|s| s.with_chain(|ch| (ch.storage().work().lanes[l as usize].pot, ch.storage().work().counted(l)))).unwrap_or((0, 0));
            let bits = job.as_ref().map(|j| j.bits[l as usize]).unwrap_or(0);
            json!({
                "lane": l.name(),
                "bits": format!("{bits:08x}"),
                "hashes_per_stamp": stamps::hashes_for(bits),
                "stratum_difficulty": (l != Lane::RandomX).then(|| difficulty(l, stamps::hashes_for(bits))),
                "pot": pot,
                "stamps_this_epoch": counted,
                "waiting": waiting.iter().filter(|i| matches!(i, Item::Stamp(s) if s.lane == l)).count(),
            })
        })
        .collect();
    let miner = MINER.lock().unwrap().as_ref().map(|(m, _, at)| {
        let secs = at.elapsed().as_secs_f64().max(1.0);
        json!({"lane": m.lane.name(), "threads": m.threads, "address": m.address, "full": m.full, "hashes_per_second": STATS.hashes.load(Ordering::Relaxed) as f64 / secs, "waiting": WAITING.lock().unwrap().clone()})
    });
    let stratum = STRATUM.lock().unwrap().as_ref().map(|(s, _)| json!({"scrypt_port": s.scrypt_port, "sha256d_port": s.sha256d_port, "connections": CONNS.load(Ordering::Relaxed), "shares": STATS.shares.load(Ordering::Relaxed), "stamps": STATS.stamps_in.load(Ordering::Relaxed)}));
    json!({
        "open": job.as_ref().is_some_and(|j| j.open),
        "from": job.as_ref().and_then(|j| j.net.rules.iter().find(|(v, _)| *v == 8).map(|(_, h)| *h)),
        "height": job.as_ref().map(|j| j.height),
        "randomx_key_block": job.as_ref().map(|j| stamps::rx_key_height(j.height)),
        "reward_per_lane_per_block": params::STAMP_LANE_REWARD,
        "lanes": lanes,
        "miner": miner,
        "stratum": stratum,
        "found_here": STATS.found.load(Ordering::Relaxed),
        "earned": address.and_then(earned),
        "saved": c.to_json(),
    })
}

/// stamps.mine {on, lane?, threads?, address?, full?}
pub fn mine(node: &Node, req: &Value) -> Result<Value, String> {
    let mut c = load(node);
    if req["on"] == false {
        c.mine = None;
        stop_miner();
        save(node, &c);
        return Ok(info(node, None));
    }
    let lane = match req["lane"].as_str() {
        Some(l) => Lane::by_name(l).ok_or("lane: scrypt, sha256d or randomx")?,
        None => Lane::RandomX,
    };
    let threads = req["threads"].as_u64().unwrap_or(crate::cpu::cores() as u64).clamp(1, 256);
    let address = match req["address"].as_str() {
        Some(a) => a.to_string(),
        None => crate::arcledger::own_address(node)?,
    };
    let net = crate::arcsvc::svc().map(|s| s.net()).ok_or("the ARCADE chain doesn't run on this arcade: install it first")?;
    payout_of(&net, &address)?;
    let m = Mine { lane, threads, address, full: req["full"] == true };
    c.mine = Some(m.clone());
    save(node, &c);
    start_miner(m);
    Ok(info(node, None))
}

/// stamps.stratum {on, scrypt_port?, sha256d_port?}
pub fn stratum(node: &Node, req: &Value) -> Result<Value, String> {
    let mut c = load(node);
    if req["on"] == false {
        c.stratum = None;
        stop_stratum();
        save(node, &c);
        return Ok(info(node, None));
    }
    let port = |k: &str, d: u16| -> Result<u16, String> {
        match &req[k] {
            Value::Null => Ok(d),
            v => v.as_u64().filter(|p| *p == 0 || (1024..=65_535).contains(p)).map(|p| p as u16).ok_or(format!("{k}: 0 (off) or 1024 to 65535")),
        }
    };
    let s = Stratum { scrypt_port: port("scrypt_port", 3_333)?, sha256d_port: port("sha256d_port", 3_334)? };
    if s.scrypt_port != 0 && s.scrypt_port == s.sha256d_port {
        return Err("the two lanes need two ports".into());
    }
    start_stratum(s.clone())?;
    c.stratum = Some(s);
    save(node, &c);
    Ok(info(node, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_arc::params::TESTNET;

    #[test]
    fn stratum_numbers_are_the_pools() {
        // Bitcoin's difficulty 1 is about 2^32 hashes; Litecoin pools' Scrypt difficulty 1 about 2^16.
        assert!((diff1_hashes(Lane::Sha256d) / 2f64.powi(32) - 1.0).abs() < 1e-4);
        assert!((diff1_hashes(Lane::Scrypt) / 2f64.powi(16) - 1.0).abs() < 1e-4);
        assert!((difficulty(Lane::Sha256d, 2f64.powi(40)) - 256.0).abs() < 0.1);
        // The previous block goes out word-swapped.
        let mut h = [0u8; 32];
        h[..4].copy_from_slice(&[1, 2, 3, 4]);
        assert!(swap32_hex(&Hash256(h)).starts_with("04030201"));
    }

    #[test]
    fn payouts_are_this_networks_addresses() {
        let p = payout_of(&TESTNET, &arcade_ledger::address::base58check(TESTNET.p2pkh_version, &[9; 20])).unwrap();
        assert_eq!((p[0], &p[1..]), (TESTNET.p2pkh_version, &[9u8; 20][..]));
        assert!(payout_of(&TESTNET, &arcade_ledger::address::base58check(params::MAINNET.p2pkh_version, &[9; 20])).is_err());
        assert!(payout_of(&TESTNET, "nonsense").is_err());
    }

    #[test]
    fn the_config_reads_back() {
        let c = Config { mine: Some(Mine { lane: Lane::RandomX, threads: 3, address: "a".into(), full: true }), stratum: Some(Stratum { scrypt_port: 3333, sha256d_port: 0 }) };
        assert_eq!(Config::from_json(&c.to_json()), c);
        assert_eq!(Config::from_json(&json!({})), Config::default());
    }
}
