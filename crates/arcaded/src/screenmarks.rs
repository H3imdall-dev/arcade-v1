//! Shared "mark as sensitive" for content screening (crate::screening): an operator marks a picture or text from the
//! chains as sensitive, this arcade covers it at once, and other arcades are told so they cover it too before their own
//! screener has looked.
//!
//! - **Here:** `screening.mark {path | sha, verdict}` (Admin). `verdict` "sensitive" marks it (covered here, behind the usual
//!   click-to-show, and told to the mesh); "ok" shows it here whatever other arcades marked (never told); "" forgets
//!   both. The operator's word comes first, before any screener's verdict, and holds even with screening off.
//! - **The record** (`{t:"sm", v:1, node, at, marks:[[sha256, at], ...], sig}`): this arcade's whole list of marks,
//!   newest first, at most [`MARKS_MAX`] (older ones are no longer told, but stay covered here), signed with the mesh key. Only content hashes: never
//!   the content, a reason, an address or who looked. Unmarking sends the list without it; an empty list unmarks
//!   everything.
//! - **How it travels:** as the signed system-info records do (crate::sysinfo): an "sm" frame on every link at link-up,
//!   passed on across the mesh when it is newer than what an arcade had, with per-arcade and per-link limits. Sent on
//!   every change (at most once a minute) and every [`EVERY`]. Newest `at` wins; a list is dropped [`KEEP`] after its
//!   `at`; one with a bad signature, an `at` ahead, more than [`DAY_MAX`] marks from one day, or anything out of form is
//!   never kept. Heard lists are saved here, so a restart keeps them.
//! - **What a mark from elsewhere does:** only marks from **sealing arcades** count (arcades holding replicas on the
//!   ARCADE chain's registry, which costs real storage; node ids cost nothing). Content a sealing arcade marked goes
//!   to the front of the check queue and is covered as "marked" while it waits for this arcade's screener. When this
//!   arcade can't screen it (screening not working, over its day's budget, too big to send, the queue full), others'
//!   marks alone don't hide it: it is treated as any content not checked. A screener's "illegal" or "sensitive" then
//!   stands as always; its "ok" shows it, unless two or more sealing arcades marked it. A mark can only ever ask for a
//!   cover: never a refusal, never a removal. With screening off, only this arcade's own marks count.
//! - **The operator decides:** `screening.set {others_marks: false}` stops counting other arcades' marks at all;
//!   `screening.marks_ignore {arcade, on}` stops counting one arcade's; `verdict: "ok"` shows one item anyway (over
//!   other arcades' marks and a "sensitive" verdict, never over an "illegal" one). `screening.marks` lists them, this
//!   arcade's marks, and what was heard.
//! - **Never on a chain**, and nothing that pays reads it.

use crate::node::Node;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A record's most bytes (compact JSON, signature included): MARKS_MAX marks of about 80 bytes each.
pub const RECORD_MAX: usize = 16 * 1024;
/// Marks in one list, at most (the newest; older ones fall off).
pub const MARKS_MAX: usize = 150;
/// Marks made in one day (by their `at`) in one list, at most: a list with more is never kept.
pub const DAY_MAX: usize = 50;
/// A list is dropped this long after its `at` (one fresher replaces it every EVERY).
pub const KEEP: u64 = 7 * 86400;
/// A list whose `at` is further ahead than this is never kept.
pub const FUTURE: u64 = 600;
/// This arcade's list is sent again at least this often while it has marks.
const EVERY: u64 = 6 * 3600;
/// A change is sent at most this often (marks in between go together).
const CHANGE_GAP: u64 = 60;
/// Other arcades' lists kept, at most.
const HEARD_MAX: usize = 1024;
/// Arcades whose list was dropped for room, remembered (with that list's `at`) so an older list from one is never
/// taken again, at most.
const GONE_MAX: usize = 8 * HEARD_MAX;
/// One arcade's list is taken at most this often.
const ORIGIN_GAP: u64 = 30;
/// Per link: lists taken a window, whoever they are from.
const PER_LINK: usize = 600;
const LINK_WINDOW: u64 = 600;
/// Arcades whose marks are ignored, at most.
const IGNORE_MAX: usize = 1000;
/// Items the operator showed anyway ("ok"), at most.
const ALLOW_MAX: usize = 10_000;
/// Sealing arcades that must agree for a mark to outweigh a screener's "ok".
pub const STRONG: usize = 2;
/// How long the set of sealing arcades is reused before the registry is read again.
const SEALERS_FOR: Duration = Duration::from_secs(600);

const KEY: &[u8] = b"screenmarks";
const HEARD_KEY: &[u8] = b"screenmarks.heard";

fn now() -> u64 {
    arcade_app::now()
}

fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The sha256 (lowercase hex) content is marked by: of its bytes, as this arcade serves them.
pub fn sha_of(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// ---------------------------------------------------------------- the record

/// The unsigned record for `node`'s `marks` ((sha, at), any order) at `at`: newest first, at most MARKS_MAX.
pub fn record(node: &str, at: u64, marks: &BTreeMap<String, u64>) -> Value {
    let mut m: Vec<(&String, &u64)> = marks.iter().collect();
    m.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    m.truncate(MARKS_MAX);
    json!({"t": "sm", "v": 1, "node": node, "at": at, "marks": m.into_iter().map(|(s, t)| json!([s, t])).collect::<Vec<_>>()})
}

/// Whether a record as heard is one an arcade would have made: only its fields, each in its form, at most RECORD_MAX,
/// MARKS_MAX marks with no repeats, none after the record's own time, at most DAY_MAX from one day. Anything else is
/// dropped whole (a record passed on must stay as it was signed).
pub fn well_formed(r: &Value) -> Result<(), &'static str> {
    let o = r.as_object().ok_or("not an object")?;
    if serde_json::to_string(r).map(|s| s.len()).unwrap_or(usize::MAX) > RECORD_MAX {
        return Err("too big");
    }
    if r["t"] != "sm" || r["v"] != 1 {
        return Err("not a v1 record");
    }
    if o.keys().any(|k| !matches!(k.as_str(), "t" | "v" | "node" | "at" | "marks" | "sig")) {
        return Err("a field out of form");
    }
    let at = r["at"].as_u64().ok_or("no time")?;
    if !r["node"].as_str().is_some_and(|n| is_hex(n, 64)) || !r["sig"].as_str().is_some_and(|s| s.len() == 128 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("no node or signature");
    }
    let marks = r["marks"].as_array().ok_or("no marks")?;
    if marks.len() > MARKS_MAX {
        return Err("too many marks");
    }
    let mut seen = HashSet::new();
    let mut days: HashMap<u64, usize> = HashMap::new();
    for m in marks {
        let (Some(sha), Some(t)) = (m[0].as_str(), m[1].as_u64()) else { return Err("a mark out of form") };
        if m.as_array().map(|a| a.len()) != Some(2) || !is_hex(sha, 64) || t > at || !seen.insert(sha) {
            return Err("a mark out of form");
        }
        let d = days.entry(t / 86400).or_default();
        *d += 1;
        if *d > DAY_MAX {
            return Err("too many marks in one day");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- what this arcade heard

struct Entry {
    rec: Value,
    at: u64,
    got: u64,
    /// Known before this run (restored from disk, or a newer list from an arcade that was): kept before strangers.
    old: bool,
}

/// Every other arcade's newest list, and which of them marked each item.
#[derive(Default)]
pub struct Heard {
    recs: BTreeMap<String, Entry>,
    by_sha: HashMap<String, BTreeSet<String>>,
    /// node -> the `at` of its list that was dropped for room: an older or equal list from it is refused (no replay).
    gone: HashMap<String, u64>,
    links: HashMap<String, (u64, usize)>,
    changed: bool,
}

impl Heard {
    fn unindex(&mut self, node: &str) {
        if let Some(e) = self.recs.get(node) {
            for m in e.rec["marks"].as_array().into_iter().flatten() {
                let sha = m[0].as_str().unwrap_or("");
                if let Some(s) = self.by_sha.get_mut(sha) {
                    s.remove(node);
                    if s.is_empty() {
                        self.by_sha.remove(sha);
                    }
                }
            }
        }
    }

    fn insert(&mut self, node: String, rec: Value, at: u64, got: u64, old: bool) {
        let old = old || self.recs.get(&node).is_some_and(|e| e.old);
        self.unindex(&node);
        self.gone.remove(&node);
        for m in rec["marks"].as_array().into_iter().flatten() {
            if let Some(sha) = m[0].as_str() {
                self.by_sha.entry(sha.to_string()).or_default().insert(node.clone());
            }
        }
        self.recs.insert(node, Entry { rec, at, got, old });
        self.changed = true;
    }

    fn remove(&mut self, node: &str) {
        self.unindex(node);
        if self.recs.remove(node).is_some() {
            self.changed = true;
        }
    }

    /// Drop one arcade's list for room, remembering its `at` (GONE_MAX of them: past KEEP first, then the oldest).
    fn drop_for_room(&mut self, node: &str, now: u64) {
        let Some(at) = self.recs.get(node).map(|e| e.at) else { return };
        self.remove(node);
        self.gone.insert(node.to_string(), at);
        if self.gone.len() > GONE_MAX {
            self.gone.retain(|_, a| *a + KEEP >= now);
        }
        while self.gone.len() > GONE_MAX {
            let Some(k) = self.gone.iter().min_by_key(|(k, a)| (**a, (*k).clone())).map(|(k, _)| k.clone()) else { break };
            self.gone.remove(&k);
        }
    }

    /// A list heard from link `from` at `now`: Ok(true) when it was taken and is to be passed on (newer than what was
    /// here), Err with why it wasn't. `verify` checks the signature (the dearest step, so last). `sealing`: whether an
    /// arcade is a sealing arcade (its list is kept before others' when room runs out).
    pub fn take(&mut self, me: &str, from: &str, r: &Value, now: u64, verify: &dyn Fn(&Value) -> bool, sealing: &dyn Fn(&str) -> bool) -> Result<bool, &'static str> {
        well_formed(r)?;
        let node = r["node"].as_str().unwrap_or("").to_string();
        if node == me {
            return Err("our own");
        }
        let at = r["at"].as_u64().unwrap_or(0);
        if at > now + FUTURE {
            return Err("from the future");
        }
        if at + KEEP < now {
            return Err("too old");
        }
        if self.recs.get(&node).is_some_and(|e| at <= e.at) || self.gone.get(&node).is_some_and(|g| at <= *g) {
            return Err("not newer");
        }
        if self.recs.get(&node).is_some_and(|e| e.got + ORIGIN_GAP > now) {
            return Err("too soon after its last");
        }
        let l = self.links.entry(from.to_string()).or_insert((now, 0));
        if l.0 + LINK_WINDOW <= now {
            *l = (now, 0);
        }
        if l.1 >= PER_LINK {
            return Err("that link brought too many");
        }
        // Counted before the signature is checked: a link sending lists that don't verify spends its own limit.
        l.1 += 1;
        if !verify(r) {
            return Err("bad signature");
        }
        if self.links.len() > 4096 {
            self.links.retain(|_, (t, _)| t.saturating_add(LINK_WINDOW) > now);
        }
        if !self.recs.contains_key(&node) && self.recs.len() >= HEARD_MAX {
            self.expire(now);
            // Room: strangers' lists go first (heard longest ago first), then lists known before this run, sealing
            // arcades' last. A newcomer never pushes out a list kept before it ranks: then it isn't taken.
            let mine = (sealing(&node), false);
            while self.recs.len() >= HEARD_MAX {
                let Some((k, rank)) = self.recs.iter().map(|(k, e)| (k, (sealing(k), e.old), e.got)).min_by_key(|(k, r, got)| (*r, *got, (*k).clone())).map(|(k, r, _)| (k.clone(), r)) else { break };
                if rank > mine {
                    return Err("no room");
                }
                self.drop_for_room(&k, now);
            }
        }
        self.insert(node, r.clone(), at, now, false);
        Ok(true)
    }

    /// Drop what is past KEEP.
    pub fn expire(&mut self, now: u64) {
        let old: Vec<String> = self.recs.iter().filter(|(_, e)| e.at + KEEP < now).map(|(k, _)| k.clone()).collect();
        for k in old {
            self.remove(&k);
        }
        let n = self.gone.len();
        self.gone.retain(|_, a| *a + KEEP >= now);
        if self.gone.len() != n {
            self.changed = true;
        }
    }

    /// The arcades whose standing lists mark `sha`.
    pub fn marked_by(&self, sha: &str) -> Vec<String> {
        self.by_sha.get(sha).map(|s| s.iter().cloned().collect()).unwrap_or_default()
    }

    fn arcades(&self) -> usize {
        self.recs.values().filter(|e| e.rec["marks"].as_array().is_some_and(|m| !m.is_empty())).count()
    }

    fn items(&self) -> usize {
        self.by_sha.len()
    }
}

fn heard() -> std::sync::MutexGuard<'static, Heard> {
    static H: OnceLock<Mutex<Heard>> = OnceLock::new();
    H.get_or_init(Default::default).lock().unwrap()
}

// ---------------------------------------------------------------- this arcade's own marks

#[derive(Default)]
struct Own {
    /// sha -> when it was marked: every mark, all covered here (DAY_MAX a day keeps it small). The list told to the
    /// mesh is the newest MARKS_MAX of these (`record`).
    marks: BTreeMap<String, u64>,
    /// Shown here whatever other arcades marked.
    allow: BTreeSet<String>,
    /// Arcades whose marks don't count here.
    ignore: BTreeSet<String>,
    /// What this arcade last sent (signed), and whether a change waits to go.
    sent: Option<Value>,
    dirty: bool,
}

impl Own {
    /// The operator's word `to` on `sha` at `t`. Checked whole before anything changes: a refused word leaves it as it
    /// was. Every mark covers here however many there are; only the list told to the mesh is the newest MARKS_MAX.
    fn apply(&mut self, sha: &str, to: &str, t: u64) -> Result<(), String> {
        match to {
            "sensitive" => {
                let day = t / 86400;
                if !self.marks.contains_key(sha) && self.marks.values().filter(|m| **m / 86400 == day).count() >= DAY_MAX {
                    return Err(format!("{DAY_MAX} marks today already: other arcades take no more from one arcade in a day"));
                }
                self.allow.remove(sha);
                self.marks.entry(sha.to_string()).or_insert(t);
            }
            "ok" => {
                if !self.allow.contains(sha) && self.allow.len() >= ALLOW_MAX {
                    return Err(format!("{ALLOW_MAX} items shown anyway already: forget some first"));
                }
                self.marks.remove(sha);
                self.allow.insert(sha.to_string());
            }
            "" | "none" | "forget" => {
                self.marks.remove(sha);
                self.allow.remove(sha);
            }
            _ => return Err("verdict: sensitive, ok or \"\"".into()),
        }
        Ok(())
    }
}

fn own() -> std::sync::MutexGuard<'static, Own> {
    static O: OnceLock<Mutex<Own>> = OnceLock::new();
    O.get_or_init(Default::default).lock().unwrap()
}

fn save(node: &Node) {
    let o = own();
    let v = json!({"marks": o.marks, "allow": o.allow, "ignore": o.ignore, "sent": o.sent});
    drop(o);
    let _ = node.app.store.write(|w| w.put(arcade_app::META, KEY, v.to_string().as_bytes()));
}

fn save_heard(node: &Node) {
    let mut h = heard();
    if !h.changed {
        return;
    }
    h.changed = false;
    let v: Vec<&Value> = h.recs.values().map(|e| &e.rec).collect();
    let body = serde_json::to_vec(&json!({"recs": v, "gone": h.gone})).unwrap_or_default();
    drop(h);
    let _ = node.app.store.write(|w| w.put(arcade_app::META, HEARD_KEY, &body));
}

/// At start: this arcade's marks, its allowed items and ignored arcades, and the lists it had heard (checked again).
pub fn load(node: &Node) {
    let read = |k: &[u8]| node.app.store.read(|r| r.get(arcade_app::META, k)).ok().flatten().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let v = read(KEY).unwrap_or(Value::Null);
    {
        let mut o = own();
        o.marks = v["marks"].as_object().into_iter().flatten().filter(|(k, _)| is_hex(k, 64)).filter_map(|(k, t)| Some((k.clone(), t.as_u64()?))).collect();
        o.allow = v["allow"].as_array().into_iter().flatten().filter_map(|s| s.as_str().filter(|s| is_hex(s, 64)).map(String::from)).collect();
        o.ignore = v["ignore"].as_array().into_iter().flatten().filter_map(|s| s.as_str().filter(|s| is_hex(s, 64)).map(String::from)).collect();
        o.sent = v.get("sent").filter(|s| s.is_object()).cloned();
    }
    let me = node.id_hex();
    let t = now();
    let mut h = heard();
    // {"recs": [...], "gone": {node: at}} (a bare array of lists before).
    let saved = read(HEARD_KEY).unwrap_or(Value::Null);
    let recs = saved.as_array().or_else(|| saved["recs"].as_array()).cloned().unwrap_or_default();
    for r in recs.into_iter().take(HEARD_MAX) {
        let node_id = r["node"].as_str().unwrap_or("").to_string();
        let at = r["at"].as_u64().unwrap_or(0);
        if well_formed(&r).is_ok() && node_id != me && at + KEEP >= t && at <= t + FUTURE && arcade_mesh::canon::verify_json(&r, &["sig"], "node", b"") {
            h.insert(node_id, r, at, 0, true);
        }
    }
    for (n, a) in saved["gone"].as_object().into_iter().flatten() {
        if let Some(a) = a.as_u64().filter(|a| a + KEEP >= t && is_hex(n, 64) && !h.recs.contains_key(n)) {
            if h.gone.len() < GONE_MAX {
                h.gone.insert(n.clone(), a);
            }
        }
    }
    h.changed = false;
}

/// Whether this arcade has marked or allowed anything (the gate skips the hashing while screening is off otherwise).
pub fn has_own() -> bool {
    let o = own();
    !o.marks.is_empty() || !o.allow.is_empty()
}

/// The operator's own word on `sha`: Some(true) marked sensitive, Some(false) shown anyway, None neither.
pub fn own_word(sha: &str) -> Option<bool> {
    let o = own();
    if o.marks.contains_key(sha) {
        Some(true)
    } else if o.allow.contains(sha) {
        Some(false)
    } else {
        None
    }
}

/// What other arcades said of one item (ignored ones left out): how many marked it, how many of those are sealing
/// arcades (only their marks cover anything here: node ids cost nothing, replicas on the registry do), and whether
/// STRONG or more of them are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Others {
    pub n: usize,
    pub sealing: usize,
    pub strong: bool,
}

pub fn others(sha: &str) -> Others {
    let by = heard().marked_by(sha);
    if by.is_empty() {
        return Others::default();
    }
    let by: Vec<String> = {
        let o = own();
        by.into_iter().filter(|n| !o.ignore.contains(n)).collect()
    };
    if by.is_empty() {
        return Others::default();
    }
    let s = sealers();
    let sealing = by.iter().filter(|n| s.contains(*n)).count();
    Others { n: by.len(), sealing, strong: sealing >= STRONG }
}

/// Arcades holding replicas on the ARCADE chain's registry (node ids, hex), read again every SEALERS_FOR. Shared, not
/// copied; the registry is read outside the lock (while one caller reads it, the others keep the last set).
fn sealers() -> Arc<HashSet<String>> {
    type Cached = Option<(Instant, Arc<HashSet<String>>)>;
    static S: OnceLock<Mutex<Cached>> = OnceLock::new();
    let lock = || S.get_or_init(Default::default).lock().unwrap();
    {
        let mut c = lock();
        if let Some((t, s)) = c.as_mut() {
            if t.elapsed() < SEALERS_FOR {
                return s.clone();
            }
            // Stale: this caller reads the registry again; the rest keep the last set meanwhile.
            *t = Instant::now();
        }
    }
    let s: Arc<HashSet<String>> = Arc::new(crate::arcsvc::with_chain(|_, chain| chain.storage().all_replicas().into_iter().map(|(_, _, owner, _)| hex::encode(owner)).collect()).unwrap_or_default());
    *lock() = Some((Instant::now(), s.clone()));
    s
}

// ---------------------------------------------------------------- sending

fn sign(node: &Node, mut r: Value) -> Value {
    arcade_mesh::canon::sign_json(&node.identity, &mut r, &["sig"], b"");
    r
}

/// Sign this arcade's list as it stands, keep it as sent, and give it to every link (passed on from there).
fn send(node: &Node) {
    let r = {
        let o = own();
        record(&node.id_hex(), now(), &o.marks)
    };
    let r = sign(node, r);
    {
        let mut o = own();
        o.sent = Some(r.clone());
        o.dirty = false;
    }
    node.mesh_outbox.lock().unwrap().push(r);
    save(node);
}

/// The frame a new link gets: this arcade's list, while it stands (an empty one too, for KEEP: it unmarks).
pub fn link_frame() -> Option<Value> {
    let s = own().sent.clone()?;
    (s["at"].as_u64().unwrap_or(0) + KEEP >= now()).then_some(s)
}

/// An "sm" frame from link `from`.
pub fn on_frame(node: &Node, from: &str, h: &Value) {
    let sealing = sealers();
    let took = heard().take(&node.id_hex(), from, h, now(), &|r| arcade_mesh::canon::verify_json(r, &["sig"], "node", b""), &|n| sealing.contains(n));
    if took == Ok(true) {
        node.mesh_outbox.lock().unwrap().push_from(h.clone(), Some(from));
    }
}

/// Background: send a change (at most every CHANGE_GAP), the list again every EVERY while it has marks or unmarked
/// lately, drop old lists, and save what was heard.
pub fn run(node: std::sync::Arc<Node>) {
    loop {
        std::thread::sleep(Duration::from_secs(30));
        let t = now();
        heard().expire(t);
        save_heard(&node);
        let (dirty, sent_at, has) = {
            let o = own();
            (o.dirty, o.sent.as_ref().and_then(|s| s["at"].as_u64()), !o.marks.is_empty())
        };
        let sent_at = sent_at.unwrap_or(0);
        let due_change = dirty && sent_at + CHANGE_GAP <= t;
        // An empty list goes out again for a KEEP after the last unmark, so every arcade drops the old marks.
        let due_again = sent_at > 0 && sent_at + EVERY <= t && (has || sent_at + KEEP > t);
        if due_change || due_again {
            send(&node);
        }
    }
}

// ---------------------------------------------------------------- commands

/// The content an arcade path names, as this arcade serves it: "/ord/<chain>/<id>" or "/app/<chain>/<id>" (a full
/// URL of this arcade works too).
fn bytes_at(node: &Node, path: &str) -> Result<Vec<u8>, String> {
    let p = path.trim();
    let p = p.find("://").map(|i| &p[i + 3..]).and_then(|r| r.find('/').map(|j| &r[j..])).unwrap_or(p);
    let p = p.split(['?', '#']).next().unwrap_or("");
    let (kind, rest) = if let Some(r) = p.strip_prefix("/ord/") {
        ("ord", r)
    } else if let Some(r) = p.strip_prefix("/app/") {
        ("app", r)
    } else {
        return Err("path: /ord/<chain>/<id> or /app/<chain>/<id>".into());
    };
    let (chain, id) = rest.split_once('/').ok_or("path: /ord/<chain>/<id> or /app/<chain>/<id>")?;
    let cp = crate::chains::find(chain).ok_or("unknown chain")?;
    if kind == "ord" {
        arcade_ledger::ord::content(&node.chain, cp, id).map(|(_, b)| b).map_err(|e| e.to_string())
    } else {
        crate::pagechain::content(node, cp, id).map(|c| c.2.clone())
    }
}

/// `screening.mark {path | sha, verdict}`: "sensitive" marks it (and tells the mesh), "ok" shows it here anyway, "" forgets.
pub fn mark(node: &Node, req: &Value) -> Result<Value, String> {
    let sha = match (req["sha"].as_str(), req["path"].as_str()) {
        (Some(s), _) if !s.is_empty() => {
            let s = s.trim().to_ascii_lowercase();
            if !is_hex(&s, 64) {
                return Err("sha: the content's sha256, 64 hex characters".into());
            }
            s
        }
        (_, Some(p)) if !p.is_empty() => sha_of(&bytes_at(node, p)?),
        _ => return Err("path (/ord/<chain>/<id> or /app/<chain>/<id>) or sha required".into()),
    };
    let to = req["verdict"].as_str().unwrap_or("sensitive");
    let (was, tell) = {
        let mut o = own();
        let was = if o.marks.contains_key(&sha) { "sensitive" } else if o.allow.contains(&sha) { "ok" } else { "" };
        o.apply(&sha, to, now())?;
        let tell = (was == "sensitive") != (to == "sensitive");
        if tell {
            o.dirty = true;
        }
        (was, tell)
    };
    save(node);
    if tell && own().sent.as_ref().and_then(|s| s["at"].as_u64()).unwrap_or(0) + CHANGE_GAP <= now() {
        send(node);
    }
    let _ = node.app.event("screening", &match to {
        "sensitive" => format!("marked {}… as sensitive (other arcades are told)", &sha[..12]),
        "ok" => format!("{}… is shown here whatever other arcades marked", &sha[..12]),
        _ => format!("forgot this arcade's word on {}…", &sha[..12]),
    });
    let ot = others(&sha);
    Ok(json!({"sha": sha, "was": was, "now": if matches!(to, "sensitive" | "ok") { to } else { "" }, "told": tell, "others": ot.n, "others_sealing": ot.sealing, "others_strong": ot.strong}))
}

/// `screening.marks_ignore {arcade, on}`: stop (on: true) or start again counting one arcade's marks.
pub fn ignore(node: &Node, req: &Value) -> Result<Value, String> {
    let a = req["arcade"].as_str().unwrap_or("").trim().to_ascii_lowercase();
    if !is_hex(&a, 64) {
        return Err("arcade: a node id (64 hex characters)".into());
    }
    let on = req["on"] != false;
    {
        let mut o = own();
        if on {
            if !o.ignore.contains(&a) && o.ignore.len() >= IGNORE_MAX {
                return Err(format!("{IGNORE_MAX} arcades ignored already"));
            }
            o.ignore.insert(a.clone());
        } else {
            o.ignore.remove(&a);
        }
    }
    save(node);
    Ok(json!({"arcade": a, "ignored": on}))
}

/// `screening.marks {sha? | path?}`: this arcade's marks and items shown anyway, the arcades ignored, and what was heard;
/// with sha (or the path of the content), who marked that item.
pub fn list(node: &Node, req: &Value) -> Result<Value, String> {
    let asked = match (req["sha"].as_str().filter(|s| !s.is_empty()), req["path"].as_str().filter(|p| !p.is_empty())) {
        (Some(s), _) => Some(s.trim().to_ascii_lowercase()).filter(|s| is_hex(s, 64)).ok_or("sha: the content's sha256, 64 hex characters")?.into(),
        (_, Some(p)) => Some(sha_of(&bytes_at(node, p)?)),
        _ => None,
    };
    let o = own();
    let mut marks: Vec<(&String, &u64)> = o.marks.iter().collect();
    marks.sort_by(|a, b| b.1.cmp(a.1));
    let marks: Vec<Value> = marks.into_iter().map(|(s, t)| json!({"sha": s, "at": t})).collect();
    let allow: Vec<String> = o.allow.iter().cloned().collect();
    let ignore: Vec<Value> = o.ignore.iter().map(|n| json!({"arcade": n, "tag": crate::meshview::tag_of(n)})).collect();
    let sent_at = o.sent.as_ref().and_then(|s| s["at"].as_u64());
    let waiting = o.dirty;
    let day = now() / 86400;
    let today = o.marks.values().filter(|t| **t / 86400 == day).count();
    drop(o);
    let h = heard();
    let (arcades, items) = (h.arcades(), h.items());
    let item = asked.map(|s| {
        let by = h.marked_by(&s);
        (s, by)
    });
    drop(h);
    let item = item.map(|(s, by)| {
        let sealing = sealers();
        let ot = others(&s);
        json!({
            "sha": s, "own": own_word(&s).map(|w| if w { "sensitive" } else { "ok" }),
            "marked_by": by.iter().map(|n| json!({"arcade": n, "tag": crate::meshview::tag_of(n), "sealing": sealing.contains(n), "ignored": own().ignore.contains(n)})).collect::<Vec<_>>(),
            "counted": ot.n, "sealing": ot.sealing, "strong": ot.strong,
        })
    });
    Ok(json!({
        "marks": marks, "today": today, "day_max": DAY_MAX, "marks_max": MARKS_MAX,
        "allow": allow, "ignore": ignore,
        "sent_at": sent_at, "waiting": waiting,
        "heard": {"arcades": arcades, "items": items},
        "item": item,
        "count_others": crate::screening::others_marks_on(),
        "rules": "Only sealing arcades' marks (replicas on the ARCADE registry) count here, and only while this arcade can screen it: such an item is covered while it waits for this arcade's screener, then the screener's verdict stands; its \"ok\" shows it, unless 2 or more sealing arcades marked it. When this arcade can't screen it, other arcades' marks alone don't hide it. Marks never refuse or remove anything.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn signed(k: &SigningKey, at: u64, marks: &[(&str, u64)]) -> Value {
        let m: BTreeMap<String, u64> = marks.iter().map(|(s, t)| (s.to_string(), *t)).collect();
        let mut r = record(&hex::encode(k.verifying_key().to_bytes()), at, &m);
        arcade_mesh::canon::sign_json(k, &mut r, &["sig"], b"");
        r
    }

    fn verify(r: &Value) -> bool {
        arcade_mesh::canon::verify_json(r, &["sig"], "node", b"")
    }

    #[test]
    fn lists_are_checked_taken_newest_first_and_indexed() {
        let a = sha_of(b"picture a");
        let b = sha_of(b"picture b");
        let t = 1_800_000_000;
        let me = "0".repeat(64);
        let mut h = Heard::default();
        let r1 = signed(&key(1), t, &[(&a, t - 10), (&b, t - 5)]);
        assert!(well_formed(&r1).is_ok());
        assert_eq!(r1["marks"][0][0], json!(b), "newest first");
        assert_eq!(h.take(&me, "link", &r1, t, &verify, &|_| false), Ok(true));
        assert_eq!(h.marked_by(&a).len(), 1);
        // The same list again, or an older one: not taken (and not passed on).
        assert_eq!(h.take(&me, "link", &r1, t + 100, &verify, &|_| false), Err("not newer"));
        // A newer list without `a` unmarks it.
        let r2 = signed(&key(1), t + 100, &[(&b, t - 5)]);
        assert_eq!(h.take(&me, "link", &r2, t + 100, &verify, &|_| false), Ok(true));
        assert!(h.marked_by(&a).is_empty());
        assert_eq!(h.marked_by(&b).len(), 1);
        // Tampered with after signing: refused.
        let mut bad = signed(&key(2), t, &[(&a, t)]);
        bad["marks"][0][0] = json!(b);
        assert_eq!(h.take(&me, "link", &bad, t, &verify, &|_| false), Err("bad signature"));
        // Our own, the future, too old.
        let mine = signed(&key(3), t, &[(&a, t)]);
        assert_eq!(h.take(&hex::encode(key(3).verifying_key().to_bytes()), "link", &mine, t, &verify, &|_| false), Err("our own"));
        assert_eq!(h.take(&me, "link", &signed(&key(4), t + FUTURE + 1, &[]), t, &verify, &|_| false), Err("from the future"));
        assert_eq!(h.take(&me, "link", &signed(&key(4), t - KEEP - 1, &[]), t, &verify, &|_| false), Err("too old"));
        // Dropped once past KEEP.
        h.expire(t + 100 + KEEP + 1);
        assert!(h.marked_by(&b).is_empty());
    }

    #[test]
    fn out_of_form_lists_are_never_kept() {
        let t = 1_800_000_000;
        let k = key(5);
        // More than DAY_MAX marks from one day.
        let many: Vec<String> = (0..DAY_MAX + 1).map(|i| sha_of(format!("x{i}").as_bytes())).collect();
        let m: BTreeMap<String, u64> = many.iter().map(|s| (s.clone(), t)).collect();
        let mut r = record(&hex::encode(k.verifying_key().to_bytes()), t, &m);
        arcade_mesh::canon::sign_json(&k, &mut r, &["sig"], b"");
        assert_eq!(well_formed(&r), Err("too many marks in one day"));
        // A mark after the list's own time, a repeated mark, a stray field, a short hash.
        let a = sha_of(b"a");
        for r in [
            signed(&k, t, &[(&a, t + 1)]),
            {
                let mut r = signed(&k, t, &[(&a, t)]);
                r["marks"] = json!([[a, t], [a, t]]);
                r
            },
            {
                let mut r = signed(&k, t, &[]);
                r["why"] = json!("x");
                r
            },
            {
                let mut r = signed(&k, t, &[]);
                r["marks"] = json!([["abc", t]]);
                r
            },
        ] {
            assert!(well_formed(&r).is_err(), "{r}");
        }
        // The list keeps the newest MARKS_MAX.
        let lots: BTreeMap<String, u64> = (0..MARKS_MAX as u64 + 20).map(|i| (sha_of(format!("y{i}").as_bytes()), t - 86400 * 10 + i * 3600)).collect();
        let r = record(&"a".repeat(64), t, &lots);
        assert_eq!(r["marks"].as_array().unwrap().len(), MARKS_MAX);
        assert_eq!(r["marks"][0][1], json!(t - 86400 * 10 + (MARKS_MAX as u64 + 19) * 3600));
    }

    #[test]
    fn a_link_brings_so_many_lists_a_window() {
        let t = 1_800_000_000;
        let me = "0".repeat(64);
        let mut h = Heard::default();
        let mut taken = 0;
        for i in 0..PER_LINK + 5 {
            let mut seed = [0u8; 32];
            seed[..8].copy_from_slice(&(i as u64 + 1000).to_le_bytes());
            let k = SigningKey::from_bytes(&seed);
            if h.take(&me, "busy link", &signed(&k, t, &[]), t, &verify, &|_| false).is_ok() {
                taken += 1;
            }
        }
        assert_eq!(taken, PER_LINK);
        assert_eq!(h.take(&me, "another link", &signed(&key(9), t, &[]), t, &verify, &|_| false), Ok(true));
    }

    #[test]
    fn own_marks_keep_covering_past_the_told_list() {
        let t0 = 1_800_000_000 - 1_800_000_000 % 86400;
        let mut o = Own::default();
        // Over many days (DAY_MAX a day), far more marks than one list carries.
        let n = MARKS_MAX + 30;
        let shas: Vec<String> = (0..n).map(|i| sha_of(format!("m{i}").as_bytes())).collect();
        for (i, s) in shas.iter().enumerate() {
            o.apply(s, "sensitive", t0 + (i / 10) as u64 * 86400 + i as u64).unwrap();
        }
        assert_eq!(o.marks.len(), n, "none dropped here");
        assert!(shas.iter().all(|s| o.marks.contains_key(s)), "the oldest still covers");
        // The list told to the mesh is the newest MARKS_MAX.
        let r = record(&"a".repeat(64), t0 + 30 * 86400, &o.marks);
        let told: Vec<&str> = r["marks"].as_array().unwrap().iter().map(|m| m[0].as_str().unwrap()).collect();
        assert_eq!(told.len(), MARKS_MAX);
        assert!(told.contains(&shas[n - 1].as_str()) && !told.contains(&shas[0].as_str()));
        assert!(well_formed(&{
            let mut r = r.clone();
            r["sig"] = json!("0".repeat(128));
            r
        }).is_ok());
    }

    #[test]
    fn a_refused_mark_changes_nothing() {
        let t = 1_800_000_000 - 1_800_000_000 % 86400;
        let mut o = Own::default();
        for i in 0..DAY_MAX {
            o.apply(&sha_of(format!("d{i}").as_bytes()), "sensitive", t + i as u64).unwrap();
        }
        let x = sha_of(b"shown anyway");
        o.apply(&x, "ok", t).unwrap();
        // Over today's limit: refused, and x stays shown anyway.
        assert!(o.apply(&x, "sensitive", t + 100).is_err());
        assert!(o.allow.contains(&x) && !o.marks.contains_key(&x) && o.marks.len() == DAY_MAX);
        // Too many shown anyway: refused, and a mark stays a mark.
        let mut o = Own::default();
        let y = sha_of(b"marked");
        o.apply(&y, "sensitive", t).unwrap();
        o.allow = (0..ALLOW_MAX).map(|i| sha_of(format!("a{i}").as_bytes())).collect();
        assert!(o.apply(&y, "ok", t).is_err());
        assert!(o.marks.contains_key(&y) && !o.allow.contains(&y));
        assert!(o.apply(&y, "maybe", t).is_err());
        assert!(o.marks.contains_key(&y));
    }

    fn nth_key(i: u64) -> SigningKey {
        let mut seed = [7u8; 32];
        seed[..8].copy_from_slice(&i.to_le_bytes());
        SigningKey::from_bytes(&seed)
    }

    fn id_of(k: &SigningKey) -> String {
        hex::encode(k.verifying_key().to_bytes())
    }

    #[test]
    fn a_flood_keeps_known_lists_and_no_list_is_replayed() {
        let t = 1_800_000_000;
        let me = "0".repeat(64);
        let mut h = Heard::default();
        let x = sha_of(b"marked by a known arcade");
        // Lists restored at start (as load does): known before this run.
        for i in 0..HEARD_MAX as u64 {
            let k = nth_key(i);
            let r = signed(&k, t - 100, &[]);
            h.insert(id_of(&k), r, t - 100, 0, true);
        }
        let known = nth_key(0);
        let known_list = signed(&known, t - 50, &[(&x, t - 60)]);
        assert_eq!(h.take(&me, "l0", &known_list, t, &verify, &|_| false), Ok(true));
        assert_eq!(h.recs.len(), HEARD_MAX);
        let sealer = nth_key(5000);
        let sealer_id = id_of(&sealer);
        let is_sealer = |n: &str| n == sealer_id;
        // A flood of fresh strangers right after the restart: none of the known lists is pushed out.
        for i in 0..50u64 {
            let k = nth_key(10_000 + i);
            assert_eq!(h.take(&me, &format!("flood{i}"), &signed(&k, t, &[]), t + 1, &verify, &is_sealer), Err("no room"));
        }
        assert_eq!(h.marked_by(&x), vec![id_of(&known)], "the known arcade's mark stands");
        // A sealing arcade outranks a stranger known before this run: one of those makes room.
        assert_eq!(h.take(&me, "ls", &signed(&sealer, t, &[(&x, t)]), t + 2, &verify, &is_sealer), Ok(true));
        assert_eq!(h.recs.len(), HEARD_MAX);
        assert!(h.recs.contains_key(&sealer_id));

        // Room among strangers heard this run: the one heard longest ago goes, and can't come back with an old list.
        let mut h = Heard::default();
        let a = nth_key(1);
        let a_new = signed(&a, t + 10, &[(&x, t + 5)]);
        assert_eq!(h.take(&me, "la", &signed(&a, t, &[(&x, t)]), t, &verify, &|_| false), Ok(true));
        assert_eq!(h.take(&me, "la", &a_new, t + 40, &verify, &|_| false), Ok(true));
        for i in 0..HEARD_MAX as u64 - 1 {
            let k = nth_key(20_000 + i);
            assert_eq!(h.take(&me, &format!("s{}", i / 500), &signed(&k, t + 50, &[]), t + 50 + i, &verify, &|_| false), Ok(true));
        }
        let b = nth_key(2);
        assert_eq!(h.take(&me, "lb", &signed(&b, t + 60, &[]), t + 5000, &verify, &|_| false), Ok(true));
        assert!(!h.recs.contains_key(&id_of(&a)), "a was heard longest ago");
        assert!(h.marked_by(&x).is_empty());
        // Its older list (still within KEEP) again, or the very same one: refused, even though its list is gone.
        assert_eq!(h.take(&me, "replayer", &signed(&a, t, &[(&x, t)]), t + 6000, &verify, &|_| false), Err("not newer"));
        assert_eq!(h.take(&me, "replayer", &a_new, t + 6000, &verify, &|_| false), Err("not newer"));
        // A newer list from it is taken (when there is room for it).
        assert_eq!(h.take(&me, "la", &signed(&a, t + 7000, &[(&x, t + 7000)]), t + 7000, &verify, &|_| false), Ok(true));
        assert!(!h.gone.contains_key(&id_of(&a)));
    }

    #[test]
    fn bad_signatures_count_toward_the_link_limit() {
        let t = 1_800_000_000;
        let me = "0".repeat(64);
        let mut h = Heard::default();
        for i in 0..PER_LINK {
            let mut seed = [0u8; 32];
            seed[..8].copy_from_slice(&(i as u64 + 5000).to_le_bytes());
            let mut bad = signed(&SigningKey::from_bytes(&seed), t, &[(&sha_of(b"a"), t)]);
            bad["marks"][0][0] = json!(sha_of(b"b"));
            assert_eq!(h.take(&me, "noisy link", &bad, t, &verify, &|_| false), Err("bad signature"));
        }
        // The link spent its window on lists that didn't verify: a good one waits for the next window.
        assert_eq!(h.take(&me, "noisy link", &signed(&key(9), t, &[]), t, &verify, &|_| false), Err("that link brought too many"));
        assert_eq!(h.take(&me, "noisy link", &signed(&key(9), t, &[]), t + LINK_WINDOW, &verify, &|_| false), Ok(true));
    }
}
