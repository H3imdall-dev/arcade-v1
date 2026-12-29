//! The arcade's own code, kept by every arcade (Martin 2026-11-14: "make arcade v1 the code into the genesis block and
//! make everyone keep it": the source with its whole git history, the vendored dependencies so it rebuilds offline,
//! and the prebuilt programs).
//!
//! - **A release** is a signed record: its name (`@arcade/arcade-v1`), version, the git commit it is, the release before
//!   it, and its files by SHA-256: a git bundle of the repo (every commit up to this one: `git clone` reads it), the
//!   vendored dependencies (a reproducible tar, zstd), and a program archive per platform. The record's id is the
//!   SHA-256 of its bytes; the signature is by a release key this arcade trusts ([`RELEASE_KEYS`], or `--code-key` on
//!   closed test networks). On mainnet, block 0 names the first release's id, so the code the network started from is
//!   fixed by the chain itself.
//! - **Every arcade keeps** every release's bundle and vendored dependencies, and the programs of the newest
//!   [`KEEP_PROGRAMS`] releases, in `<home>/code/` (files by SHA-256, each checked before it is kept).
//! - **Over the mesh** ("co" frames): `r` a release record (passed on once per link); `h` the files an arcade holds;
//!   `g {id, f, at}` asks a holder for 48 kB of a file over the link it already has (so it reaches arcades behind a
//!   NAT, as borrowing does: crvia), answered `a {id, ...}`.
//! - `code.status`, `code.add` (a release made by scripts/code-publish.py, with its files), `code.export` (a release's
//!   files written out, ready for `git clone` and `cargo build --offline`).

use crate::node::Node;
use arcade_mesh::link::{Frame, Link, LinkError};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Keys whose releases every arcade takes (hex ed25519). Martin 2026-11-14: "strawberry should hold the release key":
/// Strawberry's release signing key, the one the original arcade's releases were already signed with (its public half
/// is pinned in the original arcade's release.py). It signs code releases and nothing else. Closed test networks add
/// one with `--code-key`.
pub const RELEASE_KEYS: &[&str] = &["9c955cd5c945d72775f2fa8592b13f5098285d1205edd0be2cca11591b2a008a"];
/// Post-quantum release keys (docs/PQHARDEN.md 1): ML-DSA-65 (FIPS 204) public keys, hex. Strawberry's, made
/// 2026-12-03 (`scripts/code-publish.py --new-pq-key`). A release signed with it carries `pq_sig` beside `sig`.
pub const RELEASE_PQ_KEYS: &[&str] = &[include_str!("release_pq_key.hex")];
/// The ML-DSA context string of a release's post-quantum signature (scripts/code-publish.py PQ_CONTEXT).
pub const PQ_CONTEXT: &[u8] = b"ARCADE code release ML-DSA-65";
/// Whether a release must carry a post-quantum signature. Stage 1 (now): no, but one it carries must check, against a
/// key pinned here. Stage 2, once every arcade has a build that checks them and releases have been signed so for a
/// while: yes, so an ed25519 signature alone (forgeable by a quantum computer) installs nothing.
pub const REQUIRE_PQ: bool = false;
/// Releases whose programs are kept (the bundles and dependencies of every release are).
pub const KEEP_PROGRAMS: usize = 5;
/// Bytes of a file per answer (a mesh frame is 64 KiB at most, head and blob).
const CHUNK: u64 = 48_000;
/// Pieces of a file asked for at once.
const WINDOW: usize = 16;
/// Most bytes of one file (a release's dependencies are ~62 MB; room to grow).
const MAX_FILE: u64 = 1 << 30;

static KEYS: OnceLock<Vec<VerifyingKey>> = OnceLock::new();
static PQ_KEYS: OnceLock<Vec<PqKey>> = OnceLock::new();

/// A post-quantum release key: ML-DSA-65.
pub type PqKey = ml_dsa::VerifyingKey<ml_dsa::MlDsa65>;
static HOME: OnceLock<PathBuf> = OnceLock::new();

fn sha_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// The bytes a release key signs: the tag, then the record's id (SHA-256 of the record's own bytes).
pub(crate) fn release_message(id: &str) -> Vec<u8> {
    [&b"ARCADE code release\0"[..], id.as_bytes()].concat()
}

/// A release, as its record says.
#[derive(Clone, Debug)]
pub struct Release {
    pub id: String,
    /// The record's bytes, as signed (canonical JSON from the publisher).
    pub record: String,
    pub sig: String,
    /// The post-quantum signature (ML-DSA-65, hex), or empty when the release has none.
    pub pq_sig: String,
    pub name: String,
    pub version: String,
    pub commit: String,
    pub time: u64,
    /// file name -> (sha256, bytes)
    pub files: BTreeMap<String, (String, u64)>,
}

/// Why a release signature was not accepted. A record is never taken on a failure.
#[derive(Debug, PartialEq, Eq)]
pub enum VerifyFail {
    /// No signature, or not 64 bytes of hex. There is no path that skips this.
    Unsigned,
    /// A 64-byte signature that none of the given keys accepts, including when no key is trusted.
    WrongKey,
    /// The signature checks, and the record's fields do not.
    Record(String),
    /// A post-quantum signature that no trusted post-quantum key accepts (or that isn't one).
    PqWrongKey,
    /// No post-quantum signature, where one is required ([`REQUIRE_PQ`]).
    PqMissing,
}

fn decode_release_key(hex_key: &str) -> Option<VerifyingKey> {
    let b: [u8; 32] = hex::decode(hex_key.trim()).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&b).ok()
}

fn decode_pq_key(hex_key: &str) -> Option<PqKey> {
    let b = hex::decode(hex_key.trim()).ok()?;
    let enc = ml_dsa::EncodedVerifyingKey::<ml_dsa::MlDsa65>::try_from(&b[..]).ok()?;
    Some(PqKey::decode(&enc))
}

/// The post-quantum release keys a check uses: the ones [`start`] pinned ([`RELEASE_PQ_KEYS`], plus `--code-pq-key` on
/// a closed test network), or just the built-in ones before start.
pub fn trusted_pq_keys() -> Vec<PqKey> {
    if let Some(k) = PQ_KEYS.get() {
        return k.clone();
    }
    RELEASE_PQ_KEYS.iter().filter_map(|k| decode_pq_key(k)).collect()
}

/// Whether `pq_sig` (hex) is an ML-DSA-65 signature of release `id` by one of `keys`.
fn pq_signed(id: &str, pq_sig: &str, keys: &[PqKey]) -> bool {
    let Ok(raw) = hex::decode(pq_sig) else { return false };
    let Ok(enc) = ml_dsa::EncodedSignature::<ml_dsa::MlDsa65>::try_from(&raw[..]) else { return false };
    let Some(s) = ml_dsa::Signature::<ml_dsa::MlDsa65>::decode(&enc) else { return false };
    let msg = release_message(id);
    keys.iter().any(|k| k.verify_with_context(&msg, PQ_CONTEXT, &s))
}

/// The release keys a check uses: the ones [`start`] pinned (the built-in keys, plus `--code-key` on a closed
/// test network), or just the built-in keys before start. Never a set that skips the signature.
pub fn trusted_keys() -> Vec<VerifyingKey> {
    if let Some(k) = KEYS.get() {
        return k.clone();
    }
    RELEASE_KEYS.iter().filter_map(|k| decode_release_key(k)).collect()
}

impl Release {
    /// A record and its signatures, checked against `keys` and the trusted post-quantum keys: the ed25519 signature
    /// first, then the post-quantum one, then the fields. An empty `keys` refuses every record. Nothing here turns the
    /// signature check off.
    pub fn verify(record: &str, sig: &str, pq_sig: &str, keys: &[VerifyingKey]) -> Result<Release, VerifyFail> {
        Self::verify_with(record, sig, pq_sig, keys, &trusted_pq_keys(), REQUIRE_PQ)
    }

    /// [`Release::verify`] with the post-quantum keys and rule given. `pq_sig` empty: none. One given must check,
    /// whether or not one is required.
    pub fn verify_with(record: &str, sig: &str, pq_sig: &str, keys: &[VerifyingKey], pq_keys: &[PqKey], require_pq: bool) -> Result<Release, VerifyFail> {
        let sig = sig.trim().to_lowercase();
        let Ok(raw) = hex::decode(&sig) else { return Err(VerifyFail::Unsigned) };
        let Ok(s) = <[u8; 64]>::try_from(raw) else { return Err(VerifyFail::Unsigned) };
        let id = sha_hex(record.as_bytes());
        if !keys.iter().any(|k| k.verify(release_message(&id).as_slice(), &Signature::from_bytes(&s)).is_ok()) {
            return Err(VerifyFail::WrongKey);
        }
        let pq_sig = pq_sig.trim().to_lowercase();
        if pq_sig.is_empty() {
            if require_pq {
                return Err(VerifyFail::PqMissing);
            }
        } else if !pq_signed(&id, &pq_sig, pq_keys) {
            return Err(VerifyFail::PqWrongKey);
        }
        let v: Value = serde_json::from_str(record).map_err(|_| VerifyFail::Record("a release record must be JSON".into()))?;
        let txt = |k: &str| v[k].as_str().map(String::from).ok_or_else(|| VerifyFail::Record(format!("a release record needs {k}")));
        let mut files = BTreeMap::new();
        for (name, f) in v["files"].as_object().ok_or_else(|| VerifyFail::Record("a release record needs files".into()))? {
            let sha = f["sha256"].as_str().filter(|s| s.len() == 64 && hex::decode(s).is_ok()).ok_or_else(|| VerifyFail::Record("a file needs its sha256".into()))?;
            let bytes = f["bytes"].as_u64().filter(|b| *b <= MAX_FILE).ok_or_else(|| VerifyFail::Record("a file needs its size (at most 1 GiB)".into()))?;
            if name.contains('/') || name.contains("..") || name.is_empty() {
                return Err(VerifyFail::Record("a file name is a plain name".into()));
            }
            files.insert(name.clone(), (sha.to_lowercase(), bytes));
        }
        let commit = txt("commit")?;
        if commit.len() != 40 || hex::decode(&commit).is_err() {
            return Err(VerifyFail::Record("commit is a git commit id".into()));
        }
        Ok(Release { id, record: record.to_string(), sig, pq_sig, name: txt("name")?, version: txt("version")?, commit, time: v["time"].as_u64().unwrap_or(0), files })
    }

    /// A record and its signatures, checked against the keys this arcade trusts.
    pub fn check(record: &str, sig: &str, pq_sig: &str) -> Result<Release, String> {
        match Self::verify(record, sig, pq_sig, KEYS.get().map(Vec::as_slice).unwrap_or(&[])) {
            Ok(r) => Ok(r),
            Err(VerifyFail::Unsigned) => Err("a release signature is 64 bytes".into()),
            Err(VerifyFail::WrongKey) => Err("not signed by a release key this arcade trusts".into()),
            Err(VerifyFail::Record(e)) => Err(e),
            Err(VerifyFail::PqWrongKey) => Err("its post-quantum signature isn't by a post-quantum release key this arcade trusts".into()),
            Err(VerifyFail::PqMissing) => Err("a release needs a post-quantum signature (pq_sig)".into()),
        }
    }

    pub fn is_program(name: &str) -> bool {
        name.starts_with("program-")
    }

    pub fn is_bundle(name: &str) -> bool {
        name.ends_with(".bundle")
    }
}

#[derive(Default)]
struct State {
    releases: BTreeMap<String, Release>,
    /// Files this arcade holds (sha256).
    have: HashSet<String>,
    /// Counts up each time a file is added to `have`, so links are told the new list (2026-11-21: was the list's
    /// length, which can stay the same while the list changes).
    have_gen: u64,
    /// Per peer: release ids told, and the files it said it holds.
    told: HashMap<String, HashSet<String>>,
    peer_has: HashMap<String, HashSet<String>>,
    /// Per peer: the `have_gen` it was last told.
    have_told: HashMap<String, u64>,
    /// Files being fetched now, and the holder each comes from.
    fetching: HashMap<String, String>,
    /// The last failed fetch of a file not held yet: (when, why), shown in code.status.
    fetch_err: HashMap<String, (u64, String)>,
    /// Per (file, holder): when its last try failed and how many tries in a row failed (2026-11-21: one overloaded
    /// holder was asked again every 3 s while other holders of the file sat unused).
    fails: HashMap<(String, String), (Instant, u32)>,
    /// Per file: the holder tried last, so a switch to another one is logged.
    last_holder: HashMap<String, String>,
    /// Files logged as having no holder left (logged once, until one is found again).
    no_holder_logged: HashSet<String>,
    /// Who sent the pieces in a file's `.part` ("" for a part from before this start).
    wrote: HashMap<String, BTreeSet<String>>,
    /// Files whose pieces from several holders made another file: from then on taken from one holder at a time, since
    /// nothing says which of them sent the wrong piece.
    alone: HashSet<String>,
    /// How often a holder by itself sent another file than the one asked for: (file, peer).
    wrong: HashMap<(String, String), u32>,
    /// The holders that sent a whole right file: asked first. Kept across restarts ([`save_served`]), since every update
    /// ends in one.
    served: HashSet<String>,
}

/// Files fetched at once, each from a different holder.
const PARALLEL: usize = 2;

/// How long a holder is left alone for a file after `n` failed tries in a row: 30 s, 2 min, 8 min, then 10 min.
fn backoff(n: u32) -> Duration {
    let secs = 30u64.saturating_mul(4u64.saturating_pow(n.saturating_sub(1).min(8)));
    Duration::from_secs(secs.min(600))
}

/// How often a holder may send, by itself, another file than the one asked for before it is left out for that file (until
/// a restart). Twice, so one fault of this computer's own disk doesn't rule out the only holder there is.
const WRONG_MOST: u32 = 2;

/// Starts the error of a file that arrived whole and isn't the one asked for.
const WRONG_FILE: &str = "not the file asked for";

/// A try that gets less than this from its holder (bytes a second, once SLOW_AFTER has gone by) ends, so a holder that
/// sends a piece now and then can't keep the others from being asked.
const SLOW_RATE: u64 = 8 * 1024;
const SLOW_AFTER: Duration = Duration::from_secs(120);

/// While another holder of the file could go on with it, one gives way below this rate (bytes a second) on its first try,
/// below half of it on its next, and so on down to SLOW_RATE: a file every holder is slow with still arrives.
const FAIR_RATE: u64 = 256 * 1024;
/// The same for one that sent a whole right file before, while none of the others did: most home lines send faster.
const PROVEN_RATE: u64 = 32 * 1024;
/// How many failed tries of a file such a holder has free before it ranks behind the others.
const PROVEN_TRIES: u32 = 3;
/// How an error starts that says a holder was too slow.
const TOO_SLOW: &str = "too slow";

fn too_slow(got: u64, took: Duration, least: u64) -> bool {
    took > SLOW_AFTER && got / took.as_secs().max(1) < least
}

/// The rate `job`'s holder is held to now: whether another linked holder of the file is free, and how often this one
/// failed it before.
fn least_rate(s: &State, job: &Job, now: Instant, link: &dyn Fn(&str) -> Option<bool>) -> u64 {
    let others = s.peer_has.iter().filter(|(p, has)| {
        **p != job.peer
            && has.contains(&job.sha)
            && s.wrong.get(&(job.sha.clone(), p.to_string())).is_none_or(|n| *n < WRONG_MOST)
            && !resting(&s.fails, &job.sha, p, now)
            && !s.fetching.values().any(|b| b == *p)
            && link(p).is_some()
    });
    let (mut other, mut proven) = (false, false);
    for (p, _) in others {
        (other, proven) = (true, proven || s.served.contains(p));
    }
    let fair = if s.served.contains(&job.peer) && !proven { PROVEN_RATE } else { FAIR_RATE };
    let tries = s.fails.get(&(job.sha.clone(), job.peer.clone())).map_or(0, |x| x.1);
    if other { (fair >> tries.min(16)).max(SLOW_RATE) } else { SLOW_RATE }
}

/// Holders remembered across restarts, at most.
const SERVED_MOST: usize = 64;

fn served_path() -> PathBuf {
    dir().join("holders.json")
}

fn save_served(served: &HashSet<String>) {
    let _ = std::fs::create_dir_all(dir());
    let to = served_path();
    if std::fs::write(to.with_extension("in"), json!(served).to_string()).is_ok() {
        let _ = std::fs::rename(to.with_extension("in"), to);
    }
}

fn load_served() -> HashSet<String> {
    let v: Vec<String> = std::fs::read_to_string(served_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    v.into_iter().filter(|p| p.len() == 64).take(SERVED_MOST).collect()
}

/// Whether a holder is still in its backoff for a file.
fn resting(fails: &HashMap<(String, String), (Instant, u32)>, sha: &str, peer: &str, now: Instant) -> bool {
    fails.get(&(sha.to_string(), peer.to_string())).is_some_and(|(at, n)| now < *at + backoff(*n))
}

/// The holder to fetch a file from, of `holders` (each linked holder of the file and whether its link is direct):
/// none busy with another file here, none still in its backoff for this file; of those, the fewest failed tries (so an
/// overloaded holder is passed over while others have not failed), the first PROVEN_TRIES of one that sent a whole right
/// file before (`served`) not counted, then such a one, then a direct link, then the one that failed longest ago (so failures rotate through the holders), then by id. That a
/// peer holds a file is only its word: a new one never comes before one that has shown it.
fn pick_holder(sha: &str, holders: &[(String, bool)], fails: &HashMap<(String, String), (Instant, u32)>, busy: &HashSet<String>, served: &HashSet<String>, now: Instant) -> Option<String> {
    let mut ok: Vec<(&String, bool, u32, Option<Instant>)> = holders
        .iter()
        .filter(|(p, _)| !busy.contains(p) && !resting(fails, sha, p, now))
        .map(|(p, direct)| {
            let f = fails.get(&(sha.to_string(), p.clone()));
            (p, *direct, f.map_or(0, |x| x.1), f.map(|x| x.0))
        })
        .collect();
    let rank = |x: &(&String, bool, u32, Option<Instant>)| {
        let known = served.contains(x.0);
        (if known { x.2.saturating_sub(PROVEN_TRIES) } else { x.2 }, !known)
    };
    ok.sort_by(|a, b| rank(a).cmp(&rank(b)).then(b.1.cmp(&a.1)).then(a.3.cmp(&b.3)).then(a.0.cmp(b.0)));
    ok.first().map(|x| x.0.clone())
}

/// A fetch to start: the file, its size, and the holder.
#[derive(Clone, Debug, PartialEq)]
struct Job {
    sha: String,
    bytes: u64,
    peer: String,
}

/// The fetches to start now (up to PARALLEL running, each from a different holder), marked as fetching; with the
/// lines to log (a file switching holder, a file with no holder left). `link` says whether a peer is linked now
/// (None if not), and whether directly.
fn plan(s: &mut State, now: Instant, link: &dyn Fn(&str) -> Option<bool>) -> (Vec<Job>, Vec<String>) {
    let (mut jobs, mut logs) = (Vec::new(), Vec::new());
    let mut busy: HashSet<String> = s.fetching.values().cloned().collect();
    for (sha, bytes) in wanted(s) {
        if s.fetching.len() >= PARALLEL {
            break;
        }
        if s.have.contains(&sha) || s.fetching.contains_key(&sha) {
            continue;
        }
        let mut holders: Vec<(String, bool)> = s
            .peer_has
            .iter()
            .filter(|(p, has)| has.contains(&sha) && s.wrong.get(&(sha.clone(), p.to_string())).is_none_or(|n| *n < WRONG_MOST))
            .filter_map(|(p, _)| Some((p.clone(), link(p)?)))
            .collect();
        holders.sort();
        let Some(peer) = pick_holder(&sha, &holders, &s.fails, &busy, &s.served, now) else {
            // Every free holder of it busy with another file here is only a wait; no holder at all, or every one
            // in its backoff, is logged once.
            let all_resting = holders.iter().all(|(p, _)| resting(&s.fails, &sha, p, now));
            if all_resting && s.no_holder_logged.insert(sha.clone()) {
                logs.push(if holders.is_empty() {
                    format!("arc code: {} has no linked holder", short(&sha))
                } else {
                    format!("arc code: {} has no holder left: all {} failed lately; trying again after their backoff", short(&sha), holders.len())
                });
            }
            continue;
        };
        s.no_holder_logged.remove(&sha);
        if let Some(last) = s.last_holder.get(&sha).filter(|l| **l != peer) {
            logs.push(format!("arc code: {} switching holder from {} to {}", short(&sha), short(last), short(&peer)));
        }
        s.last_holder.insert(sha.clone(), peer.clone());
        s.fetching.insert(sha.clone(), peer.clone());
        busy.insert(peer.clone());
        jobs.push(Job { sha, bytes, peer });
    }
    (jobs, logs)
}

/// Before a try: whether to start the file over instead of going on from the `part` bytes already here, which is when they
/// came from another holder and the file is taken from one at a time. Whose pieces the part holds is noted.
fn begin(s: &mut State, job: &Job, part: u64) -> bool {
    let me: BTreeSet<String> = [job.peer.clone()].into();
    if part < CHUNK {
        s.wrote.insert(job.sha.clone(), me);
        return false;
    }
    let by = s.wrote.entry(job.sha.clone()).or_insert_with(|| [String::new()].into());
    if s.alone.contains(&job.sha) && *by != me {
        *by = me;
        return true;
    }
    by.insert(job.peer.clone());
    false
}

/// A fetch ended: the file is no longer fetching; a failure starts (or lengthens) that holder's backoff for the file,
/// a success forgets the file's failures. A holder that says it doesn't hold the file is taken off its holders. A whole
/// file that isn't the one asked for is laid to every holder that sent pieces of it, not to the last one: one holder by
/// itself is counted (`wrong`); of several, each is tried by itself next.
fn finish(s: &mut State, job: &Job, r: &Result<(), String>, now: Instant) {
    s.fetching.remove(&job.sha);
    match r {
        Ok(()) => {
            s.fetch_err.remove(&job.sha);
            s.fails.retain(|(f, _), _| *f != job.sha);
            s.last_holder.remove(&job.sha);
            s.no_holder_logged.remove(&job.sha);
            if s.wrote.remove(&job.sha).is_some_and(|by| by.len() == 1 && by.contains(&job.peer)) {
                if s.served.len() >= SERVED_MOST && !s.served.contains(&job.peer) {
                    if let Some(old) = s.served.iter().next().cloned() {
                        s.served.remove(&old);
                    }
                }
                s.served.insert(job.peer.clone());
            }
            s.alone.remove(&job.sha);
            s.wrong.retain(|(f, _), _| *f != job.sha);
        }
        Err(e) => {
            let mut blamed: BTreeSet<String> = [job.peer.clone()].into();
            if e.starts_with(WRONG_FILE) {
                let by = s.wrote.remove(&job.sha).unwrap_or_default();
                if by.len() == 1 && by.contains(&job.peer) {
                    *s.wrong.entry((job.sha.clone(), job.peer.clone())).or_default() += 1;
                    s.served.remove(&job.peer);
                } else {
                    s.alone.insert(job.sha.clone());
                }
                blamed.extend(by.into_iter().filter(|p| !p.is_empty()));
            }
            // One too slow has to show itself again.
            if e.starts_with(TOO_SLOW) {
                s.served.remove(&job.peer);
            }
            for p in blamed {
                let n = s.fails.get(&(job.sha.clone(), p.clone())).map_or(0, |x| x.1);
                s.fails.insert((job.sha.clone(), p), (now, n.saturating_add(1)));
            }
            s.fetch_err.insert(job.sha.clone(), (arcade_app::now(), format!("from {}: {e}", short(&job.peer))));
            if e.contains("not held here") {
                if let Some(h) = s.peer_has.get_mut(&job.peer) {
                    h.remove(&job.sha);
                }
            }
        }
    }
}

fn short(id: &str) -> &str {
    id.char_indices().nth(12).map_or(id, |(i, _)| &id[..i])
}

/// A release version's order: "v1.2.3" (a "-windows" or other suffix after the numbers ignored) as numbers, so v0.1.10
/// comes after v0.1.9; a version that isn't one sorts first.
fn version_key(v: &str) -> (u64, u64, u64) {
    let core = v.trim().trim_start_matches('v');
    let core = core.split(|c: char| c != '.' && !c.is_ascii_digit()).next().unwrap_or("");
    let mut it = core.split('.').map(|x| x.parse::<u64>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
}

/// Newest first: the higher version, then (one version signed again, as with the Windows program added to v0.1.85)
/// the later signing time. A release signed later but of an older version never comes before a newer one (@maya_mesh,
/// @strawberry/arcade-v1 #8).
pub fn newest_first(a: &Release, b: &Release) -> std::cmp::Ordering {
    version_key(&b.version).cmp(&version_key(&a.version)).then(b.time.cmp(&a.time)).then(b.id.cmp(&a.id))
}

static ST: OnceLock<Mutex<State>> = OnceLock::new();

fn st() -> std::sync::MutexGuard<'static, State> {
    ST.get_or_init(Default::default).lock().unwrap()
}

fn dir() -> PathBuf {
    HOME.get().cloned().unwrap_or_default().join("code")
}

fn file_path(sha: &str) -> PathBuf {
    dir().join("files").join(sha)
}

/// The files to keep: the programs and git bundles of the newest KEEP_PROGRAMS releases of each name, the first
/// release's bundle (the code the network started from), and every release's other files (its vendored dependencies,
/// BUILD.txt). A bundle holds the whole history up to its commit, so the newest one already has every older one's.
fn wanted(s: &State) -> BTreeMap<String, u64> {
    let mut by_name: BTreeMap<&str, Vec<&Release>> = BTreeMap::new();
    for r in s.releases.values() {
        by_name.entry(&r.name).or_default().push(r);
    }
    let mut out = BTreeMap::new();
    for (_, mut rs) in by_name {
        rs.sort_by(|a, b| newest_first(a, b));
        let first = rs.len().saturating_sub(1);
        for (i, r) in rs.iter().enumerate() {
            for (name, (sha, bytes)) in &r.files {
                let keep = if Release::is_program(name) {
                    i < KEEP_PROGRAMS
                } else if Release::is_bundle(name) {
                    i < KEEP_PROGRAMS || i == first
                } else {
                    true
                };
                if keep {
                    out.insert(sha.clone(), *bytes);
                }
            }
        }
    }
    out
}

/// Delete the files no longer [`wanted`] (an older release's programs and bundle): only the newest releases' were ever
/// fetched, but nothing deleted the older ones, so every program ever taken stayed (Ashburn 2026-11-27: 385 program
/// files, 8.6 GB of its 30 GB disk). Never before any release is known, and never a file being fetched. (files, bytes).
fn prune(s: &mut State) -> (usize, u64) {
    if s.releases.is_empty() {
        return (0, 0);
    }
    let keep = wanted(s);
    let gone: Vec<String> = s.have.iter().filter(|h| !keep.contains_key(*h) && !s.fetching.contains_key(*h)).cloned().collect();
    let (mut n, mut bytes) = (0, 0);
    for sha in gone {
        let p = file_path(&sha);
        let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        if std::fs::remove_file(&p).is_ok() || !p.exists() {
            s.have.remove(&sha);
            n += 1;
            bytes += size;
        }
    }
    if n > 0 {
        s.have_gen += 1;
    }
    (n, bytes)
}

fn prune_now() {
    let (n, bytes) = prune(&mut st());
    if n > 0 {
        eprintln!("arc code: {n} file(s) of older releases deleted ({} MB): only the newest {KEEP_PROGRAMS} releases' programs and bundles are kept", bytes >> 20);
    }
}

/// Take a release record in (checked, saved). Whether it was new.
fn take_release(record: &str, sig: &str, pq_sig: &str) -> Result<bool, String> {
    let r = Release::check(record, sig, pq_sig)?;
    let mut s = st();
    // Known already: unless it came without its post-quantum signature (passed on by an arcade from before them, which
    // drops pq_sig) and this copy has one, which then replaces it.
    if s.releases.get(&r.id).is_some_and(|had| !had.pq_sig.is_empty() || r.pq_sig.is_empty()) {
        return Ok(false);
    }
    let d = dir().join("releases");
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    std::fs::write(d.join(format!("{}.json", r.id)), json!({"record": r.record, "sig": r.sig, "pq_sig": r.pq_sig}).to_string()).map_err(|e| e.to_string())?;
    eprintln!("arc code: release {} {} (commit {}) known{}", r.name, r.version, &r.commit[..12], if r.pq_sig.is_empty() { "" } else { ", signed post-quantum too" });
    // A copy that now has its pq_sig goes to every link again (they were told of it without).
    if s.releases.contains_key(&r.id) {
        for t in s.told.values_mut() {
            t.remove(&r.id);
        }
    }
    s.releases.insert(r.id.clone(), r);
    Ok(true)
}

/// Keep a file whose bytes hash to `sha`: written beside, checked, then moved in.
fn keep_file(sha: &str, src: &Path) -> Result<(), String> {
    let mut h = Sha256::new();
    let mut f = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    if hex::encode(h.finalize()) != sha {
        return Err(format!("{WRONG_FILE}: {} isn't {sha}", src.display()));
    }
    std::fs::create_dir_all(dir().join("files")).map_err(|e| e.to_string())?;
    std::fs::copy(src, file_path(sha).with_extension("in")).map_err(|e| e.to_string())?;
    std::fs::rename(file_path(sha).with_extension("in"), file_path(sha)).map_err(|e| e.to_string())?;
    let mut s = st();
    if s.have.insert(sha.to_string()) {
        s.have_gen += 1;
    }
    Ok(())
}

/// Start: the trusted keys, the releases and files kept here, and the fetcher.
pub fn start(node: &Arc<Node>, test_key: Option<String>, test_pq_key: Option<String>) {
    let mut keys = trusted_keys();
    if let Some(k) = test_key.as_deref().and_then(decode_release_key) {
        if !keys.iter().any(|h| h.as_bytes() == k.as_bytes()) {
            keys.push(k);
        }
    }
    let _ = KEYS.set(keys);
    let mut pq = trusted_pq_keys();
    match test_pq_key.as_deref().map(|k| decode_pq_key(k)) {
        Some(Some(k)) => pq.push(k),
        Some(None) => eprintln!("arc code: --code-pq-key isn't an ML-DSA-65 public key (hex): left out"),
        None => {}
    }
    if pq.len() < RELEASE_PQ_KEYS.len() {
        eprintln!("arc code: a built-in post-quantum release key doesn't decode");
    }
    let _ = PQ_KEYS.set(pq);
    let _ = HOME.set(node.home.clone());
    if let Ok(rd) = std::fs::read_dir(dir().join("releases")) {
        for e in rd.flatten() {
            if let Some(v) = std::fs::read_to_string(e.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
                let _ = take_release(v["record"].as_str().unwrap_or(""), v["sig"].as_str().unwrap_or(""), v["pq_sig"].as_str().unwrap_or(""));
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(dir().join("files")) {
        let mut s = st();
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.len() == 64 {
                s.have.insert(n);
                s.have_gen += 1;
            }
        }
    }
    st().served = load_served();
    prune_now();
    let node = node.clone();
    let _ = std::thread::Builder::new().name("arc code".into()).spawn(move || {
        let mut last_prune = Instant::now();
        loop {
            fetch_round(&node);
            // A new release makes the oldest kept one's programs unwanted: deleted within the hour.
            if last_prune.elapsed() > Duration::from_secs(3600) {
                prune_now();
                last_prune = Instant::now();
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    });
}

/// Whether a peer is linked now, and whether directly.
fn linked(p: &str) -> Option<bool> {
    crate::crvia::linked(p).then(|| crate::meshsvc::direct_up(p))
}

/// Start fetches of missing files (in 48 kB pieces): up to PARALLEL at once, each from a different linked holder,
/// each in a thread of its own. 2026-11-21: was one file at a time, always from the first holder found, so one
/// overloaded holder (the publisher) held a whole rollout up while other arcades already had the files.
fn fetch_round(_node: &Node) {
    let (jobs, logs) = plan(&mut st(), Instant::now(), &linked);
    for l in logs {
        eprintln!("{l}");
    }
    for job in jobs {
        let j = job.clone();
        if let Err(e) = std::thread::Builder::new().name("arc code fetch".into()).spawn(move || run(j)) {
            finish(&mut st(), &job, &Err(format!("no thread: {e}")), Instant::now());
        }
    }
}

/// One fetch, start to end; the file comes off `fetching` however it ends (a panic too, so it can't stay marked).
fn run(job: Job) {
    struct Done(Option<Job>);
    impl Drop for Done {
        fn drop(&mut self) {
            if let Some(job) = self.0.take() {
                finish(&mut st(), &job, &Err("the fetch stopped".into()), Instant::now());
            }
        }
    }
    let mut done = Done(Some(job.clone()));
    let part = file_path(&job.sha).with_extension("part");
    let mut from = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if begin(&mut st(), &job, from) {
        let _ = std::fs::remove_file(&part);
        from = 0;
    }
    let t0 = Instant::now();
    let least = || least_rate(&st(), &job, Instant::now(), &linked);
    let r = fetch(|| crate::crvia::Via::open(&job.peer).map(|v| (v.id, v)), &job.sha, job.bytes, &least);
    match &r {
        Ok(()) => eprintln!("arc code: fetched {} ({} bytes, from byte {from}) from {} in {:.1} s", short(&job.sha), job.bytes, short(&job.peer), t0.elapsed().as_secs_f64()),
        Err(e) => eprintln!("arc code: fetching {} from {} (from byte {from}): {e}", short(&job.sha), short(&job.peer)),
    }
    done.0 = None;
    let served = {
        let mut s = st();
        let was = s.served.clone();
        finish(&mut s, &job, &r, Instant::now());
        (s.served != was).then(|| s.served.clone())
    };
    if let Some(now) = served {
        save_served(&now);
    }
}

/// A file from one holder: `open` gives a pipe to the holder and the id its answers carry. The pieces go into
/// `<sha>.part`, which stays when a try fails, so the next try (from any holder, unless [`begin`] says otherwise) goes on
/// from the last whole piece. `least`: the rate it is held to now ([`least_rate`]).
fn fetch<P: crate::crsource::Pipe>(mut open: impl FnMut() -> Result<(u64, P), String>, sha: &str, bytes: u64, least: &dyn Fn() -> u64) -> Result<(), String> {
    std::fs::create_dir_all(dir().join("files")).map_err(|e| e.to_string())?;
    let part = file_path(sha).with_extension("part");
    let mut out = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&part).map_err(|e| e.to_string())?;
    // Resume where an earlier try stopped.
    let mut at = out.metadata().map(|m| m.len()).unwrap_or(0).min(bytes);
    at -= at % CHUNK;
    out.set_len(at).map_err(|e| e.to_string())?;
    out.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
    // Up to WINDOW pieces asked at once, written in order as their answers come; an error ends the try (the next one
    // resumes from the last whole piece written).
    let mut asked: std::collections::VecDeque<(u64, P)> = std::collections::VecDeque::new();
    let mut next = at;
    let (start, t0) = (at, Instant::now());
    while at < bytes {
        if t0.elapsed() > SLOW_AFTER && too_slow(at - start, t0.elapsed(), least()) {
            return Err(format!("{TOO_SLOW}: {} bytes in {} s", at - start, t0.elapsed().as_secs()));
        }
        while asked.len() < WINDOW && next < bytes {
            let (id, mut via) = open()?;
            via.send(&Frame::new(json!({"t": "co", "op": "g", "id": id, "f": sha, "at": next})))?;
            asked.push_back((next, via));
            next += CHUNK;
        }
        let (want, mut via) = asked.pop_front().expect("asked above");
        let f = via.recv(Instant::now() + Duration::from_secs(30))?;
        if let Some(e) = f.head["err"].as_str() {
            return Err(format!("peer: {e}"));
        }
        let n = f.blob.len() as u64;
        if n == 0 || n > CHUNK || want + n > bytes || (n < CHUNK && want + n != bytes) {
            return Err("a wrong-sized piece".into());
        }
        out.seek(SeekFrom::Start(want)).map_err(|e| e.to_string())?;
        out.write_all(&f.blob).map_err(|e| e.to_string())?;
        at = want + n;
    }
    drop(out);
    let r = keep_file(sha, &part);
    let _ = std::fs::remove_file(&part);
    r
}

/// A mesh link to `peer` came up: it is told the releases and the files held here again. 2026-11-21: what a peer had
/// been told was kept across its links, so an arcade that restarted (its list of who holds what empty) was never
/// told again which files its peers hold, and sat with nothing to fetch ("fetching": [], 93 MB missing) until a
/// peer happened to get a new file.
pub fn link_up(peer: &str) {
    let mut s = st();
    s.told.remove(peer);
    s.have_told.remove(peer);
}

/// What this link hasn't been told: release records, and (when it changed) the files held here.
pub fn tick(peer: &str, link: &mut Link) -> Result<(), LinkError> {
    if KEYS.get().is_none() {
        return Ok(());
    }
    let (records, have) = {
        let mut s = st();
        let told = s.told.entry(peer.to_string()).or_default().clone();
        let new: Vec<(String, String, String, String)> = s.releases.values().filter(|r| !told.contains(&r.id)).map(|r| (r.id.clone(), r.record.clone(), r.sig.clone(), r.pq_sig.clone())).collect();
        let t = s.told.get_mut(peer).expect("made above");
        for (id, _, _, _) in &new {
            t.insert(id.clone());
        }
        let n = s.have_gen;
        let have = (s.have_told.get(peer) != Some(&n)).then(|| s.have.iter().cloned().collect::<Vec<_>>());
        s.have_told.insert(peer.to_string(), n);
        (new, have)
    };
    for (_, record, sig, pq_sig) in records {
        // pq_sig only when there is one: arcades before it read only record and sig.
        let mut head = json!({"t": "co", "op": "r", "record": record, "sig": sig});
        if !pq_sig.is_empty() {
            head["pq_sig"] = json!(pq_sig);
        }
        link.send(&Frame::new(head))?;
    }
    if let Some(have) = have {
        link.send(&Frame::new(json!({"t": "co", "op": "h", "files": have})))?;
    }
    Ok(())
}

/// A "co" frame.
pub fn on_frame(link: &mut Link, f: &Frame) -> Result<(), LinkError> {
    if KEYS.get().is_none() {
        return Ok(());
    }
    match f.head["op"].as_str().unwrap_or("") {
        "r" => {
            if let (Some(record), Some(sig)) = (f.head["record"].as_str(), f.head["sig"].as_str()) {
                let _ = take_release(record, sig, f.head["pq_sig"].as_str().unwrap_or(""));
            }
        }
        "h" => {
            let files: HashSet<String> = f.head["files"].as_array().into_iter().flatten().filter_map(|x| x.as_str().filter(|s| s.len() == 64).map(String::from)).take(100_000).collect();
            st().peer_has.insert(link.peer_id.clone(), files);
        }
        "g" => {
            let id = f.head["id"].as_u64().unwrap_or(0);
            let (sha, at) = (f.head["f"].as_str().unwrap_or(""), f.head["at"].as_u64().unwrap_or(0));
            let ans = |head: Value, blob: Vec<u8>| Frame { head, blob };
            if sha.len() != 64 || !st().have.contains(sha) {
                return link.send(&ans(json!({"t": "co", "op": "a", "id": id, "err": "not held here"}), Vec::new()));
            }
            let mut blob = vec![0u8; CHUNK as usize];
            let n = std::fs::File::open(file_path(sha)).and_then(|mut fh| {
                fh.seek(SeekFrom::Start(at))?;
                let mut got = 0;
                while got < blob.len() {
                    let k = fh.read(&mut blob[got..])?;
                    if k == 0 {
                        break;
                    }
                    got += k;
                }
                Ok(got)
            });
            match n {
                Ok(n) => {
                    blob.truncate(n);
                    link.send(&ans(json!({"t": "co", "op": "a", "id": id}), blob))?;
                }
                Err(e) => link.send(&ans(json!({"t": "co", "op": "a", "id": id, "err": e.to_string()}), Vec::new()))?,
            }
        }
        _ => {}
    }
    Ok(())
}

/// The name the arcade's own releases go by.
pub const ARCADE_V1: &str = "@arcade/arcade-v1";

/// Every release of `name` with its `file` held here, newest first: (release, the file's path). The updater
/// re-checks the signature from here before it installs. `relrepo` shows the newest bundle as a repository.
pub fn held_files(name: &str, file: &str) -> Vec<(Release, PathBuf)> {
    let s = st();
    let mut v: Vec<(Release, PathBuf)> = s
        .releases
        .values()
        .filter(|r| r.name == name)
        .filter_map(|r| {
            let (sha, _) = r.files.get(file)?;
            s.have.contains(sha).then(|| (r.clone(), file_path(sha)))
        })
        .collect();
    v.sort_by(|a, b| newest_first(&a.0, &b.0));
    v
}

/// A release file's path here when this arcade holds it (by its sha256, as a release record names it).
pub fn held_path(sha: &str) -> Option<PathBuf> {
    st().have.contains(sha).then(|| file_path(sha))
}

/// Every release of `name` known here (held or not), newest first.
pub fn releases_of(name: &str) -> Vec<Release> {
    let mut v: Vec<Release> = st().releases.values().filter(|r| r.name == name).cloned().collect();
    v.sort_by(|a, b| b.time.cmp(&a.time));
    v
}

// ---------------- the local API ----------------

/// `code.status`: the releases known here and which of their files are held.
pub fn status() -> Value {
    let s = st();
    let want = wanted(&s);
    let releases: Vec<Value> = s
        .releases
        .values()
        .map(|r| {
            let files: Vec<Value> = r.files.iter().map(|(n, (sha, b))| json!({"name": n, "sha256": sha, "bytes": b, "held": s.have.contains(sha), "kept": want.contains_key(sha)})).collect();
            json!({"id": r.id, "name": r.name, "version": r.version, "commit": r.commit, "time": r.time, "pq_signed": !r.pq_sig.is_empty(), "files": files})
        })
        .collect();
    let missing: u64 = want.iter().filter(|(sha, _)| !s.have.contains(*sha)).map(|(_, b)| b).sum();
    // Each file still missing: how many linked arcades say they hold it, and the last failed try (why a file isn't
    // coming, which a bare "bytes_missing" didn't say).
    let missing_files: Vec<Value> = want
        .iter()
        .filter(|(sha, _)| !s.have.contains(*sha))
        .map(|(sha, b)| {
            let linked: Vec<&String> = s.peer_has.iter().filter(|(p, has)| has.contains(sha) && crate::crvia::linked(p)).map(|(p, _)| p).collect();
            // Of those, the ones not in a backoff for this file (2026-11-21).
            let ready = linked.iter().filter(|p| !resting(&s.fails, sha, p, Instant::now())).count();
            json!({"sha256": sha, "bytes": b, "linked_holders": linked.len(), "ready_holders": ready,
                   "fetching": s.fetching.contains_key(sha), "from": s.fetching.get(sha),
                   "last_error": s.fetch_err.get(sha).map(|(t, e)| json!({"at": t, "why": e}))})
        })
        .collect();
    let newest = {
        let mut rs: Vec<&Release> = s.releases.values().filter(|r| r.name == ARCADE_V1).collect();
        rs.sort_by(|a, b| newest_first(a, b));
        rs.first().map(|r| json!({"version": r.version, "id": r.id}))
    };
    json!({"trusted_keys": KEYS.get().map(|k| k.iter().map(|k| hex::encode(k.to_bytes())).collect::<Vec<_>>()).unwrap_or_default(),
           "releases": releases, "files_held": s.have.len(), "bytes_missing": missing, "fetching": s.fetching.keys().collect::<Vec<_>>(),
           "missing_files": missing_files, "newest": newest})
}

/// `code.add {record, sig, pq_sig?, files: {name: path}}`: a release made here (scripts/code-publish.py), with its files.
pub fn add(req: &Value) -> Result<Value, String> {
    let (record, sig) = (req["record"].as_str().ok_or("record required")?, req["sig"].as_str().ok_or("sig required")?);
    let pq_sig = req["pq_sig"].as_str().unwrap_or("");
    let r = Release::check(record, sig, pq_sig)?;
    for (name, (sha, _)) in &r.files {
        if st().have.contains(sha) {
            continue;
        }
        let path = req["files"][name].as_str().ok_or(format!("the file {name} is needed"))?;
        keep_file(sha, Path::new(path))?;
    }
    let new = take_release(record, sig, pq_sig)?;
    Ok(json!({"id": r.id, "new": new}))
}

/// `code.export {id, dir}`: a release's held files written into `dir` under their names.
pub fn export(req: &Value) -> Result<Value, String> {
    let id = req["id"].as_str().ok_or("id required")?;
    let to = PathBuf::from(req["dir"].as_str().ok_or("dir required")?);
    let r = st().releases.get(id).cloned().ok_or("no such release here")?;
    std::fs::create_dir_all(&to).map_err(|e| e.to_string())?;
    let mut written = Vec::new();
    for (name, (sha, _)) in &r.files {
        if file_path(sha).exists() {
            std::fs::copy(file_path(sha), to.join(name)).map_err(|e| e.to_string())?;
            written.push(name.clone());
        }
    }
    std::fs::write(to.join("release.json"), json!({"record": r.record, "sig": r.sig, "pq_sig": r.pq_sig}).to_string()).map_err(|e| e.to_string())?;
    Ok(json!({"id": r.id, "dir": to, "written": written, "commit": r.commit}))
}

#[cfg(test)]
mod order_tests {
    use super::*;

    fn rel(version: &str, time: u64, id: &str) -> Release {
        Release { id: id.into(), record: String::new(), sig: String::new(), pq_sig: String::new(), name: ARCADE_V1.into(), version: version.into(), commit: String::new(), time, files: Default::default() }
    }

    /// The newest release is the highest version as numbers; one version signed again sorts by its later time; an
    /// older version signed later never comes first (@strawberry/arcade-v1 #8: v0.1.85 re-signed after v0.1.86).
    #[test]
    fn releases_order_by_version_then_signing_time() {
        assert!(version_key("v0.1.10") > version_key("v0.1.9"));
        assert_eq!(version_key("v0.1.85-windows"), version_key("v0.1.85"));
        let mut v = vec![rel("v0.1.85", 100, "a"), rel("v0.1.86", 200, "b"), rel("v0.1.85", 300, "c"), rel("v0.1.9", 400, "d"), rel("v0.1.10", 50, "e")];
        v.sort_by(newest_first);
        let ids: Vec<&str> = v.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["b", "c", "a", "e", "d"]);
    }

    /// Only the newest KEEP_PROGRAMS releases' programs and bundles are kept (and the first release's bundle);
    /// every release's dependencies stay. What isn't wanted is deleted (Ashburn 2026-11-27: 8.6 GB of old programs).
    #[test]
    fn only_the_newest_releases_programs_and_bundles_stay() {
        let mut s = State::default();
        for i in 0..8u64 {
            let mut r = rel(&format!("v0.1.{}", 100 + i), i, &format!("r{i}"));
            r.files.insert("program-linux-x86_64".into(), (format!("prog{i}"), 70));
            r.files.insert("arcade-v1.bundle".into(), (format!("bund{i}"), 11));
            r.files.insert("vendor.tar.zst".into(), (if i < 4 { "vendA".to_string() } else { "vendB".to_string() }, 62));
            s.releases.insert(r.id.clone(), r);
        }
        let w = wanted(&s);
        for i in 0..8 {
            assert_eq!(w.contains_key(&format!("prog{i}")), i >= 3, "program of release {i}");
            assert_eq!(w.contains_key(&format!("bund{i}")), i >= 3 || i == 0, "bundle of release {i} (the first is kept)");
        }
        assert!(w.contains_key("vendA") && w.contains_key("vendB"), "every release's dependencies stay");
        // Held here: all of them, plus one being fetched that no release names yet.
        s.have = w.keys().cloned().chain((0..8).flat_map(|i| [format!("prog{i}"), format!("bund{i}")])).chain(["busy".to_string()]).collect();
        s.fetching.insert("busy".into(), "peer".into());
        let (n, _) = prune(&mut s);
        assert_eq!(n, 5, "programs 0-2 and bundles 1-2");
        assert!(!s.have.contains("prog0") && !s.have.contains("bund1") && s.have.contains("bund0") && s.have.contains("prog7"));
        assert!(s.have.contains("busy"), "a file being fetched is never deleted");
        // No release known (a fresh start that hasn't read them yet): nothing is deleted.
        let mut empty = State { have: ["x".to_string()].into_iter().collect(), ..Default::default() };
        assert_eq!(prune(&mut empty).0, 0);
    }
}

/// Fetching from any holder (2026-11-21): holder choice, rotation and backoff, two files at once, and a file that
/// still arrives when its first holder stops answering partway.
#[cfg(test)]
mod fetch_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn id(c: char) -> String {
        c.to_string().repeat(64)
    }

    /// A state wanting `files` (sha, bytes, the peers that hold it) in one release.
    fn state(files: &[(&str, u64, &[&str])]) -> State {
        let mut s = State::default();
        let mut r = Release { id: "r".into(), record: String::new(), sig: String::new(), pq_sig: String::new(), name: ARCADE_V1.into(), version: "v1.0.0".into(), commit: String::new(), time: 0, files: Default::default() };
        for (i, (sha, bytes, holders)) in files.iter().enumerate() {
            r.files.insert(format!("f{i}"), (sha.to_string(), *bytes));
            for h in *holders {
                s.peer_has.entry(h.to_string()).or_default().insert(sha.to_string());
            }
        }
        s.releases.insert("r".into(), r);
        s
    }

    #[test]
    fn backoff_grows_to_ten_minutes() {
        let secs: Vec<u64> = (1..=6).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, [30, 120, 480, 600, 600, 600]);
        assert_eq!(backoff(u32::MAX).as_secs(), 600);
    }

    #[test]
    fn holder_choice_prefers_direct_and_skips_resting_and_busy() {
        let (a, b, c) = (id('a'), id('b'), id('c'));
        let f = id('f');
        let now = Instant::now();
        let holders = vec![(a.clone(), false), (b.clone(), true), (c.clone(), false)];
        let mut fails = HashMap::new();
        let none = HashSet::new();
        assert_eq!(pick_holder(&f, &holders, &fails, &none, &none, now), Some(b.clone()), "a direct link first");
        fails.insert((f.clone(), b.clone()), (now, 1));
        assert_eq!(pick_holder(&f, &holders, &fails, &none, &none, now), Some(a.clone()), "the direct one is resting: next by id");
        let busy: HashSet<String> = [a.clone()].into();
        assert_eq!(pick_holder(&f, &holders, &fails, &busy, &none, now), Some(c.clone()), "one busy with another file is skipped");
        let busy: HashSet<String> = [a.clone(), c.clone()].into();
        assert_eq!(pick_holder(&f, &holders, &fails, &busy, &none, now), None);
        // After its backoff the direct one is back, but one that never failed comes before it.
        let later = now + Duration::from_secs(31);
        assert_eq!(pick_holder(&f, &holders, &fails, &none, &none, later), Some(a.clone()));
        // All failed once: the one that failed longest ago first.
        fails.insert((f.clone(), a.clone()), (now + Duration::from_secs(2), 1));
        fails.insert((f.clone(), c.clone()), (now + Duration::from_secs(1), 1));
        let late = now + Duration::from_secs(60);
        assert_eq!(pick_holder(&f, &[(a.clone(), false), (c.clone(), false)], &fails, &none, &none, late), Some(c.clone()));
        // A failure counts for that file only.
        assert_eq!(pick_holder(&id('g'), &holders, &fails, &none, &none, now), Some(b.clone()));
        // One that sent a whole right file before is asked before any that only says it holds one, unless it is resting.
        let served: HashSet<String> = [c.clone()].into();
        assert_eq!(pick_holder(&id('g'), &holders, &fails, &none, &served, now), Some(c.clone()));
        fails.insert((id('g'), c), (now, 1));
        assert_eq!(pick_holder(&id('g'), &holders, &fails, &none, &served, now), Some(b));
    }

    #[test]
    fn a_much_slower_holder_is_left() {
        assert!(!too_slow(0, Duration::from_secs(60), FAIR_RATE), "a slow start isn't judged yet");
        assert!(too_slow(5 * CHUNK, Duration::from_secs(150), SLOW_RATE));
        assert!(!too_slow(40 * CHUNK, Duration::from_secs(150), SLOW_RATE));
    }

    /// The seconds until a file of 60 MB is here, from holders that send so many bytes a second (and whether the pieces
    /// are the file's); None after two days.
    fn arrives(s: &mut State, f: &str, rate: &dyn Fn(&str) -> (u64, bool)) -> Option<u64> {
        const BYTES: u64 = 60_000_000;
        let link = |_: &str| Some(true);
        let t0 = Instant::now();
        let (mut at, mut part, mut mixed) = (0u64, 0u64, false);
        while at < 2 * 86_400 {
            let now = t0 + Duration::from_secs(at);
            let Some(job) = plan(s, now, &link).0.pop() else {
                at += 3;
                continue;
            };
            if begin(s, &job, part) {
                (part, mixed) = (0, false);
            }
            let (bps, whole) = rate(&job.peer);
            // It is looked at once a second.
            let (mut took, mut got, mut r) = (0u64, 0u64, Ok(()));
            while part + got < BYTES {
                took += 1;
                got += bps;
                let least = least_rate(s, &job, now + Duration::from_secs(took), &link);
                if too_slow(got, Duration::from_secs(took), least) {
                    r = Err(TOO_SLOW.to_string());
                    break;
                }
            }
            at += took;
            mixed |= !whole;
            part += got;
            if r.is_ok() {
                if mixed {
                    r = Err(format!("{WRONG_FILE}: x"));
                }
                (part, mixed) = (0, false);
            }
            finish(s, &job, &r, t0 + Duration::from_secs(at));
            if r.is_ok() {
                assert!(s.fetching.is_empty() && job.sha == f);
                return Some(at);
            }
        }
        None
    }

    /// Slow holders give way to one that sends faster, each after two minutes. Where every holder is slow the file
    /// still arrives, also when it has to come from one alone. One that sent a right file before is asked first, after a
    /// restart too.
    #[test]
    fn slow_holders_give_way() {
        let f = id('f');
        let slower: Vec<String> = (0..10).map(|i| format!("{i:064x}")).collect();
        let good = id('e');
        let mut all: Vec<&str> = slower.iter().map(String::as_str).collect();
        all.push(&good);
        let rate = |p: &str| if p == id('e') { (1_000_000, true) } else { (9_000, false) };
        let mut s = state(&[(&f, 60_000_000, &all)]);
        let took = arrives(&mut s, &f, &rate).expect("it arrives");
        assert!(took < 3_600, "{took} s");
        assert!(s.served.contains(&good));

        // Known from before: first, whatever the others' ids.
        let mut s = state(&[(&f, 60_000_000, &all)]);
        s.served.insert(good.clone());
        assert!(arrives(&mut s, &f, &rate).unwrap() < 70);

        // Holders on a slow line, together with much slower ones: a hundred kB a second still gets through.
        let slow = |p: &str| if p == id('e') { (100_000, true) } else { (9_000, false) };
        let took = arrives(&mut state(&[(&f, 60_000_000, &all[7..])]), &f, &slow).expect("it arrives");
        assert!(took < 4 * 3_600, "{took} s");
        let took = arrives(&mut state(&[(&f, 60_000_000, &[&slower[0], &good])]), &f, &|_| (20_000, true)).expect("all slow");
        assert!(took < 2 * 3_600, "{took} s");
        // One known from before is asked first, on a home line too, up to its free tries.
        let known = |who: &[&String], bps: u64| {
            let mut s = state(&[(&f, 60_000_000, &all)]);
            s.served.extend(who.iter().map(|p| p.to_string()));
            arrives(&mut s, &f, &|p| if p == id('e') { (bps, true) } else { (9_000, false) }).expect("it arrives")
        };
        assert!(known(&[&good], 100_000) < 660 && known(&[&good], 50_000) < 1_260);
        let slower: Vec<&String> = slower.iter().collect();
        for bps in [1_000_000, 100_000] {
            assert!(known(&slower, bps) < 2 * 3_600, "{bps}");
        }
        let everyone: Vec<&String> = slower.iter().copied().chain([&good]).collect();
        assert!(known(&everyone, 100_000) < 3_600);
        // Alone it is held to the least only.
        let (s, job) = (state(&[(&f, 1, &[&good])]), Job { sha: f.clone(), bytes: 1, peer: good.clone() });
        assert_eq!(least_rate(&s, &job, Instant::now(), &|_| Some(true)), SLOW_RATE);
    }

    /// One holder sends wrong pieces and stops; another ends the file, which then isn't the right one. Both are
    /// passed over for a while, the file is started over with one holder at a time, and it arrives. The one that sends
    /// a wrong file by itself is left out for good.
    #[test]
    fn a_file_with_wrong_pieces_is_taken_from_one_holder_at_a_time() {
        let f = id('f');
        let (bad, good) = (id('a'), id('b'));
        let mut s = state(&[(&f, 10 * CHUNK, &[&bad, &good])]);
        let link = |_: &str| Some(false);
        let mut now = Instant::now();
        let (mut part, mut junk) = (0u64, false);
        let mut tries = Vec::new();
        for _ in 0..400 {
            for job in plan(&mut s, now, &link).0 {
                if begin(&mut s, &job, part) {
                    (part, junk) = (0, false);
                }
                let r = if job.peer == bad {
                    (part, junk) = (part.max(CHUNK), true);
                    Err("peer: busy".to_string())
                } else {
                    let r = if junk { Err(format!("{WRONG_FILE}: x")) } else { Ok(()) };
                    (part, junk) = (0, false);
                    r
                };
                tries.push((job.peer == good, r.is_ok()));
                if r.is_ok() {
                    s.have.insert(f.clone());
                }
                finish(&mut s, &job, &r, now);
            }
            now += Duration::from_secs(3);
        }
        assert!(s.have.contains(&f), "{tries:?}");
        assert!(tries.len() <= 4, "{tries:?}");
        assert!(s.served.contains(&good) && s.alone.is_empty() && s.wrong.is_empty() && s.fails.is_empty());

        // By itself: a whole wrong file, twice, and it isn't asked for that file again.
        let mut s = state(&[(&f, 10, &[&bad])]);
        for n in 1..=2 {
            let (jobs, _) = plan(&mut s, now, &link);
            assert!(!begin(&mut s, &jobs[0], 0));
            finish(&mut s, &jobs[0], &Err(format!("{WRONG_FILE}: x")), now);
            assert_eq!(s.wrong[&(f.clone(), bad.clone())], n);
            now += Duration::from_secs(700);
        }
        assert!(plan(&mut s, now, &link).0.is_empty());
        // Pieces from before a start are nobody's here: no holder answers for them alone.
        let mut s = state(&[(&f, 10 * CHUNK, &[&good])]);
        let (jobs, _) = plan(&mut s, now, &link);
        assert!(!begin(&mut s, &jobs[0], 3 * CHUNK));
        finish(&mut s, &jobs[0], &Err(format!("{WRONG_FILE}: x")), now);
        assert!(s.wrong.is_empty() && s.alone.contains(&f));
    }

    #[test]
    fn failures_rotate_through_holders_then_back_off() {
        let (a, b) = (id('a'), id('b'));
        let f = id('f');
        let mut s = state(&[(&f, 10, &[&a, &b])]);
        let link = |p: &str| Some(p.starts_with('a'));
        let t0 = Instant::now();
        let at = |secs| t0 + Duration::from_secs(secs);
        let (jobs, logs) = plan(&mut s, t0, &link);
        assert_eq!(jobs, [Job { sha: f.clone(), bytes: 10, peer: a.clone() }]);
        assert!(logs.is_empty());
        assert!(plan(&mut s, t0, &link).0.is_empty(), "a file is fetched once at a time");
        finish(&mut s, &jobs[0], &Err("no answer over its mesh link in time".into()), t0);
        assert!(!s.fetching.contains_key(&f));
        let (jobs, logs) = plan(&mut s, at(3), &link);
        assert_eq!(jobs[0].peer, b, "the next try goes to the other holder");
        assert_eq!(logs, [format!("arc code: {} switching holder from {} to {}", short(&f), short(&a), short(&b))]);
        finish(&mut s, &jobs[0], &Err("its mesh link went down".into()), at(3));
        let (jobs, logs) = plan(&mut s, at(6), &link);
        assert!(jobs.is_empty());
        assert_eq!(logs.len(), 1, "no holder left, logged: {logs:?}");
        assert!(logs[0].contains("no holder left"));
        assert!(plan(&mut s, at(9), &link).1.is_empty(), "logged once");
        // After 30 s the first holder is tried again; failing a second time rests it 2 minutes.
        let (jobs, _) = plan(&mut s, at(31), &link);
        assert_eq!(jobs[0].peer, a);
        finish(&mut s, &jobs[0], &Err("no answer over its mesh link in time".into()), at(31));
        let (jobs, _) = plan(&mut s, at(34), &link);
        assert_eq!(jobs[0].peer, b);
        finish(&mut s, &jobs[0], &Err("no answer over its mesh link in time".into()), at(34));
        assert!(plan(&mut s, at(100), &link).0.is_empty(), "both resting two minutes");
        let (jobs, _) = plan(&mut s, at(152), &link);
        assert_eq!(jobs[0].peer, a);
        finish(&mut s, &jobs[0], &Ok(()), at(160));
        assert!(s.fails.is_empty() && s.fetch_err.is_empty() && s.last_holder.is_empty());
    }

    #[test]
    fn two_files_at_once_from_different_holders() {
        let (a, b) = (id('a'), id('b'));
        let (f, g, h) = (id('1'), id('2'), id('3'));
        let mut s = state(&[(&f, 10, &[&a, &b]), (&g, 10, &[&a, &b]), (&h, 10, &[&a])]);
        let link = |_: &str| Some(false);
        let (jobs, _) = plan(&mut s, Instant::now(), &link);
        assert_eq!(jobs.len(), PARALLEL);
        assert_ne!(jobs[0].peer, jobs[1].peer);
        assert!(plan(&mut s, Instant::now(), &link).0.is_empty(), "at most PARALLEL");
        // A holder that isn't linked isn't a holder; one that says it doesn't hold a file is dropped for it.
        let mut s = state(&[(&f, 10, &[&a, &b])]);
        let only_b = |p: &str| (p == b).then_some(false);
        let (jobs, _) = plan(&mut s, Instant::now(), &only_b);
        assert_eq!(jobs[0].peer, b);
        finish(&mut s, &jobs[0], &Err("peer: not held here".into()), Instant::now());
        assert!(!s.peer_has[&b].contains(&f));
        let (jobs, logs) = plan(&mut s, Instant::now(), &only_b);
        assert!(jobs.is_empty());
        assert_eq!(logs, [format!("arc code: {} has no linked holder", short(&f))]);
    }

    /// A holder over a fake mesh link: answers pieces of `data`, or (from byte `fail_at` on) no answer.
    struct Holder {
        data: Arc<Vec<u8>>,
        fail_at: u64,
        asked: Arc<Mutex<Vec<u64>>>,
        at: Option<u64>,
    }

    impl crate::crsource::Pipe for Holder {
        fn send(&mut self, f: &Frame) -> Result<(), String> {
            let at = f.head["at"].as_u64().unwrap();
            self.asked.lock().unwrap().push(at);
            self.at = Some(at);
            Ok(())
        }
        fn recv(&mut self, _until: Instant) -> Result<Frame, String> {
            let at = self.at.take().unwrap();
            if at >= self.fail_at {
                return Err("no answer over its mesh link in time".into());
            }
            let end = (at + CHUNK).min(self.data.len() as u64);
            Ok(Frame { head: json!({"t": "co", "op": "a"}), blob: self.data[at as usize..end as usize].to_vec() })
        }
    }

    /// The first holder stops answering partway (and is then left alone in its backoff); the file still arrives,
    /// from the second holder, which is asked only for the pieces not fetched yet.
    #[test]
    fn a_file_arrives_from_a_second_holder_resuming_where_the_first_stopped() {
        let _ = HOME.set(std::env::temp_dir().join(format!("arccode-test-{}", std::process::id())));
        let data: Arc<Vec<u8>> = Arc::new((0..5 * CHUNK + 1234).map(|i| (i * 7 % 251) as u8).collect());
        let sha = sha_hex(&data);
        let (a, b) = (id('a'), id('b'));
        let mut s = state(&[(&sha, data.len() as u64, &[&a, &b])]);
        let link = |p: &str| Some(p.starts_with('a'));
        let asked: HashMap<String, Arc<Mutex<Vec<u64>>>> = [(a.clone(), Default::default()), (b.clone(), Default::default())].into();
        static IDS: AtomicU64 = AtomicU64::new(1);
        let mut now = Instant::now();
        let mut from = Vec::new();
        for _ in 0..10 {
            for job in plan(&mut s, now, &link).0 {
                let fail_at = if job.peer == a { 3 * CHUNK } else { u64::MAX };
                let (log, d) = (asked[&job.peer].clone(), data.clone());
                let r = fetch(|| Ok((IDS.fetch_add(1, Ordering::Relaxed), Holder { data: d.clone(), fail_at, asked: log.clone(), at: None })), &job.sha, job.bytes, &|| SLOW_RATE);
                from.push((job.peer.clone(), r.is_ok()));
                if r.is_ok() {
                    s.have.insert(job.sha.clone());
                }
                finish(&mut s, &job, &r, now);
            }
            now += Duration::from_secs(3);
        }
        assert_eq!(from, [(a.clone(), false), (b.clone(), true)]);
        assert_eq!(std::fs::read(file_path(&sha)).unwrap(), *data);
        assert!(st().have.contains(&sha));
        let b_asked = asked[&b].lock().unwrap().clone();
        assert_eq!(b_asked, [3 * CHUNK, 4 * CHUNK, 5 * CHUNK], "the second holder goes on from the pieces already here");
        assert!(!file_path(&sha).with_extension("part").exists());
        // The holders that served are remembered on disk; anything else in that file isn't.
        save_served(&[a.clone(), "x".to_string()].into());
        assert_eq!(load_served(), HashSet::from([a.clone()]));
        std::fs::write(served_path(), "{").unwrap();
        assert!(load_served().is_empty());
        let _ = std::fs::remove_dir_all(dir());
        let _ = std::fs::remove_dir(dir().parent().unwrap());
    }
}

#[cfg(test)]
mod pq_tests {
    use super::*;

    /// Post-quantum release signatures (docs/PQHARDEN.md 1), against a release signed by scripts/code-publish.py's
    /// library (Python cryptography, OpenSSL's ML-DSA): an ed25519 key of seed [7; 32] and an ML-DSA-65 key of seed
    /// 0..32, so the key made here from the same seed must be the one it signed with.
    #[test]
    fn a_release_signed_by_both_keys_checks_and_a_bad_or_missing_pq_signature_is_refused() {
        use ml_dsa::signature::Keypair;
        let v: Value = serde_json::from_str(include_str!("testdata/pq_release.json")).unwrap();
        let (record, sig, pq_sig) = (v["record"].as_str().unwrap(), v["sig"].as_str().unwrap(), v["pq_sig"].as_str().unwrap());
        let ed = ed25519_dalek::SigningKey::from_bytes(&[7; 32]).verifying_key();
        let seed: [u8; 32] = core::array::from_fn(|i| i as u8);
        let pq_key = ml_dsa::SigningKey::<ml_dsa::MlDsa65>::from_seed(&seed.into()).verifying_key();
        assert_eq!(hex::encode(pq_key.encode()), v["pq_pub"].as_str().unwrap(), "the same seed makes the same key here and in OpenSSL");
        let pq = [pq_key];
        // Both signatures, required or not.
        for need in [false, true] {
            let r = Release::verify_with(record, sig, pq_sig, &[ed], &pq, need).expect("signed by both");
            assert_eq!((r.version.as_str(), r.pq_sig.as_str()), ("v0.2.0", pq_sig));
        }
        // No post-quantum signature: taken while none is required (stage 1), refused once one is (stage 2).
        assert!(Release::verify_with(record, sig, "", &[ed], &pq, false).is_ok());
        assert_eq!(Release::verify_with(record, sig, "", &[ed], &pq, true).err(), Some(VerifyFail::PqMissing));
        // One given must check, even when none is required: a flipped bit, no trusted key, not hex, cut short, another key.
        let mut bad = hex::decode(pq_sig).unwrap();
        bad[100] ^= 1;
        assert_eq!(Release::verify_with(record, sig, &hex::encode(&bad), &[ed], &pq, false).err(), Some(VerifyFail::PqWrongKey));
        assert_eq!(Release::verify_with(record, sig, pq_sig, &[ed], &[], false).err(), Some(VerifyFail::PqWrongKey));
        assert_eq!(Release::verify_with(record, sig, "zz", &[ed], &pq, false).err(), Some(VerifyFail::PqWrongKey));
        assert_eq!(Release::verify_with(record, sig, &pq_sig[..200], &[ed], &pq, false).err(), Some(VerifyFail::PqWrongKey));
        let other = ml_dsa::SigningKey::<ml_dsa::MlDsa65>::from_seed(&[9u8; 32].into()).verifying_key();
        assert_eq!(Release::verify_with(record, sig, pq_sig, &[ed], &[other], false).err(), Some(VerifyFail::PqWrongKey));
        // The signature is over this release with this context: another context fails, the right one signed here passes.
        let sk = ml_dsa::SigningKey::<ml_dsa::MlDsa65>::from_seed(&seed.into());
        let id = sha_hex(record.as_bytes());
        let wrong_ctx = hex::encode(sk.expanded_key().sign_deterministic(&release_message(&id), b"something else").unwrap().encode());
        assert_eq!(Release::verify_with(record, sig, &wrong_ctx, &[ed], &pq, false).err(), Some(VerifyFail::PqWrongKey));
        let right = hex::encode(sk.expanded_key().sign_deterministic(&release_message(&id), PQ_CONTEXT).unwrap().encode());
        assert!(Release::verify_with(record, sig, &right, &[ed], &pq, true).is_ok(), "signed here the same way: taken");
        // The ed25519 signature still comes first and still counts: a good pq_sig doesn't make up for a bad sig.
        assert_eq!(Release::verify_with(record, &"00".repeat(64), pq_sig, &[ed], &pq, false).err(), Some(VerifyFail::WrongKey));
    }

    /// The built-in post-quantum release key decodes (a key that didn't would leave stage 2 refusing everything).
    #[test]
    fn the_built_in_post_quantum_release_key_decodes() {
        assert_eq!(RELEASE_PQ_KEYS.iter().filter_map(|k| decode_pq_key(k)).count(), RELEASE_PQ_KEYS.len());
        assert_eq!(RELEASE_PQ_KEYS[0].len(), 2 * 1952);
    }
}
