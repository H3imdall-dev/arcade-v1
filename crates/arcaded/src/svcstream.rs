//! Streams over the mesh service channel (docs/SVC.md "Streams"): a long-lived two-way byte stream between a program
//! on this computer and a service's helper at an arcade (this one too), for as long as both keep it (a terminal, a
//! tunnel). `svc.ask` is one request and its answers within 20 minutes; a stream has no time limit.
//!
//! - **Asker.** `svc.open {to, service, body}` on the API socket; once the helper accepted, that connection is the
//!   stream: `{"data": "<base64>"}` lines both ways, `{"close": {...}}` at the end (`open_socket`).
//! - **Helper.** Over its `svc.attach` connection: `{"open": {id, from, who, tag, body}}` in, `{"accept": {id}}` or
//!   `{"refuse": {id, why}}` out, then `{"data": {id, b64}}` both ways, `{"took": {id, n}}` in as the far end takes
//!   bytes, and `{"close": {id, why?}}` (`helper_line`).
//! - **Wire.** Frames `{"t": "sv"}` with ops `o` (open, the zlib JSON `{service, body, grant}` as the blob), `oa`/`or`
//!   (accepted/refused), `d` (a data piece, by `seq`), `c` (close, at the `seq` after the last piece), `dk` (bytes
//!   taken so far) and `k` (keepalive). `id` is the opener's stream id and `up` says the opener sent it.
//!   Arcades without streams ignore the ops: an open then hears nothing and fails cleanly.
//! - **Flow.** At most `WINDOW` bytes unacknowledged per direction; the receiver acknowledges what its local end
//!   took (written to its socket), every `ACK_EVERY` bytes. Arcaded holds at most `HOLD` bytes waiting to go per
//!   stream; a writer past that waits.
//! - **Life.** A keepalive every `KEEP`; nothing from the other side for `QUIET` closes the stream. Streams of an
//!   arcade close when the last link to it goes, a helper's when it detaches.

use crate::node::Node;
use arcade_mesh::link::Frame;
use base64::Engine;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Data pieces on the wire.
const PIECE: usize = 48 * 1024;
/// Bytes sent and not yet acknowledged, per direction per stream, at most.
const WINDOW: u64 = 1 << 20;
/// The receiver acknowledges after this many bytes its local end took.
const ACK_EVERY: u64 = 256 * 1024;
/// Bytes waiting to go, per stream, before the local writer waits.
const HOLD: usize = 1 << 20;
/// The most bytes in one data line from a local end.
const MAX_LINE: usize = 1 << 20;
/// A keepalive this often; a stream that heard nothing for QUIET is closed.
const KEEP: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_secs(90);
/// An open that heard nothing from the far arcade in this long: it doesn't take streams.
const OPEN_WAIT: Duration = Duration::from_secs(25);
/// How long a helper has to accept or refuse an open.
const ANSWER_WAIT: Duration = Duration::from_secs(60);
/// Streams open at once, per arcade (either way) and in all.
const PER_PEER: usize = 64;
const TOTAL: usize = 256;
/// Pieces held for a later place in the order, at most.
const AHEAD_MAX: usize = 4096;
/// The open request (zlib JSON) at most: one frame.
const MAX_OPEN: usize = PIECE;

fn b64() -> &'static base64::engine::GeneralPurpose {
    &base64::engine::general_purpose::STANDARD
}

/// The length of the bytes a base64 text holds.
pub fn b64_len(s: &str) -> u64 {
    let pad = s.bytes().rev().take_while(|&b| b == b'=').count();
    ((s.len() / 4 * 3).saturating_sub(pad)) as u64
}

fn why_cut(s: &str) -> String {
    s.chars().take(300).collect()
}

// ---------------------------------------------------------------- wire frames

#[derive(Debug, Clone, PartialEq)]
enum W {
    Open { id: u64, req: Vec<u8> },
    Accepted { id: u64 },
    Refused { id: u64, why: String },
    Data { id: u64, up: bool, seq: u64, bytes: Vec<u8> },
    Close { id: u64, up: bool, seq: u64, why: String },
    Ack { id: u64, up: bool, n: u64 },
    Keep { id: u64, up: bool },
}

/// The ops a stream uses (svclane lets them ride its lanes).
pub const OPS: [&str; 7] = ["o", "oa", "or", "d", "c", "dk", "k"];

fn enc(w: &W) -> Frame {
    let (head, blob) = match w {
        W::Open { id, req } => (json!({"op": "o", "id": id}), req.clone()),
        W::Accepted { id } => (json!({"op": "oa", "id": id}), Vec::new()),
        W::Refused { id, why } => (json!({"op": "or", "id": id, "why": why}), Vec::new()),
        W::Data { id, up, seq, bytes } => (json!({"op": "d", "id": id, "up": up, "seq": seq}), bytes.clone()),
        W::Close { id, up, seq, why } => (json!({"op": "c", "id": id, "up": up, "seq": seq, "why": why}), Vec::new()),
        W::Ack { id, up, n } => (json!({"op": "dk", "id": id, "up": up, "n": n}), Vec::new()),
        W::Keep { id, up } => (json!({"op": "k", "id": id, "up": up}), Vec::new()),
    };
    let mut f = Frame::new(head);
    f.head["t"] = json!("sv");
    f.blob = blob;
    f
}

fn dec(f: &Frame) -> Option<W> {
    let h = &f.head;
    if f.kind() != "sv" {
        return None;
    }
    let id = h["id"].as_u64()?;
    let up = h["up"] == true;
    let why = || why_cut(h["why"].as_str().unwrap_or(""));
    Some(match h["op"].as_str()? {
        "o" => W::Open { id, req: f.blob.clone() },
        "oa" => W::Accepted { id },
        "or" => W::Refused { id, why: why() },
        "d" => W::Data { id, up, seq: h["seq"].as_u64()?, bytes: f.blob.clone() },
        "c" => W::Close { id, up, seq: h["seq"].as_u64()?, why: why() },
        "dk" => W::Ack { id, up, n: h["n"].as_u64()? },
        "k" => W::Keep { id, up },
        _ => return None,
    })
}

// ---------------------------------------------------------------- flow control and liveness

/// One stream's byte counts, both ways.
#[derive(Default, Debug, Clone)]
struct Flow {
    /// Sent, and acknowledged by the far end.
    sent: u64,
    acked: u64,
    /// Received; taken by our local end; acknowledged to the far end.
    rcvd: u64,
    got: u64,
    told: u64,
}

impl Flow {
    /// Bytes that may go now.
    fn room(&self) -> u64 {
        WINDOW.saturating_sub(self.sent - self.acked)
    }
    fn on_ack(&mut self, n: u64) {
        if n <= self.sent {
            self.acked = self.acked.max(n);
        }
    }
    /// A piece came: false when the far end sent past its window.
    fn on_recv(&mut self, len: u64) -> bool {
        self.rcvd += len;
        self.rcvd - self.told <= WINDOW
    }
    /// Our local end took `n` bytes: the count to acknowledge, when one is due.
    fn on_taken(&mut self, n: u64) -> Option<u64> {
        self.got = (self.got + n).min(self.rcvd);
        (self.got - self.told >= ACK_EVERY).then(|| {
            self.told = self.got;
            self.got
        })
    }
}

#[derive(Debug, PartialEq)]
enum Tick {
    Idle,
    Keep,
    Dead,
}

/// What a live stream does now: nothing, say it is alive, or end (nothing heard for QUIET).
fn tick(said: Instant, heard: Instant, now: Instant) -> Tick {
    if now.saturating_duration_since(heard) >= QUIET {
        Tick::Dead
    } else if now.saturating_duration_since(said) >= KEEP {
        Tick::Keep
    } else {
        Tick::Idle
    }
}

// ---------------------------------------------------------------- streams

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// Asked, not accepted yet.
    Opening,
    Live,
    /// Our side closed: what waits goes, then the close.
    Closing,
    Done,
}

struct State {
    phase: Phase,
    /// The opener heard from the far arcade (it takes streams).
    seen: bool,
    /// The helper accepted (the stream was live, even if it has ended since).
    accepted: bool,
    /// Why it was refused or closed.
    why: Option<String>,
    out: VecDeque<u8>,
    out_seq: u64,
    in_seq: u64,
    ahead: BTreeMap<u64, W>,
    flow: Flow,
    heard: Instant,
    said: Instant,
    at: Instant,
}

struct Strm {
    /// Our id for it (the helper's `id`, the asker's `stream`); the opener's equals `wid`.
    lid: u64,
    /// The other arcade (this one's own id for a stream to itself).
    peer: String,
    /// The opener's id, on the wire.
    wid: u64,
    /// We opened it.
    opener: bool,
    service: String,
    /// The helper's attachment, on the helper's side.
    helper: Option<u64>,
    /// Lines for our local end.
    sink: Sender<Value>,
    m: Mutex<State>,
    cv: Condvar,
}

impl Strm {
    fn new(lid: u64, peer: &str, wid: u64, opener: bool, service: &str, helper: Option<u64>, sink: Sender<Value>) -> Arc<Strm> {
        let now = Instant::now();
        Arc::new(Strm {
            lid, peer: peer.to_string(), wid, opener, service: service.to_string(), helper, sink,
            m: Mutex::new(State { phase: Phase::Opening, seen: false, accepted: false, why: None, out: VecDeque::new(), out_seq: 0, in_seq: 0,
                                  ahead: BTreeMap::new(), flow: Flow::default(), heard: now, said: now, at: now }),
            cv: Condvar::new(),
        })
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn data_line(&self, bytes: &[u8]) -> Value {
        let b = b64().encode(bytes);
        if self.helper.is_some() { json!({"data": {"id": self.lid, "b64": b}}) } else { json!({"data": b}) }
    }
    fn close_line(&self, why: &str) -> Value {
        if self.helper.is_some() { json!({"close": {"id": self.lid, "why": why}}) } else { json!({"close": {"why": why}}) }
    }
}

#[derive(Default)]
struct Reg {
    by_lid: HashMap<u64, Arc<Strm>>,
    /// (peer, opener's id, we opened it) -> lid.
    by_wire: HashMap<(String, u64, bool), u64>,
}

fn reg() -> MutexGuard<'static, Reg> {
    static R: LazyLock<Mutex<Reg>> = LazyLock::new(Default::default);
    R.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stream ids: from the clock at start, so an arcade that restarted doesn't reuse ids its peers may still hold.
fn next_id() -> u64 {
    static N: LazyLock<AtomicU64> = LazyLock::new(|| {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(1);
        AtomicU64::new(t & ((1 << 52) - 1))
    });
    N.fetch_add(1, Ordering::Relaxed)
}

fn find(peer: &str, wid: u64, opener: bool) -> Option<Arc<Strm>> {
    let r = reg();
    r.by_wire.get(&(peer.to_string(), wid, opener)).and_then(|l| r.by_lid.get(l)).cloned()
}

fn by_lid(lid: u64) -> Option<Arc<Strm>> {
    reg().by_lid.get(&lid).cloned()
}

/// Room for one more stream with `peer`, or why not.
fn register(s: &Arc<Strm>) -> Result<(), String> {
    let mut r = reg();
    if r.by_lid.len() >= TOTAL {
        return Err("too many streams open on that arcade".into());
    }
    if r.by_lid.values().filter(|x| x.peer == s.peer).count() >= PER_PEER {
        return Err("too many streams open between these arcades".into());
    }
    r.by_wire.insert((s.peer.clone(), s.wid, s.opener), s.lid);
    r.by_lid.insert(s.lid, s.clone());
    Ok(())
}

fn unregister(s: &Strm) {
    let mut r = reg();
    if r.by_lid.get(&s.lid).is_some_and(|x| std::ptr::eq(&**x, s)) {
        r.by_lid.remove(&s.lid);
        r.by_wire.remove(&(s.peer.clone(), s.wid, s.opener));
    }
}

/// End a stream here: gone from the tables, its local end told (`tell`) why.
fn finish(s: &Strm, why: &str, tell: bool) {
    {
        let mut g = s.lock();
        if g.phase == Phase::Done {
            return;
        }
        g.phase = Phase::Done;
        g.why.get_or_insert_with(|| why.to_string());
        g.out.clear();
    }
    s.cv.notify_all();
    unregister(s);
    if tell {
        let _ = s.sink.send(s.close_line(why));
    }
}

/// Send a frame to `peer` (to ourselves at once, for a stream to this arcade), waiting while its link's queue is full.
/// `live`: stop waiting once it says false (the stream ended meanwhile).
fn wire_to(node: &Node, peer: &str, w: &W, live: &dyn Fn() -> bool) -> Result<(), String> {
    let f = enc(w);
    if peer == node.id_hex() {
        on_frame(node, peer, &f);
        return Ok(());
    }
    let end = Instant::now() + QUIET;
    loop {
        match crate::crvia::send(peer, f.clone()) {
            Ok(()) => return Ok(()),
            Err(e) if e.contains("not sending") && Instant::now() < end && live() => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("the link to that arcade: {e}")),
        }
    }
}

fn wire(node: &Node, s: &Strm, w: &W) -> Result<(), String> {
    wire_to(node, &s.peer, w, &|| s.lock().phase != Phase::Done)
}

/// Sends what waits, keepalives and the close, for one stream while it is live (its own thread).
fn pump(node: Arc<Node>, s: Arc<Strm>) {
    enum Do {
        Data(u64, Vec<u8>),
        Keep,
        Close(u64, String),
        Dead,
    }
    loop {
        let act = {
            let mut g = s.lock();
            loop {
                if g.phase == Phase::Done {
                    return;
                }
                let now = Instant::now();
                match tick(g.said, g.heard, now) {
                    Tick::Dead => break Do::Dead,
                    Tick::Keep => {
                        g.said = now;
                        break Do::Keep;
                    }
                    Tick::Idle => {}
                }
                let room = g.flow.room() as usize;
                if !g.out.is_empty() && room > 0 {
                    let n = g.out.len().min(PIECE).min(room);
                    let bytes: Vec<u8> = g.out.drain(..n).collect();
                    let seq = g.out_seq;
                    g.out_seq += 1;
                    g.flow.sent += n as u64;
                    g.said = now;
                    break Do::Data(seq, bytes);
                }
                if g.phase == Phase::Closing && g.out.is_empty() {
                    break Do::Close(g.out_seq, g.why.clone().unwrap_or_default());
                }
                let next = (g.said + KEEP).min(g.heard + QUIET);
                let wait = next.saturating_duration_since(now).max(Duration::from_millis(10));
                g = s.cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner()).0;
            }
        };
        // A writer waiting for room may go on.
        s.cv.notify_all();
        let up = s.opener;
        let id = s.wid;
        let sent = match act {
            Do::Data(seq, bytes) => wire(&node, &s, &W::Data { id, up, seq, bytes }),
            Do::Keep => wire(&node, &s, &W::Keep { id, up }),
            Do::Close(seq, why) => {
                let _ = wire(&node, &s, &W::Close { id, up, seq, why: why.clone() });
                return finish(&s, &why, true);
            }
            Do::Dead => {
                let why = "nothing heard from the other side for 90 s";
                let _ = wire(&node, &s, &W::Close { id, up, seq: s.lock().out_seq, why: why.into() });
                return finish(&s, why, true);
            }
        };
        if let Err(e) = sent {
            return finish(&s, &e, true);
        }
    }
}

fn start_pump(node: &Node, s: &Arc<Strm>) {
    let (n, s2) = (node.self_arc(), s.clone());
    if std::thread::Builder::new().name(format!("svc stream {}", s.lid % 100_000)).spawn(move || pump(n, s2)).is_err() {
        finish(s, "arcaded couldn't start the stream", true);
    }
}

/// Bytes from our local end, to go: waits while HOLD bytes already wait.
fn push(s: &Strm, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_LINE {
        return Err(format!("data: at most {MAX_LINE} bytes a line"));
    }
    let mut g = s.lock();
    loop {
        match g.phase {
            Phase::Done => return Err(format!("the stream is closed ({})", g.why.clone().unwrap_or_default())),
            Phase::Closing => return Err("the stream is closing".into()),
            Phase::Opening => return Err("the stream isn't accepted yet".into()),
            Phase::Live if g.out.len() < HOLD => break,
            Phase::Live => g = s.cv.wait_timeout(g, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0,
        }
    }
    g.out.extend(bytes);
    drop(g);
    s.cv.notify_all();
    Ok(())
}

/// Our local end closes: what waits still goes (unless `drop_out`), then the close.
fn close_local(s: &Strm, why: &str, drop_out: bool) {
    let mut g = s.lock();
    if g.phase == Phase::Live {
        g.phase = Phase::Closing;
        g.why = Some(why_cut(why));
        if drop_out {
            g.out.clear();
        }
    }
    drop(g);
    s.cv.notify_all();
}

/// Our local end took `n` bytes of a stream (written to its socket): acknowledged to the far end when one is due.
pub fn delivered(node: &Node, lid: u64, n: u64) {
    let Some(s) = by_lid(lid) else { return };
    let ack = s.lock().flow.on_taken(n);
    if let Some(n) = ack {
        let _ = wire(node, &s, &W::Ack { id: s.wid, up: s.opener, n });
    }
}

// ---------------------------------------------------------------- frames from the other arcade

/// A stream frame from `peer` (svcmesh::on_frame).
pub fn on_frame(node: &Node, peer: &str, f: &Frame) {
    let Some(w) = dec(f) else { return };
    match w {
        W::Open { id, req } => on_open(node, peer, id, &req),
        W::Accepted { id } => {
            let Some(s) = find(peer, id, true) else { return };
            let mut g = s.lock();
            g.heard = Instant::now();
            g.seen = true;
            if g.phase == Phase::Opening {
                g.phase = Phase::Live;
                g.accepted = true;
            }
            drop(g);
            s.cv.notify_all();
        }
        W::Refused { id, why } => {
            let Some(s) = find(peer, id, true) else { return };
            let mut g = s.lock();
            if g.phase == Phase::Opening {
                g.why = Some(if why.is_empty() { "refused".into() } else { why });
                g.phase = Phase::Done;
                drop(g);
                unregister(&s);
                s.cv.notify_all();
            }
        }
        W::Keep { id, up } => {
            let Some(s) = find(peer, id, !up) else { return };
            let mut g = s.lock();
            g.heard = Instant::now();
            g.seen = true;
            drop(g);
            s.cv.notify_all();
        }
        W::Ack { id, up, n } => {
            let Some(s) = find(peer, id, !up) else { return };
            let mut g = s.lock();
            g.heard = Instant::now();
            g.flow.on_ack(n);
            let acked = g.flow.acked;
            drop(g);
            s.cv.notify_all();
            if s.helper.is_some() {
                let _ = s.sink.send(json!({"took": {"id": s.lid, "n": acked}}));
            }
        }
        W::Data { id, up, seq, .. } | W::Close { id, up, seq, .. } => {
            let Some(s) = find(peer, id, !up) else { return };
            in_order(node, &s, seq, w);
        }
    }
}

/// A data piece or the close, taken in its place in the order (pieces may come over two links).
fn in_order(node: &Node, s: &Strm, seq: u64, w: W) {
    let mut ended: Option<(String, bool)> = None;
    {
        let mut g = s.lock();
        if g.phase == Phase::Done {
            return;
        }
        g.heard = Instant::now();
        g.seen = true;
        if seq < g.in_seq {
            return;
        }
        if g.ahead.len() >= AHEAD_MAX {
            ended = Some(("too many pieces out of order".into(), true));
        } else {
            g.ahead.insert(seq, w);
            while let Some(x) = { let k = g.in_seq; g.ahead.remove(&k) } {
                g.in_seq += 1;
                match x {
                    W::Data { bytes, .. } => {
                        if bytes.is_empty() {
                            continue;
                        }
                        if !g.flow.on_recv(bytes.len() as u64) {
                            ended = Some(("the other side sent past its window".into(), true));
                            break;
                        }
                        // Data from the helper's side means it accepted (its accept may come over another link).
                        if g.phase == Phase::Opening && s.opener {
                            g.phase = Phase::Live;
                            g.accepted = true;
                        }
                        let _ = s.sink.send(s.data_line(&bytes));
                    }
                    W::Close { why, .. } => {
                        ended = Some((if why.is_empty() { "closed by the other side".into() } else { why }, false));
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    s.cv.notify_all();
    if let Some((why, tell_peer)) = ended {
        if tell_peer {
            let seq = s.lock().out_seq;
            let _ = wire_to(node, &s.peer, &W::Close { id: s.wid, up: s.opener, seq, why: why.clone() }, &|| true);
        }
        // An opener still waiting for the accept hears why from open().
        let opening = s.opener && s.lock().phase == Phase::Opening;
        finish(s, &why, !opening);
    }
}

/// An open from `peer`: to the service's helper, or refused.
fn on_open(node: &Node, peer: &str, id: u64, req: &[u8]) {
    if find(peer, id, false).is_some() {
        return; // again, over another link
    }
    let refuse = |why: &str| {
        let _ = wire_to(node, peer, &W::Refused { id, why: why.into() }, &|| true);
    };
    let mut raw = Vec::new();
    if req.len() > MAX_OPEN || flate2::read::ZlibDecoder::new(req).take(4 * MAX_OPEN as u64 + 1).read_to_end(&mut raw).is_err() || raw.len() > 4 * MAX_OPEN {
        return refuse("the open came in broken or too large");
    }
    let Ok(r) = serde_json::from_slice::<Value>(&raw) else { return refuse("the open isn't JSON") };
    let service = r["service"].as_str().unwrap_or("").to_string();
    if !crate::svcmesh::name_ok(&service) {
        return refuse("no service named");
    }
    let who = if r["grant"].is_null() {
        None
    } else {
        match crate::svcmesh::grant_ok(&r["grant"], &service, &node.id_hex()) {
            Ok(a) => Some(a),
            Err(e) => return refuse(&e),
        }
    };
    let Some((gen, tx)) = crate::svcmesh::helper_of(&service) else {
        return refuse(&format!("no {service} service on that arcade now"));
    };
    let s = Strm::new(next_id(), peer, id, false, &service, Some(gen), tx.clone());
    if let Err(e) = register(&s) {
        return refuse(&e);
    }
    // Heard: the opener now knows this arcade takes streams, and waits for the helper.
    let _ = wire(node, &s, &W::Keep { id, up: false });
    let tag = crate::svcmesh::tag_of(node, who.as_deref());
    let _ = tx.send(json!({"open": {"id": s.lid, "from": peer, "who": who, "tag": tag, "body": r["body"]}}));
}

// ---------------------------------------------------------------- the helper's side

/// A line from the helper attached for `service` (attachment `gen`) about a stream: None when it isn't one.
pub fn helper_line(node: &Node, service: &str, gen: u64, v: &Value) -> Option<Result<(), String>> {
    let (kind, o) = ["accept", "refuse", "data", "close"].iter().find_map(|k| v.get(*k).map(|o| (*k, o)))?;
    let r = (|| {
        let id = o["id"].as_u64().ok_or(format!("{kind}: id required"))?;
        let s = by_lid(id).filter(|s| s.helper == Some(gen) && s.service == service).ok_or(format!("{kind}: no stream with that id (closed?)"))?;
        let phase = s.lock().phase;
        match kind {
            "accept" => {
                if phase != Phase::Opening {
                    return Err("accept: that stream is open already".into());
                }
                s.lock().phase = Phase::Live;
                wire(node, &s, &W::Accepted { id: s.wid })?;
                start_pump(node, &s);
                Ok(())
            }
            "refuse" | "close" if phase == Phase::Opening => {
                let why = why_cut(o["why"].as_str().unwrap_or("refused"));
                finish(&s, &why, false);
                wire_to(node, &s.peer, &W::Refused { id: s.wid, why }, &|| true)
            }
            "refuse" => Err("refuse: that stream is open already (close it)".into()),
            "close" => {
                close_local(&s, o["why"].as_str().unwrap_or("closed by the service"), false);
                Ok(())
            }
            _ => {
                let bytes = b64().decode(o["b64"].as_str().unwrap_or("")).map_err(|_| "data: b64 isn't base64")?;
                push(&s, &bytes)
            }
        }
    })();
    Some(r)
}

/// The helper of `service` (attachment `gen`) went away: its streams close (what it wrote still goes).
pub fn helper_gone(node: &Node, service: &str, gen: u64) {
    let mine: Vec<Arc<Strm>> = reg().by_lid.values().filter(|s| s.helper == Some(gen) && s.service == service).cloned().collect();
    for s in mine {
        if s.lock().phase == Phase::Opening {
            finish(&s, "the service stopped", false);
            let _ = wire_to(node, &s.peer, &W::Refused { id: s.wid, why: "the service stopped on that arcade".into() }, &|| true);
        } else {
            close_local(&s, "the service stopped on that arcade", false);
        }
    }
}

/// Streams of `service` open here (svc.services).
pub fn count(service: &str) -> usize {
    reg().by_lid.values().filter(|s| s.helper.is_some() && s.service == service).count()
}

/// Every 30 s (svcmesh::run): opens a helper didn't answer are refused.
pub fn sweep(node: &Node) {
    let all: Vec<Arc<Strm>> = reg().by_lid.values().filter(|s| !s.opener).cloned().collect();
    for s in all {
        let late = { let g = s.lock(); g.phase == Phase::Opening && g.at.elapsed() >= ANSWER_WAIT };
        if late {
            finish(&s, "the service didn't answer the open in time", true);
            let _ = wire_to(node, &s.peer, &W::Refused { id: s.wid, why: "the service didn't answer in time".into() }, &|| true);
        }
    }
}

/// The last link to `peer` went down: its streams end.
pub fn link_down(peer: &str) {
    if crate::crvia::linked(peer) {
        return;
    }
    let gone: Vec<Arc<Strm>> = reg().by_lid.values().filter(|s| s.peer == peer).cloned().collect();
    for s in gone {
        let opening = s.opener && s.lock().phase == Phase::Opening;
        finish(&s, "the link to that arcade went down", !opening);
    }
}

// ---------------------------------------------------------------- the asker's side

/// Open a stream to `service` at `to` (this arcade's own id too); lines for the asker go to `sink`.
fn open(node: &Node, to: &str, service: &str, body: Value, sink: Sender<Value>, wait: Duration) -> Result<Arc<Strm>, String> {
    if !crate::svcmesh::name_ok(service) {
        return Err("service: 1-32 of a-z, 0-9 and -".into());
    }
    if !crate::udpsvc::is_hex(to, 64) {
        return Err("to: an arcade's node id (64 hex), or \"self\"".into());
    }
    if to != node.id_hex() {
        crate::svcmesh::reach(node, to)?;
    }
    let req = json!({"service": service, "body": body, "grant": crate::svcmesh::my_grant(node, service, to)});
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    z.write_all(req.to_string().as_bytes()).map_err(|e| e.to_string())?;
    let req = z.finish().map_err(|e| e.to_string())?;
    if req.len() > MAX_OPEN {
        return Err("body: too large for an open (48 KiB packed at most)".into());
    }
    let id = next_id();
    let s = Strm::new(id, to, id, true, service, None, sink);
    register(&s)?;
    if let Err(e) = wire(node, &s, &W::Open { id, req }) {
        finish(&s, &e, false);
        return Err(e);
    }
    let mut g = s.lock();
    loop {
        match g.phase {
            Phase::Live => break,
            // Accepted, then closed before this woke (a quick service: accept, write, close): the stream is the
            // asker's all the same; its data and the close line are already in the sink.
            Phase::Done if g.accepted => return Ok(s.clone()),
            Phase::Done => return Err(g.why.clone().unwrap_or_else(|| "refused".into())),
            _ => {}
        }
        let end = g.at + if g.seen { ANSWER_WAIT + Duration::from_secs(10) } else { wait };
        let now = Instant::now();
        if now >= end {
            let why = if g.seen { "the service at that arcade didn't answer the open in time" } else { "that arcade doesn't take streams (update it)" };
            drop(g);
            finish(&s, why, false);
            let _ = wire_to(node, to, &W::Close { id, up: true, seq: 0, why: "gave up waiting".into() }, &|| true);
            return Err(why.into());
        }
        g = s.cv.wait_timeout(g, end - now).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(g);
    start_pump(node, &s);
    Ok(s)
}

/// `svc.open {to, service, body}` on the API socket: the rest of the connection is the stream.
pub fn open_socket(node: Arc<Node>, lines: &mut dyn Iterator<Item = std::io::Result<String>>, mut w: arcade_local::UnixStream, req: &Value) {
    let to = match req["to"].as_str().unwrap_or("") {
        "self" => node.id_hex(),
        t => t.to_string(),
    };
    let (tx, rx) = mpsc::channel::<Value>();
    let s = match open(&node, &to, req["service"].as_str().unwrap_or(""), req["body"].clone(), tx.clone(), OPEN_WAIT) {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(w, "{}", crate::api::error_reply(&e));
            return;
        }
    };
    if writeln!(w, "{}", json!({"ok": true, "result": {"stream": s.lid}})).is_err() {
        return close_local(&s, "the asker went away", true);
    }
    let Ok(mut ww) = w.try_clone() else { return close_local(&s, "the asker went away", true) };
    let (n2, s2) = (node.clone(), s.clone());
    let writer = std::thread::Builder::new().name("svc stream out".into()).spawn(move || {
        for v in rx {
            if writeln!(ww, "{v}").is_err() {
                close_local(&s2, "the asker went away", true);
                break;
            }
            if let Some(d) = v["data"].as_str() {
                delivered(&n2, s2.lid, b64_len(d));
            }
            if v.get("close").is_some() {
                break;
            }
        }
        let _ = ww.shutdown(std::net::Shutdown::Both);
    });
    for line in lines.map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            let _ = tx.send(json!({"error": "a line that isn't JSON"}));
            continue;
        };
        if let Some(d) = v.get("data") {
            let r = d.as_str().ok_or("data: base64 text".to_string())
                .and_then(|d| b64().decode(d).map_err(|_| "data isn't base64".to_string()))
                .and_then(|b| push(&s, &b));
            if let Err(e) = r {
                let _ = tx.send(json!({"error": e}));
            }
        } else if v.get("close").is_some() {
            close_local(&s, "closed by the asker", false);
        } else {
            let _ = tx.send(json!({"error": "a stream takes {\"data\": \"<base64>\"} or {\"close\": {}}"}));
        }
    }
    // The connection ended: the stream with it.
    close_local(&s, "the asker went away", true);
    drop(tx);
    drop(s);
    if let Ok(t) = writer {
        let _ = t.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    #[test]
    fn frames_round_trip() {
        let all = [
            W::Open { id: 1, req: vec![1, 2, 3] },
            W::Accepted { id: 2 },
            W::Refused { id: 3, why: "no".into() },
            W::Data { id: 4, up: true, seq: 9, bytes: vec![7; 100] },
            W::Data { id: 4, up: false, seq: 0, bytes: vec![] },
            W::Close { id: 5, up: false, seq: 12, why: "bye".into() },
            W::Ack { id: 6, up: true, n: 262144 },
            W::Keep { id: 7, up: false },
        ];
        for w in all {
            let f = enc(&w);
            assert_eq!(f.kind(), "sv");
            assert!(OPS.contains(&f.head["op"].as_str().unwrap()));
            assert_eq!(dec(&f), Some(w));
        }
        assert_eq!(dec(&Frame::new(json!({"t": "sv", "op": "d", "id": 1}))), None, "data without its seq");
        assert_eq!(dec(&Frame::new(json!({"t": "sv", "op": "k"}))), None, "no id");
        assert_eq!(dec(&Frame::new(json!({"t": "cr", "op": "k", "id": 1}))), None);
        assert_eq!(dec(&Frame::new(json!({"t": "sv", "op": "q", "id": 1}))), None, "an ask's piece isn't a stream's");
        assert_eq!(b64_len(&b64().encode([0u8; 7])), 7);
        assert_eq!(b64_len(&b64().encode([0u8; 9])), 9);
        assert_eq!(b64_len(""), 0);
    }

    #[test]
    fn flow_holds_to_the_window() {
        let mut f = Flow::default();
        assert_eq!(f.room(), WINDOW);
        f.sent = WINDOW;
        assert_eq!(f.room(), 0);
        f.on_ack(WINDOW + 5);
        assert_eq!(f.room(), 0, "an ack past what was sent is ignored");
        f.on_ack(ACK_EVERY);
        assert_eq!(f.room(), ACK_EVERY);
        f.on_ack(1);
        assert_eq!(f.room(), ACK_EVERY, "an older ack changes nothing");
        // Receiving: acks every ACK_EVERY bytes taken, past the window is refused.
        let mut r = Flow::default();
        assert!(r.on_recv(WINDOW));
        assert_eq!(r.on_taken(ACK_EVERY - 1), None);
        assert_eq!(r.on_taken(1), Some(ACK_EVERY));
        assert!(r.on_recv(ACK_EVERY), "the window moved with the ack");
        assert!(!r.on_recv(1), "one byte past it");
        let mut t = Flow::default();
        t.on_recv(10);
        assert_eq!(t.on_taken(ACK_EVERY * 2), None, "never more than came");
        assert_eq!(t.got, 10);
    }

    #[test]
    fn keepalive_and_quiet() {
        let t0 = Instant::now();
        assert_eq!(tick(t0, t0, t0), Tick::Idle);
        assert_eq!(tick(t0, t0, t0 + KEEP), Tick::Keep);
        assert_eq!(tick(t0 + KEEP, t0, t0 + KEEP + Duration::from_secs(1)), Tick::Idle, "just said");
        assert_eq!(tick(t0 + KEEP, t0, t0 + QUIET), Tick::Dead);
        assert_eq!(tick(t0 + QUIET, t0 + Duration::from_secs(61), t0 + QUIET), Tick::Idle, "heard lately");
    }

    // ---- whole streams, between this arcade and itself: every frame goes through enc/dec and on_frame.

    fn node() -> &'static Node {
        &crate::sitesvc::tests::shared().node
    }

    /// A fake helper for `service`: (gen, its lines).
    fn helper(service: &str) -> (u64, Receiver<Value>) {
        let (tx, rx) = mpsc::channel();
        (crate::svcmesh::test_attach(service, tx), rx)
    }

    /// Lines until `stop` (given each line and the bytes so far), taking data into `got` as a writer would
    /// (`delivered`); `lid`: the asker's stream (a helper's lines name theirs).
    fn read_until(rx: &Receiver<Value>, got: &mut Vec<u8>, lid: Option<u64>, stop: &dyn Fn(&Value, usize) -> bool) -> Value {
        loop {
            let v = rx.recv_timeout(Duration::from_secs(30)).expect("a line in time");
            let (b, id) = match lid {
                Some(l) => (v["data"].as_str(), Some(l)),
                None => (v["data"]["b64"].as_str(), v["data"]["id"].as_u64()),
            };
            if let (Some(b), Some(id)) = (b, id) {
                let bytes = b64().decode(b).unwrap();
                got.extend_from_slice(&bytes);
                delivered(node(), id, bytes.len() as u64);
            }
            if stop(&v, got.len()) {
                return v;
            }
        }
    }

    fn opener(service: &str) -> Result<(Arc<Strm>, Receiver<Value>), String> {
        let (tx, rx) = mpsc::channel();
        let n = node();
        let me = n.id_hex();
        let svc = service.to_string();
        open(n, &me, &svc, json!({"hi": 1}), tx, Duration::from_secs(5)).map(|s| (s, rx))
    }

    fn pattern(n: usize, k: u8) -> Vec<u8> {
        (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(k)).collect()
    }

    #[test]
    fn streams_carry_megabytes_both_ways_and_close() {
        let service = "streamtest-a";
        let (gen, hrx) = helper(service);
        let hrx = Mutex::new(hrx);
        let n = node();
        let (s, orx) = std::thread::scope(|sc| {
            let h = sc.spawn(|| {
                let v = hrx.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
                assert_eq!(v["open"]["body"], json!({"hi": 1}));
                assert_eq!(v["open"]["from"], json!(n.id_hex()));
                let id = v["open"]["id"].as_u64().unwrap();
                helper_line(n, service, gen, &json!({"accept": {"id": id}})).unwrap().unwrap();
                id
            });
            let r = opener(service).unwrap();
            let id = h.join().unwrap();
            (r, id)
        }).0;
        let hid = reg().by_lid.values().find(|x| !x.opener && x.service == service).unwrap().lid;
        let up = pattern(5 << 20, 1);
        let down = pattern(5 << 20, 2);
        let (mut got_up, mut got_down) = (Vec::new(), Vec::new());
        std::thread::scope(|sc| {
            sc.spawn(|| for c in up.chunks(100_000) { push(&s, c).unwrap() });
            sc.spawn(|| for c in down.chunks(70_000) {
                helper_line(n, service, gen, &json!({"data": {"id": hid, "b64": b64().encode(c)}})).unwrap().unwrap();
            });
            sc.spawn(|| { read_until(&hrx.lock().unwrap(), &mut got_up, None, &|_, n| n >= 5 << 20); });
            read_until(&orx, &mut got_down, Some(s.lid), &|_, n| n >= 5 << 20);
        });
        assert_eq!(got_up.len(), up.len());
        assert!(got_up == up, "bytes up arrive whole and in order");
        assert!(got_down == down, "bytes down arrive whole and in order");
        {
            let g = s.lock();
            assert!(g.flow.sent - g.flow.acked <= WINDOW);
        }
        // The asker closes: both ends hear it, and the stream is gone.
        close_local(&s, "closed by the asker", false);
        let c = read_until(&orx, &mut Vec::new(), Some(s.lid), &|v, _| v.get("close").is_some());
        assert_eq!(c["close"]["why"], "closed by the asker");
        let c = read_until(&hrx.lock().unwrap(), &mut Vec::new(), None, &|v, _| v.get("close").is_some());
        assert_eq!(c["close"]["id"], json!(hid));
        assert_eq!(c["close"]["why"], "closed by the asker");
        assert!(by_lid(s.lid).is_none() && by_lid(hid).is_none());
        assert!(push(&s, b"x").is_err());

        // Another, closed by the helper.
        let (s2, orx2) = std::thread::scope(|sc| {
            sc.spawn(|| {
                let v = hrx.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
                helper_line(n, service, gen, &json!({"accept": {"id": v["open"]["id"]}})).unwrap().unwrap();
                let id = v["open"]["id"].as_u64().unwrap();
                helper_line(n, service, gen, &json!({"data": {"id": id, "b64": b64().encode(b"bye")}})).unwrap().unwrap();
                helper_line(n, service, gen, &json!({"close": {"id": id, "why": "logged out"}})).unwrap().unwrap();
            });
            opener(service).unwrap()
        });
        let mut got = Vec::new();
        let c = read_until(&orx2, &mut got, Some(s2.lid), &|v, _| v.get("close").is_some());
        assert_eq!(got, b"bye", "what the helper wrote before its close comes first");
        assert_eq!(c["close"]["why"], "logged out");
        assert!(by_lid(s2.lid).is_none());
        crate::svcmesh::test_detach(service, gen);
    }

    #[test]
    fn refused_missing_and_detached() {
        let n = node();
        // No helper: refused at once.
        let e = opener("streamtest-none").err().unwrap();
        assert!(e.contains("no streamtest-none service"), "{e}");
        // The helper refuses.
        let service = "streamtest-b";
        let (gen, hrx) = helper(service);
        let hrx = Mutex::new(hrx);
        let e = std::thread::scope(|sc| {
            sc.spawn(|| {
                let v = hrx.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
                helper_line(n, service, gen, &json!({"refuse": {"id": v["open"]["id"], "why": "no credit"}})).unwrap().unwrap();
            });
            opener(service).err().unwrap()
        });
        assert_eq!(e, "no credit");
        // Accepted, then the helper detaches: the asker hears the stream close.
        let (s, orx) = std::thread::scope(|sc| {
            sc.spawn(|| {
                let v = hrx.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
                helper_line(n, service, gen, &json!({"accept": {"id": v["open"]["id"]}})).unwrap().unwrap();
            });
            opener(service).unwrap()
        });
        assert_eq!(count(service), 1);
        crate::svcmesh::test_detach(service, gen);
        let c = read_until(&orx, &mut Vec::new(), Some(s.lid), &|v, _| v.get("close").is_some());
        assert_eq!(c["close"]["why"], "the service stopped on that arcade");
        assert!(by_lid(s.lid).is_none());
        // The helper's side sends its close, then unregisters: the asker can hear it a moment before that.
        let end = Instant::now() + Duration::from_secs(2);
        while count(service) != 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(count(service), 0);
        // Lines about streams that aren't the helper's are refused.
        assert!(helper_line(n, service, gen, &json!({"data": {"id": s.lid, "b64": ""}})).unwrap().is_err());
        assert!(helper_line(n, service, gen, &json!({"out": {}})).is_none());
    }

    /// The asker's socket lines as built: ok with the stream id, data both ways (an echoing helper), close, EOF.
    #[cfg(unix)]
    #[test]
    fn the_socket_is_the_stream() {
        use std::io::BufRead;
        let service = "streamtest-e";
        let (gen, hrx) = helper(service);
        let n = node();
        let echo = std::thread::spawn(move || {
            let n = node();
            for v in hrx.iter() {
                if let Some(id) = v["open"]["id"].as_u64() {
                    helper_line(n, service, gen, &json!({"accept": {"id": id}})).unwrap().unwrap();
                } else if let (Some(id), Some(b)) = (v["data"]["id"].as_u64(), v["data"]["b64"].as_str()) {
                    delivered(n, id, b64_len(b));
                    let back = format!("echo:{}", String::from_utf8(b64().decode(b).unwrap()).unwrap());
                    helper_line(n, service, gen, &json!({"data": {"id": id, "b64": b64().encode(back)}})).unwrap().unwrap();
                } else if v.get("close").is_some() {
                    return v;
                }
            }
            Value::Null
        });
        let (mut a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let node_arc = n.self_arc();
        let server = std::thread::spawn(move || {
            let w = b.try_clone().unwrap();
            let mut lines = std::io::BufReader::new(b).lines();
            open_socket(node_arc, &mut lines, w, &json!({"cmd": "svc.open", "to": "self", "service": service, "body": {}}));
        });
        let mut r = std::io::BufReader::new(a.try_clone().unwrap()).lines();
        let mut next = || serde_json::from_str::<Value>(&r.next().unwrap().unwrap()).unwrap();
        let ok = next();
        assert_eq!(ok["ok"], true, "{ok}");
        assert!(ok["result"]["stream"].as_u64().is_some());
        writeln!(a, "{}", json!({"data": b64().encode("hello")})).unwrap();
        let d = next();
        assert_eq!(b64().decode(d["data"].as_str().unwrap()).unwrap(), b"echo:hello");
        writeln!(a, "not json").unwrap();
        assert!(next()["error"].is_string());
        writeln!(a, "{}", json!({"close": {}})).unwrap();
        assert_eq!(next()["close"]["why"], "closed by the asker");
        assert!(r.next().is_none_or(|l| l.is_err()), "the connection ends with the stream");
        server.join().unwrap();
        assert_eq!(echo.join().unwrap()["close"]["why"], "closed by the asker");
        // An open that fails answers with the usual error.
        let (mut a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let node_arc = n.self_arc();
        std::thread::spawn(move || {
            let w = b.try_clone().unwrap();
            let mut lines = std::io::BufReader::new(b).lines();
            open_socket(node_arc, &mut lines, w, &json!({"cmd": "svc.open", "to": "self", "service": "streamtest-nobody"}));
        }).join().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(&mut a).read_line(&mut line).unwrap();
        let e: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(e["ok"], false);
        assert!(e["error"].as_str().unwrap().contains("no streamtest-nobody service"));
        crate::svcmesh::test_detach(service, gen);
    }

    /// An arcade without streams says nothing: the open fails with a clear word, and the far end is told it gave up.
    #[test]
    fn an_old_arcade_never_answers() {
        let peer = "e1".repeat(32);
        crate::crvia::up(&peer);
        let (tx, _rx) = mpsc::channel();
        let t = Instant::now();
        let e = open(node(), &peer, "streamtest-c", Value::Null, tx, Duration::from_millis(600)).err().unwrap();
        assert_eq!(e, "that arcade doesn't take streams (update it)");
        assert!(t.elapsed() < Duration::from_secs(5));
        assert!(!reg().by_lid.values().any(|s| s.peer == peer));
        crate::crvia::down(&peer);
        // A link going down ends that arcade's streams.
        crate::crvia::up(&peer);
        let (tx, rx) = mpsc::channel();
        let s = Strm::new(next_id(), &peer, 5, false, "streamtest-c", Some(0), tx);
        register(&s).unwrap();
        s.lock().phase = Phase::Live;
        crate::crvia::down(&peer);
        link_down(&peer);
        assert_eq!(rx.try_recv().unwrap()["close"]["why"], "the link to that arcade went down");
        assert!(by_lid(s.lid).is_none());
    }

    /// Pieces over two links: a later one first, one again; and a sender past its window is cut off.
    #[test]
    fn pieces_go_back_in_order() {
        let peer = "e2".repeat(32);
        let (tx, rx) = mpsc::channel();
        let s = Strm::new(next_id(), &peer, 77, true, "streamtest-d", None, tx);
        register(&s).unwrap();
        s.lock().phase = Phase::Live;
        let d = |seq: u64, b: &[u8]| W::Data { id: 77, up: false, seq, bytes: b.to_vec() };
        for (seq, b) in [(1, b"b"), (0, b"a"), (0, b"a"), (2, b"c")] {
            in_order(node(), &s, seq, d(seq, b));
        }
        let got: Vec<String> = rx.try_iter().map(|v| String::from_utf8(b64().decode(v["data"].as_str().unwrap()).unwrap()).unwrap()).collect();
        assert_eq!(got, ["a", "b", "c"]);
        // Past the window: closed (the close to the peer fails here: no link; it is still ended).
        in_order(node(), &s, 3, d(3, &vec![0u8; WINDOW as usize]));
        let v = rx.try_recv().unwrap();
        assert_eq!(v["close"]["why"], "the other side sent past its window");
        assert!(by_lid(s.lid).is_none());
    }
}
