//! Light clients on the mesh (t:"lc"): programs that link to an arcade but keep no chain of their own (the Arcade
//! Browser, a phone wallet). They link as any arcade does (TCP to the mesh port, or wss://<host>/mesh) with no listen
//! port, say what they are, and then ask; this arcade answers from what it holds or finds on the mesh, as it answers
//! its own window. Existing arcades ignore the kind, so a light client simply gets no answer from them.
//!
//!   lc hi   {app, v, unlisted?}                       "I am a light client" (answered with lc hi: chains, tips);
//!                                                     unlisted: only counted in the browsers told to the mesh
//!   lc q    {id, ask, [seq, end]} [+ blob slice]      a question; a big one (a raw transaction) in slices of a blob
//!   lc a    {id, result | err, [seq, end, ctype]}     the answer; big JSON as zlib slices, bytes as raw slices
//!
//! Questions (`ask.do`):
//!   chains                              the chains this arcade serves, with their tips
//!   x       {chain, cmd, req}           an Explorer read (explorer::FORWARDABLE)
//!                                       (and model.list, model.ask, model.answer: a model asked through this arcade,
//!                                       when its owner lets browsers do so: lightmodels.rs)
//!   content {id}                        an inscription's bytes (namesites::content), screened as /content is
//!   site    {path, query}               a name's website file (/site/<name>/<path>, namesites::route), screened
//!   app     {chain, id}                 an app from that chain's arcade ledger (pagechain::content), as /app/ serves it:
//!                                       an app page is code (not screened), anything else is screened
//!   coins   {chain, addresses}          the spendable coins of up to sitesvc's limit of addresses, coins carrying an
//!                                       inscription held back (sitesvc::coins, as website wallets get them)
//!   fee     {chain}                     the chain's fee rate and dust (sitesvc::fee)
//!   git     {path, query, from}         a read of the ARCADE chain's repositories (/r/git/..., arcgit::page_read), its
//!                                       bytes from `from` on, GIT_PART at most: a pack can be bigger than an answer
//!   blobs   {ids}                       many small blobs of them at once (a repository's pack indexes), those held here
//!   faucet  {address}                   a browser user's first ARCADE (arcfaucet::light_ask): asked of the mesh once
//!                                       for an ARCADE address that never had any; answers where it stands
//!   relay   {port}                      offer to relay for other browsers: dialed back from here (relays.rs)
//!   relays  {}                          the browser relays checked here lately
//!   rt.cert {address}                   the words a player's address signs to play through this arcade (realtime::cert)
//!   rt.join {page, game?, room, member, cred?, fast?}
//!                                       a seat in a room for a page of the client's (realtime::join_as): member is
//!                                       an address with its cred, or a guest ("guest-" + 8 hex); never this arcade's
//!                                       own player. A token, me and the members
//!   rt.send {token, data | b64}         a room message (realtime::send: 512 bytes, about 5 a second a player)
//!   rt.lanes {token}                    which players the arcades' fast lane reaches (realtime::fast::lanes)
//!   rt.leave {token}                    the seat let go
//!   send    {chain, hex | blob}         broadcast a signed transaction (sitesvc::broadcast: checked, then relayed); hex
//!                                       *and* a blob: an ARCADE transaction and the bytes of the blob it brings (a
//!                                       profile's picture), MAX_ASK_BLOB at most (send_bringing)
//!
//! Rooms (rt.*, 2026-12-24): a light link holds seats in rooms as an app window does (realtime.rs), at most
//! MAX_SEATS_PER_LINK, each only its own: a token works only on the link that took it. Room events are pushed down the
//! link as they come, `lc rt {token, events, gone?}` (not polled), and fast-lane sends come up unanswered,
//! `lc fast {token, to, data | b64, reliable}` (realtime::fast::send), FAST_PER_SEC at most. A room message (rt.send)
//! isn't counted against ASKS_PER_WINDOW: realtime.rs holds each player to its own rate. The seats go when the link
//! ends, and the room hears them leave.
//!
//! Only a client whose user has a registered @handle is answered (handlegate.rs: it sends the same `op me` proof as
//! arcades do), but for what it takes to get one: `chains`, `coins`, `fee`, `faucet`, `send` and the explorer.tag read.
//!
//! After `lc hi` the link is served by this file's own loop (`serve`): it takes only `lc` questions, the `op me`
//! @handle proof and pings, and is sent none of the arcades' traffic (gossip, holds, rooms). So a light link is never
//! a holder and never dialed back; other arcades are told it is here (browsers.rs), never its address. Its place among the arcades' inbound links is given
//! back (meshsvc::slot_to_light): light clients have their own pool, MAX_LIGHT in all and MAX_LIGHT_PER_IP from one
//! address, so browsers can't fill the places other arcades link into.
//!
//! Limits, per link: ASKS_PER_WINDOW frames (each slice of a question counts) and BYTES_PER_WINDOW of answers per
//! WINDOW. For all light clients together: LIGHT_BYTES_PER_WINDOW of answers, and MESH_PER_WINDOW questions that may
//! be asked on of other arcades (an Explorer read this arcade can't answer itself, content or a site it doesn't
//! hold); beyond that budget a question is answered from what this arcade holds, or refused for a few seconds. So an
//! arcade serving light clients can't be turned into an amplifier aimed at the rest of the mesh.
//!
//! Answers are made on the link's own thread: a slow lookup holds up only that client's link.

use crate::node::Node;
use arcade_mesh::link::{Frame, Link, LinkError};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Light links served at once (beyond: told so, and closed by the client). Their own pool, apart from the arcades'
/// MAX_INBOUND_LINKS (meshsvc.rs).
pub const MAX_LIGHT: usize = 128;
/// Light links from one address.
pub const MAX_LIGHT_PER_IP: usize = 16;
/// Links of one light client at once (one ending, the next begun). Its own links aren't counted against MAX_LIGHT or
/// MAX_LIGHT_PER_IP (one entry each), so without this one key could hold any number of links, each a thread here.
/// (Three: a browser keeps a link of its own for rooms beside its main one, and either can be begun again while the
/// other is up.)
const MAX_LINKS_PER_LIGHT: u32 = 3;
/// Frames of questions one light link may send per WINDOW (each slice of a sliced question counts).
pub const ASKS_PER_WINDOW: u32 = 60;
pub const WINDOW: Duration = Duration::from_secs(10);
/// Answer bytes one light link may be sent per WINDOW (an answer as big as MAX_ANSWER fits).
pub const BYTES_PER_WINDOW: usize = 16 << 20;
/// Answer bytes all light links together may be sent per WINDOW.
pub const LIGHT_BYTES_PER_WINDOW: usize = 64 << 20;
/// Questions from all light links together that may be asked on of other arcades per WINDOW.
pub const MESH_PER_WINDOW: u32 = 40;
/// A question sent in slices (a raw transaction, or the blob a transaction brings): at most this many bytes in all.
pub const MAX_ASK_BLOB: usize = 256 << 10;
/// Nothing heard from a light link for this long: it ends (it pings, or is pinged every 15 s).
const SILENT: Duration = Duration::from_secs(120);
/// An answer: at most this many bytes (JSON after zlib, or content).
pub const MAX_ANSWER: usize = 16 << 20;
/// Bytes of a repository read (`git`) in one answer; the client asks again from where it ended.
pub const GIT_PART: usize = 4 << 20;
/// `git` reads that load a whole file to send a part of it (a release's program or bundle, or any read while the
/// ARCADE chain is only borrowed) running at once for all light clients: the bytes are counted only after the read, so
/// without this every light link could hold a file of tens of MB in memory at the same moment.
const WHOLE_READS: usize = 2;
/// Blobs one `blobs` question may name, the biggest it sends, and the bytes in all.
const BLOBS: usize = 256;
const BLOB_SMALL: usize = 512 << 10;
/// One answer slice (a frame is at most 64 KiB with its head).
const SLICE: usize = 60 * 1024;
/// A transaction's hex in the question itself (bigger ones come as a blob).
const MAX_HEX: usize = 48 * 1024;

struct Light {
    /// Its links here: a client may hold two at once (one ending, the next begun).
    links: u32,
    /// What it said it is ("Arcade Browser 0.1.0"), shown in mesh.overview.
    app: String,
    since: u64,
    /// It asked not to be listed to other arcades (`unlisted` in its `lc hi`): browsers.rs only counts it.
    unlisted: bool,
    ip: Option<IpAddr>,
    window: Instant,
    asks: u32,
    bytes: usize,
    /// A question arriving in slices: (id, head, bytes so far).
    partial: Option<(Value, Value, Vec<u8>)>,
}

fn lights() -> std::sync::MutexGuard<'static, HashMap<String, Light>> {
    static L: OnceLock<Mutex<HashMap<String, Light>>> = OnceLock::new();
    L.get_or_init(Default::default).lock().unwrap()
}

/// The budgets all light links share: (window start, mesh questions, answer bytes).
fn shared() -> std::sync::MutexGuard<'static, (Instant, u32, usize)> {
    static S: OnceLock<Mutex<(Instant, u32, usize)>> = OnceLock::new();
    let mut g = S.get_or_init(|| Mutex::new((Instant::now(), 0, 0))).lock().unwrap();
    if g.0.elapsed() >= WINDOW {
        *g = (Instant::now(), 0, 0);
    }
    g
}

/// One question of a light client may be asked on of other arcades (false: the shared budget is spent).
fn mesh_turn() -> bool {
    let mut g = shared();
    if g.1 >= MESH_PER_WINDOW {
        return false;
    }
    g.1 += 1;
    true
}

/// `n` answer bytes may go to `peer` now: its own allowance and the shared one (both counted when true).
fn take_bytes(peer: &str, n: usize) -> bool {
    let mut l = lights();
    let Some(me) = l.get_mut(peer) else { return false };
    if me.window.elapsed() >= WINDOW {
        me.window = Instant::now();
        me.asks = 0;
        me.bytes = 0;
    }
    let mut g = shared();
    if me.bytes + n > BYTES_PER_WINDOW || g.2 + n > LIGHT_BYTES_PER_WINDOW {
        return false;
    }
    me.bytes += n;
    g.2 += n;
    true
}

/// Whether the link to `peer` is a light client's.
pub fn is_light(peer: &str) -> bool {
    lights().contains_key(peer)
}

/// Light clients linked here now, for mesh.overview: what each said it is, since when, and its proven @handle.
pub fn list() -> Vec<Value> {
    let mut v: Vec<Value> = lights()
        .iter()
        .map(|(id, l)| json!({"node": id, "app": l.app, "since": l.since, "tag": crate::handlegate::proven(id), "unlisted": l.unlisted}))
        .collect();
    v.sort_by_key(|x| x["since"].as_u64().unwrap_or(0));
    v
}

/// One light link of `peer` ended: it stays a light client while it has another.
fn link_down(peer: &str) {
    let mut l = lights();
    if let Some(me) = l.get_mut(peer) {
        me.links = me.links.saturating_sub(1);
        if me.links == 0 {
            l.remove(peer);
        }
    }
}

/// Ends the light link of its peer when dropped, however the link ended.
struct Up(String);

impl Drop for Up {
    fn drop(&mut self) {
        link_down(&self.0);
    }
}

/// The chains this arcade serves a light client, with their tips.
fn chains(node: &Node) -> Value {
    let mut v = Vec::new();
    let tip = |no| node.chain.tip(no).ok().flatten().map(|t| t.height as u64);
    if let Some(h) = tip(node.params.chain_no) {
        v.push(json!({"key": node.params.key, "net": node.params.net, "name": node.params.name, "h": h, "home": true}));
    }
    for r in node.extra.lock().unwrap().values() {
        if node.chain.init_active(r.params.chain_no) {
            continue;
        }
        if let Some(h) = tip(r.params.chain_no) {
            v.push(json!({"key": r.params.key, "net": r.params.net, "name": r.params.name, "h": h}));
        }
    }
    json!(v)
}

/// An `lc` frame on an arcade's link (meshsvc's loop): `hi` makes it a light link (true: hand the link to `serve`);
/// anything else before `hi` is answered "say lc hi first". `ip`: where the inbound link came from (None: not an
/// inbound link, and a light client always links in).
pub fn on_hi(node: &Node, link: &mut Link, f: &Frame, ip: Option<IpAddr>) -> Result<bool, LinkError> {
    if f.head["op"] != "hi" {
        if f.head["op"] == "q" {
            answer(link, &f.head["id"], Err("say lc hi first".into()))?;
        }
        return Ok(false);
    }
    let refuse = |link: &mut Link, why: &str| link.send(&Frame::new(json!({"t": "lc", "op": "hi", "err": why}))).map(|_| false);
    let Some(ip) = ip else { return refuse(link, "light clients link in to an arcade") };
    let peer = link.peer_id.clone();
    {
        let mut l = lights();
        if l.len() >= MAX_LIGHT {
            drop(l);
            return refuse(link, "this arcade serves as many light clients as it can right now: try another");
        }
        if l.values().filter(|x| x.ip == Some(ip)).count() >= MAX_LIGHT_PER_IP {
            drop(l);
            return refuse(link, "too many light clients from your address here: try another arcade");
        }
        if l.get(&peer).is_some_and(|x| x.links >= MAX_LINKS_PER_LIGHT) {
            drop(l);
            return refuse(link, "this light client is linked here twice already");
        }
        let app: String = f.head["app"].as_str().unwrap_or("light client").chars().filter(|c| !c.is_control()).take(64).collect();
        let v: String = f.head["v"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(32).collect();
        let what = format!("{app} {v}").trim().to_string();
        eprintln!("mesh: light client {} linked ({what})", &peer[..peer.len().min(16)]);
        // (Another link of one here already keeps its allowance and since when.)
        let me = l.entry(peer.clone()).or_insert_with(|| Light { links: 0, app: String::new(), since: arcade_app::now(), unlisted: false, ip: None, window: Instant::now(), asks: 0, bytes: 0, partial: None });
        me.links += 1;
        me.app = what;
        me.unlisted = f.head["unlisted"] == true;
        me.ip = Some(ip);
    }
    // If it proved its @handle before saying hi, it was taken for an arcade: not one.
    crate::meshview::forget(&peer);
    // (`serve` ends it.)
    let hi = json!({"t": "lc", "op": "hi", "chains": chains(node), "name": crate::meshsvc::public_name(node), "v": env!("CARGO_PKG_VERSION")});
    link.send(&Frame::new(hi)).inspect_err(|_| link_down(&peer))?;
    Ok(true)
}

/// A light link after its `hi`, until it ends: its questions, its @handle proof (`op me`, as arcades send it) and
/// pings; every other kind of frame is ignored, and nothing of the arcades' own traffic is sent to it.
pub fn serve(node: &Node, link: &mut Link) -> Result<(), LinkError> {
    let peer = link.peer_id.clone();
    let _up = Up(peer.clone());
    // (This link's seats, by its own number: let go however it ends.)
    let n = NEXT_LINK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    LINK_NO.with(|c| c.set(n));
    let _seats = Seats { node, n };
    let mut fast_turns = (FAST_PER_SEC * 2.0, Instant::now());
    let mut heard = Instant::now();
    let mut pinged = Instant::now();
    loop {
        push_rooms(link, n)?;
        if pinged.elapsed() > Duration::from_secs(15) {
            link.send(&Frame::new(json!({"t": "ping", "n": "lc"})))?;
            pinged = Instant::now();
        }
        // (Quick while it holds seats: their events go down as they come.)
        let wait = Duration::from_millis(if has_seats(n) { 20 } else { 500 });
        if !link.ready(wait)? {
            if heard.elapsed() > SILENT {
                return Err(LinkError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, format!("nothing heard for {} s", SILENT.as_secs()))));
            }
            continue;
        }
        let f = match link.recv() {
            Ok(f) => f,
            Err(LinkError::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e),
        };
        heard = Instant::now();
        match f.kind() {
            "ping" => link.send(&Frame::pong(&f))?,
            "op" if f.head["op"] == "me" => crate::handlegate::on_op_me(node, &peer, &f.head),
            "lc" if f.head["op"] == "q" => question(node, link, &f)?,
            "lc" if f.head["op"] == "fast" => fast_frame(node, &f.head, n, &mut fast_turns),
            _ => {}
        }
    }
}

/// A question frame (or a slice of one) from light link `link`.
fn question(node: &Node, link: &mut Link, f: &Frame) -> Result<(), LinkError> {
    let peer = link.peer_id.clone();
    let id = f.head["id"].clone();
    // (A room message has its own limit, realtime.rs's, per player.)
    let free = free_send(&f.head, f.blob.len(), LINK_NO.with(|c| c.get()));
    if !free && !take_turn(&peer) {
        if let Some(me) = lights().get_mut(&peer) {
            me.partial = None;
        }
        return answer(link, &id, Err("too many questions: wait a few seconds".into()));
    }
    // A question in slices: gathered first.
    let (ask, blob) = {
        let mut l = lights();
        let Some(me) = l.get_mut(&peer) else {
            drop(l);
            return answer(link, &id, Err("say lc hi first".into()));
        };
        if f.head["seq"].is_u64() {
            let first = f.head["seq"] == 0;
            let same = me.partial.as_ref().is_some_and(|p| p.0 == id);
            if first {
                me.partial = Some((id.clone(), f.head["ask"].clone(), Vec::new()));
            } else if !same {
                drop(l);
                return answer(link, &id, Err("a slice of a question not begun".into()));
            }
            let p = me.partial.as_mut().unwrap();
            if p.2.len() + f.blob.len() > MAX_ASK_BLOB {
                me.partial = None;
                drop(l);
                return answer(link, &id, Err("the question is too big".into()));
            }
            p.2.extend_from_slice(&f.blob);
            if f.head["end"] != true {
                return Ok(());
            }
            let (_, ask, blob) = me.partial.take().unwrap();
            (ask, blob)
        } else {
            (f.head["ask"].clone(), f.blob.clone())
        }
    };
    match ask_once(node, &peer, &ask, &blob) {
        Ok(Answer::Json(v)) => answer_for(link, &peer, &id, Ok(v)),
        Ok(Answer::Bytes { ctype, bytes, more }) => answer_bytes(link, &peer, &id, &ctype, &bytes, more),
        Err(e) => answer(link, &id, Err(e)),
    }
}

/// Whether a question isn't counted against its link's allowance: a room message sent whole, with no bytes beside it,
/// from a seat link `n` holds (that player's own limit counts it).
fn free_send(head: &Value, blob: usize, n: u64) -> bool {
    head["ask"]["do"] == "rt.send" && head["seq"].is_null() && blob == 0 && n != 0
        && head["ask"]["token"].as_str().is_some_and(|t| seats().get(t).is_some_and(|s| s.0 == n))
}

/// Counts a question against its link's allowance: false when it is used up.
fn take_turn(peer: &str) -> bool {
    let mut l = lights();
    let Some(me) = l.get_mut(peer) else { return false };
    if me.window.elapsed() >= WINDOW {
        me.window = Instant::now();
        me.asks = 0;
        me.bytes = 0;
    }
    me.asks += 1;
    me.asks <= ASKS_PER_WINDOW
}

pub enum Answer {
    Json(Value),
    Bytes { ctype: String, bytes: Vec<u8>, more: Value },
}

/// A place among the WHOLE_READS, given back when dropped.
struct WholeRead;

static WHOLE_NOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl WholeRead {
    fn take() -> Option<WholeRead> {
        use std::sync::atomic::Ordering::SeqCst;
        let mut n = WHOLE_NOW.load(SeqCst);
        while n < WHOLE_READS {
            match WHOLE_NOW.compare_exchange(n, n + 1, SeqCst, SeqCst) {
                Ok(_) => return Some(WholeRead),
                Err(now) => n = now,
            }
        }
        None
    }
}

impl Drop for WholeRead {
    fn drop(&mut self) {
        WHOLE_NOW.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Questions a light client may ask before it proved an @handle: what it takes to get one. Its wallet's coins, the fee
/// and sending the claim, its first ARCADE to pay for it, and whether a name is taken. Everything else needs the proof
/// (handlegate.rs).
fn open_to_all(ask: &Value) -> bool {
    match ask["do"].as_str().unwrap_or("") {
        "chains" | "coins" | "fee" | "faucet" | "send" => true,
        "x" => ask["cmd"] == "explorer.tag",
        _ => false,
    }
}

/// `send` of an ARCADE transaction together with the bytes of the blob it brings: a light client keeps no blobs of its own,
/// so without them every arcade refuses the transaction ("a blob it brings isn't here"). The bytes must be the ones a
/// record of the transaction names; they are held as any waiting blob is, and let go at once when the pool doesn't take
/// the transaction, so nobody can leave bytes here without paying for them.
fn send_bringing(node: &Node, chain: &str, hex_tx: &str, bytes: &[u8]) -> Result<Value, String> {
    let p = crate::chains::find(chain).ok_or_else(|| format!("unknown chain {chain}"))?;
    let net = crate::arcsvc::svc_net().filter(|_| crate::arcsvc::own(p)).ok_or("refused: a transaction that brings a blob goes through an arcade that keeps the ARCADE chain itself")?;
    let raw = hex::decode(hex_tx.trim()).map_err(|_| "hex is not hex".to_string())?;
    let tx = arcade_chain::Tx::parse_with(&raw, &p.format).map_err(|e| format!("not a {} transaction: {e}", p.name))?;
    let id = brings(&net, &tx, bytes).ok_or("refused: those bytes aren't a blob this transaction brings")?;
    let had = crate::arcblob::here(&id);
    let sent = crate::arcsvc::submit(&json!({"hex": hex_tx.trim(), "blobs": [hex::encode(bytes)]}));
    if sent.is_err() && !had {
        // (Not when another transaction brought the same bytes in the meantime: it waits with them.)
        crate::arcsvc::let_go_unless_pooled(&id);
    }
    let r = sent.map_err(|e| format!("refused: {e}"))?;
    let _ = node.app.event("wallet", &format!("pooled ARCADE transaction {} and its blob ({} bytes) for a light client", tx.txid.to_hex(), bytes.len()));
    Ok(json!({"txid": tx.txid.to_hex(), "fee": r["fee"], "size": raw.len(), "pooled": true, "blob": hex::encode(id)}))
}

/// The id of `bytes` when a blob record of `tx` names them.
fn brings(net: &arcade_arc::params::Net, tx: &arcade_chain::Tx, bytes: &[u8]) -> Option<arcade_arc::merkle::Hash> {
    let id = arcade_arc::blob::id_of_bytes(net, bytes);
    arcade_arc::blob::records(tx).iter().any(|r| r.id(net) == id).then_some(id)
}

/// One question from light client `peer` (`blob`: what came with it).
pub fn ask_once(node: &Node, peer: &str, ask: &Value, blob: &[u8]) -> Result<Answer, String> {
    if !open_to_all(ask) && crate::handlegate::proven(peer).is_none() {
        return Err(crate::handlegate::NEED.to_string());
    }
    match ask["do"].as_str().unwrap_or("") {
        "chains" => Ok(Answer::Json(chains(node))),
        d if d.starts_with("rt.") => rt(node, peer, ask).map(Answer::Json),
        "x" => {
            let cmd = ask["cmd"].as_str().unwrap_or("");
            if crate::lightmodels::READS.contains(&cmd) {
                return crate::lightmodels::read(node, peer, cmd, &ask["req"]).map(Answer::Json);
            }
            if !crate::explorer::FORWARDABLE.contains(&cmd) {
                return Err("not an explorer read".into());
            }
            let mut req = if ask["req"].is_object() { ask["req"].clone() } else { json!({}) };
            if let Some(c) = ask["chain"].as_str() {
                req["chain"] = json!(c);
            }
            // Pictures as links (/content ids), never inlined: the client fetches what it shows (explorer::addr).
            req["img"] = json!("links");
            // Answered from what this arcade holds, as arcades' own forwarded reads are (shares.rs `x`); asked on of
            // other arcades only when that fails, within the budget all light clients share.
            req["local"] = json!(true);
            let read = |req: &Value| crate::explorer::handle_for(node, cmd, req, crate::explorer::To::Client);
            match read(&req) {
                Err(e) if mesh_turn() => {
                    req["local"] = json!(false);
                    read(&req).map_err(|_| e)
                }
                r => r,
            }
            .map(Answer::Json)
        }
        "content" => {
            let id = ask["id"].as_str().unwrap_or("").trim().to_lowercase();
            if id.is_empty() || id.len() > 80 {
                return Err("id required (an inscription id)".into());
            }
            // Held here, else asked on of the mesh within the shared budget.
            let (ctype, bytes, vouched) = match crate::namesites::content(node, &id, false) {
                Some(c) => c,
                None if mesh_turn() => crate::namesites::content(node, &id, true).ok_or("no arcade on the mesh has that inscription")?,
                None => return Err("not held here, and this arcade is asking the mesh for as much as it can: try again in a few seconds".into()),
            };
            let vouched = format!("{vouched:?}");
            screen(node, &ctype, bytes, json!({"vouched": vouched}))
        }
        "site" => {
            let path = ask["path"].as_str().unwrap_or("");
            if !(path.starts_with("/site/") || path.starts_with("/lib/")) || path.len() > 2048 {
                return Err("path must be /site/<name>/... or /lib/...".into());
            }
            let q = ask["query"].as_object().cloned().unwrap_or_default();
            // A site's files may come from the mesh: each counts against the shared budget.
            if !mesh_turn() {
                return Err("this arcade is asking the mesh for as much as it can: try again in a few seconds".into());
            }
            let r = crate::namesites::route(node, path, &q).ok_or("no such site")?;
            let more = json!({"code": r.code, "location": r.location});
            if r.code >= 300 {
                return Ok(Answer::Bytes { ctype: r.ctype.to_string(), bytes: r.body, more });
            }
            screen(node, r.ctype, r.body, more)
        }
        "app" => {
            let cp = crate::chains::find(ask["chain"].as_str().unwrap_or("")).ok_or("unknown chain")?;
            let id = ask["id"].as_str().unwrap_or("").trim().to_lowercase();
            if id.is_empty() || id.len() > 80 {
                return Err("id required (the app's txid)".into());
            }
            let c = crate::pagechain::content(node, cp, &id)?;
            let ctype = if c.0.is_empty() { "application/octet-stream".to_string() } else { c.0.clone() };
            if ctype.trim_start().to_ascii_lowercase().starts_with("text/html") {
                return Ok(Answer::Bytes { ctype, bytes: c.2.clone(), more: json!({}) });
            }
            screen(node, &ctype, c.2.clone(), json!({}))
        }
        "git" => {
            let path = ask["path"].as_str().unwrap_or("");
            if !path.starts_with("/r/git/") || path.len() > 2048 {
                return Err("path must be /r/git/...".into());
            }
            let q = ask["query"].as_object().cloned().unwrap_or_default();
            let from = ask["from"].as_u64().unwrap_or(0);
            let release = path.starts_with("/r/git/release-file/") || path.starts_with("/r/git/blob/release-");
            let whole = release || crate::arcsvc::defined().is_some_and(|p| !crate::arcsvc::runs(p));
            let _slot = if whole { Some(WholeRead::take().ok_or("this arcade is reading as many whole files for light clients as it can: try again in a few seconds")?) } else { None };
            let a = crate::arcgit::part(node, path, &q, from, GIT_PART, mesh_turn)?;
            // A release's files are read from disk whole for each part of them, so each part counts as 1 MB at least.
            let floor = if release { (a.size / 16).max(1 << 20) as usize } else { 0 };
            if floor > a.body.len() && !take_bytes(peer, floor - a.body.len()) {
                return Err(BUSY.into());
            }
            Ok(Answer::Bytes { ctype: a.ctype.to_string(), bytes: a.body, more: json!({"code": a.code, "gzip": a.gzip, "size": a.size, "from": from}) })
        }
        "blobs" => {
            let ids = ask["ids"].as_array().filter(|a| a.len() <= BLOBS).ok_or("ids required, 256 at most")?;
            let (mut sizes, mut bytes) = (Vec::new(), Vec::new());
            for id in ids {
                // null: not here, too big or no room left. The client asks for it by itself (git).
                let b = id.as_str().and_then(|id| crate::arcgit::small_blob(id, BLOB_SMALL.min(GIT_PART - bytes.len())));
                sizes.push(b.as_ref().map_or(Value::Null, |b| json!(b.len())));
                bytes.extend(b.unwrap_or_default());
            }
            Ok(Answer::Bytes { ctype: "application/octet-stream".into(), bytes, more: json!({"sizes": sizes}) })
        }
        "coins" => {
            let chain = ask["chain"].as_str().ok_or("chain required")?;
            crate::sitesvc::coins(node, &json!({"chain": chain, "addresses": ask["addresses"]})).map(Answer::Json)
        }
        "fee" => {
            let chain = ask["chain"].as_str().ok_or("chain required")?;
            crate::sitesvc::fee(node, &json!({"chain": chain})).map(Answer::Json)
        }
        // Browser relays (relays.rs): offer to pass other browsers' links on; the relays checked here.
        "relay" => {
            let ip = lights().get(peer).and_then(|l| l.ip);
            crate::relays::offer(node, peer, ip, ask["port"].as_u64().ok_or("port required")?).map(Answer::Json)
        }
        "relays" => Ok(Answer::Json(crate::relays::list(peer))),
        "faucet" => crate::arcfaucet::light_ask(node, ask["address"].as_str().ok_or("address required (the ARCADE address)")?).map(Answer::Json),
        "send" => {
            let chain = ask["chain"].as_str().ok_or("chain required")?;
            let hex_tx = match ask["hex"].as_str() {
                Some(h) if h.len() <= MAX_HEX && !blob.is_empty() => return send_bringing(node, chain, h, blob).map(Answer::Json),
                Some(h) if h.len() <= MAX_HEX => h.to_string(),
                Some(_) => return Err("a big transaction comes as a blob".into()),
                None if !blob.is_empty() => hex::encode(blob),
                None => return Err("hex or a blob required (the signed transaction)".into()),
            };
            crate::sitesvc::broadcast(node, &json!({"chain": chain, "hex": hex_tx})).map(Answer::Json)
        }
        // This arcade's registrar stamp on a D:// record its author signed, or on a paid action the client builds: what
        // dogefeed.stamp and dogefeed.sign_action answer a website. Both pay this arcade's fee address.
        "stamp" => crate::dproto::stamp(node, &json!({"chain": ask["chain"], "record": ask["record"]})).map(Answer::Json),
        "act_stamp" => crate::dproto::sign_action(node, ask).map(Answer::Json),
        _ => Err("unknown question".into()),
    }
}

/// Content for another computer, as /content serves it to one: screened first.
fn screen(node: &Node, ctype: &str, bytes: Vec<u8>, mut more: Value) -> Result<Answer, String> {
    match crate::screening::gate(node, false, false, ctype, &bytes) {
        crate::screening::Gate::Show => Ok(Answer::Bytes { ctype: ctype.to_string(), bytes, more }),
        crate::screening::Gate::Cover { ctype, body, why } => {
            more["screening"] = json!(why);
            Ok(Answer::Bytes { ctype: ctype.to_string(), bytes: body, more })
        }
        crate::screening::Gate::Refuse => Err("this arcade's screening refused to show this content".into()),
    }
}

// ---------------- rooms (rt.*) ----------------

/// Seats one light link holds at once.
pub const MAX_SEATS_PER_LINK: usize = 8;
/// Fast-lane sends a light link may make a second (twice that at once).
const FAST_PER_SEC: f64 = 40.0;

static NEXT_LINK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
thread_local! {
    /// The light link this thread serves (0: none): `serve` runs a link's questions on its own thread.
    static LINK_NO: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The seats of light links: token -> the link that took it, and the client at its end.
fn seats() -> std::sync::MutexGuard<'static, HashMap<String, (u64, String)>> {
    static S: OnceLock<Mutex<HashMap<String, (u64, String)>>> = OnceLock::new();
    S.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn seats_of(n: u64) -> Vec<String> {
    seats().iter().filter(|(_, l)| l.0 == n).map(|(t, _)| t.clone()).collect()
}

fn has_seats(n: u64) -> bool {
    seats().values().any(|l| l.0 == n)
}

/// A light link's seats, let go when it ends (the room hears them leave).
struct Seats<'a> {
    node: &'a Node,
    n: u64,
}

impl Drop for Seats<'_> {
    fn drop(&mut self) {
        for tok in seats_of(self.n) {
            seats().remove(&tok);
            let _ = crate::realtime::leave(self.node, &tok);
        }
        LINK_NO.with(|c| c.set(0));
    }
}

/// A room question from the light link this thread serves.
fn rt(node: &Node, peer: &str, ask: &Value) -> Result<Value, String> {
    let n = LINK_NO.with(|c| c.get());
    if n == 0 {
        return Err("rooms are only over a light link".into());
    }
    let s = |k: &str| ask[k].as_str().unwrap_or("").to_string();
    let mine = |tok: &str| seats().get(tok).is_some_and(|s| s.0 == n);
    match ask["do"].as_str().unwrap_or("") {
        "rt.cert" => crate::realtime::cert(node, &s("address")),
        "rt.join" => {
            if seats_of(n).len() >= MAX_SEATS_PER_LINK {
                return Err(format!("at most {MAX_SEATS_PER_LINK} rooms at once over one link"));
            }
            let (page, member) = (s("page"), s("member"));
            if page.is_empty() {
                return Err("page required".into());
            }
            // (Never this arcade's own player: a client plays as itself.)
            if member.is_empty() {
                return Err("member required: an address with its cred, or a guest (\"guest-\" + 8 hex)".into());
            }
            // This arcade's own player is nobody's; a player here already is only their own client's (another link of it
            // may take over: realtime::join_from).
            if crate::realtime::is_own_player(node, &member) {
                return Err("that is this arcade's own player".into());
            }
            let cred = Some(ask["cred"].clone()).filter(|c| !c.is_null());
            let mut j = crate::realtime::join_from(node, &page, &s("game"), &s("room"), Some((member, cred)), Some(peer))?;
            let tok = j["token"].as_str().unwrap_or("").to_string();
            if ask["fast"] == true {
                crate::realtime::fast::want_fast(&tok);
                j["fast"] = json!(true);
            }
            seats().insert(tok, (n, peer.to_string()));
            Ok(j)
        }
        "rt.send" => {
            let tok = s("token");
            if !mine(&tok) {
                return Err("join the room first".into());
            }
            crate::realtime::send(node, &tok, ask["data"].as_str(), ask["b64"].as_str())
        }
        "rt.lanes" => {
            let tok = s("token");
            if !mine(&tok) {
                return Err("join the room first".into());
            }
            crate::realtime::fast::lanes(node, &tok)
        }
        "rt.leave" => {
            let tok = s("token");
            if mine(&tok) {
                seats().remove(&tok);
                crate::realtime::leave(node, &tok)?;
            }
            Ok(json!({}))
        }
        _ => Err("room questions are rt.cert, rt.join, rt.send, rt.lanes and rt.leave".into()),
    }
}

/// The events waiting for link `n`'s seats, one frame a seat; a seat the room let go says `gone` (and is forgotten).
fn room_pushes(n: u64) -> Vec<Value> {
    let mut out = Vec::new();
    for tok in seats_of(n) {
        let Ok(v) = crate::realtime::poll(&tok, 0) else { continue };
        let gone = v["gone"] == true;
        if gone {
            seats().remove(&tok);
        }
        let events = v["events"].as_array().cloned().unwrap_or_default();
        if events.is_empty() && !gone {
            continue;
        }
        out.push(json!({"t": "lc", "op": "rt", "token": tok, "events": events, "gone": gone}));
    }
    out
}

fn push_rooms(link: &mut Link, n: u64) -> Result<(), LinkError> {
    for f in room_pushes(n) {
        link.send(&Frame::new(f))?;
    }
    Ok(())
}

/// A fast-lane send from link `n` (unanswered: many a second), within its FAST_PER_SEC.
fn fast_frame(node: &Node, h: &Value, n: u64, turns: &mut (f64, Instant)) {
    let now = Instant::now();
    turns.0 = (turns.0 + now.duration_since(turns.1).as_secs_f64() * FAST_PER_SEC).min(FAST_PER_SEC * 2.0);
    turns.1 = now;
    if turns.0 < 1.0 {
        return;
    }
    turns.0 -= 1.0;
    let tok = h["token"].as_str().unwrap_or("");
    if seats().get(tok).is_none_or(|s| s.0 != n) {
        return;
    }
    let to: Vec<String> = h["to"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).take(64).collect()).unwrap_or_default();
    let _ = crate::realtime::fast::send(node, tok, h["data"].as_str(), h["b64"].as_str(), &to, h["reliable"] == true);
}

/// An error answer (or a short one: no byte budget is counted for an error).
fn answer(link: &mut Link, id: &Value, r: Result<Value, String>) -> Result<(), LinkError> {
    match r {
        Err(e) => link.send(&Frame::new(json!({"t": "lc", "op": "a", "id": id, "err": e}))),
        Ok(v) => link.send(&Frame::new(json!({"t": "lc", "op": "a", "id": id, "result": v}))),
    }
}

const BUSY: &str = "this arcade has sent you (or light clients) as much as it can for now: try again in a few seconds";

/// A JSON answer to light link `peer`, counted against its byte budgets.
fn answer_for(link: &mut Link, peer: &str, id: &Value, r: Result<Value, String>) -> Result<(), LinkError> {
    let v = match r {
        Err(e) => return answer(link, id, Err(e)),
        Ok(v) => v,
    };
    let text = v.to_string();
    if text.len() <= 40 * 1024 {
        if !take_bytes(peer, text.len()) {
            return answer(link, id, Err(BUSY.into()));
        }
        return link.send(&Frame::new(json!({"t": "lc", "op": "a", "id": id, "result": v})));
    }
    // Big: zlib JSON in slices.
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    std::io::Write::write_all(&mut z, text.as_bytes()).map_err(LinkError::Io)?;
    let data = z.finish().map_err(LinkError::Io)?;
    if data.len() > MAX_ANSWER {
        return answer(link, id, Err("the answer is too big".into()));
    }
    if !take_bytes(peer, data.len()) {
        return answer(link, id, Err(BUSY.into()));
    }
    slices(link, id, &data, json!({"z": true}))
}

fn answer_bytes(link: &mut Link, peer: &str, id: &Value, ctype: &str, bytes: &[u8], more: Value) -> Result<(), LinkError> {
    if bytes.len() > MAX_ANSWER {
        return answer(link, id, Err("the content is too big".into()));
    }
    if !take_bytes(peer, bytes.len()) {
        return answer(link, id, Err(BUSY.into()));
    }
    let mut first = json!({"ctype": ctype, "len": bytes.len()});
    if let (Value::Object(m), Value::Object(a)) = (more, &mut first) {
        for (k, v) in m {
            a.insert(k, v);
        }
    }
    slices(link, id, bytes, first)
}

/// `data` as answer frames: the first carries `first` (what the answer is), each a slice of the bytes.
fn slices(link: &mut Link, id: &Value, data: &[u8], first: Value) -> Result<(), LinkError> {
    let mut at = 0;
    let mut seq = 0u64;
    loop {
        let end = (at + SLICE).min(data.len());
        let mut head = json!({"t": "lc", "op": "a", "id": id, "seq": seq, "end": end == data.len()});
        if seq == 0 {
            head["what"] = first.clone();
        }
        let mut f = Frame::new(head);
        f.blob = data[at..end].to_vec();
        link.send(&f)?;
        if end == data.len() {
            return Ok(());
        }
        at = end;
        seq += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_mesh::link::Link;
    use ed25519_dalek::SigningKey;

    /// Questions as light link `n` asks them (its thread's number set, as `serve` does).
    fn as_link(node: &Node, n: u64, peer: &str, ask: Value) -> Result<Value, String> {
        LINK_NO.with(|c| c.set(n));
        let r = match ask_once(node, peer, &ask, &[]) {
            Ok(Answer::Json(v)) => Ok(v),
            Ok(_) => Err("bytes".into()),
            Err(e) => Err(e),
        };
        LINK_NO.with(|c| c.set(0));
        r
    }

    fn events_of(n: u64, tok: &str) -> Vec<Value> {
        room_pushes(n).into_iter().filter(|f| f["token"] == tok).flat_map(|f| f["events"].as_array().cloned().unwrap_or_default()).collect()
    }

    #[test]
    fn rooms_over_light_links() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        let (pa, pb) = ("test-rooms-light-a", "test-rooms-light-b");
        let (na, nb) = (900_001, 900_002);
        // An @handle first, as for every read past getting one.
        assert_eq!(as_link(node, na, pa, json!({"do": "rt.join", "page": "pg", "room": "r", "member": "guest-0000000a"})).unwrap_err(), crate::handlegate::NEED);
        crate::handlegate::set_proven(pa, "tester-a");
        crate::handlegate::set_proven(pb, "tester-b");
        // Only over a light link, and never as this arcade's own player.
        assert_eq!(as_link(node, 0, pa, json!({"do": "rt.join", "page": "pg", "room": "r", "member": "guest-0000000a"})).unwrap_err(), "rooms are only over a light link");
        assert!(as_link(node, na, pa, json!({"do": "rt.join", "page": "pg", "room": "r"})).unwrap_err().starts_with("member required"));
        // A member that isn't a guest needs a cred that vouches for it.
        assert!(as_link(node, na, pa, json!({"do": "rt.join", "page": "pg", "room": "r", "member": "notaguest"})).is_err());
        // Two links, two guests, one room: each sees the other.
        let a = as_link(node, na, pa, json!({"do": "rt.join", "page": "pg", "game": "demo.game", "room": "world-1", "member": "guest-0000000a", "fast": true})).unwrap();
        let ta = a["token"].as_str().unwrap().to_string();
        assert_eq!((a["fast"].clone(), a["me"]["id"].clone(), a["me"]["guest"].clone()), (json!(true), json!("guest-0000000a"), json!(true)));
        let b = as_link(node, nb, pb, json!({"do": "rt.join", "page": "pg", "game": "demo.game", "room": "world-1", "member": "guest-0000000b", "fast": true})).unwrap();
        let tb = b["token"].as_str().unwrap().to_string();
        assert_eq!(b["members"].as_array().unwrap().len(), 2, "{}", b);
        assert!(events_of(na, &ta).iter().any(|e| e["type"] == "join" && e["member"]["id"] == "guest-0000000b"), "a hears b arrive");
        // A seat somebody else's client holds isn't taken by naming its player; another link of the same client is let.
        assert!(as_link(node, nb, pb, json!({"do": "rt.join", "page": "pg", "room": "elsewhere", "member": "guest-0000000a"})).unwrap_err().contains("from somewhere else"));
        let again = as_link(node, 900_003, pa, json!({"do": "rt.join", "page": "pg", "room": "elsewhere", "member": "guest-0000000a"})).unwrap();
        as_link(node, 900_003, pa, json!({"do": "rt.leave", "token": again["token"]})).unwrap();
        // Nor does a window, page or program here share a seat a light link holds (another room is open to it); and the
        // other way round.
        let here = |room: &str, who: &str| crate::realtime::join_as(node, "pg", "demo.game", room, Some((who.into(), None)));
        assert!(here("world-1", "guest-0000000a").unwrap_err().contains("from somewhere else"));
        let other = here("elsewhere", "guest-0000000a").unwrap();
        crate::realtime::leave(node, other["token"].as_str().unwrap()).unwrap();
        let c = here("world-1", "guest-0000000c").unwrap();
        assert!(as_link(node, na, pa, json!({"do": "rt.join", "page": "pg", "room": "elsewhere", "member": "guest-0000000c"})).unwrap_err().contains("from somewhere else"));
        let c2 = here("world-1", "guest-0000000c").unwrap();
        for j in [&c, &c2] {
            crate::realtime::leave(node, j["token"].as_str().unwrap()).unwrap();
        }
        events_of(na, &ta);
        // Only a whole message from a seat of this link is free of the link's allowance.
        let say = |tok: &str| json!({"ask": {"do": "rt.send", "token": tok, "data": "x"}});
        let mut sliced = say(&ta);
        sliced["seq"] = json!(0);
        assert!(free_send(&say(&ta), 0, na) && !free_send(&say(&ta), 1, na) && !free_send(&sliced, 0, na));
        assert!(!free_send(&say(&tb), 0, na) && !free_send(&say("made-up"), 0, na) && !free_send(&json!({"ask": {"do": "x"}}), 0, na));
        // A token works only on the link that took it.
        assert_eq!(as_link(node, na, pa, json!({"do": "rt.send", "token": tb, "data": "x"})).unwrap_err(), "join the room first");
        assert_eq!(as_link(node, na, pa, json!({"do": "rt.lanes", "token": tb})).unwrap_err(), "join the room first");
        as_link(node, na, pa, json!({"do": "rt.leave", "token": tb})).unwrap();
        // A message: pushed to the other, not back to the sender.
        as_link(node, nb, pb, json!({"do": "rt.send", "token": tb, "data": "{\"hi\":1}"})).unwrap();
        let got = events_of(na, &ta);
        assert!(got.iter().any(|e| e["type"] == "message" && e["data"] == "{\"hi\":1}" && e["member"]["id"] == "guest-0000000b"), "{got:?}");
        assert!(events_of(nb, &tb).iter().all(|e| e["type"] != "message"));
        // A fast send from b reaches a, who plays through the same arcade.
        let mut turns = (FAST_PER_SEC * 2.0, Instant::now());
        fast_frame(node, &json!({"token": tb, "to": ["guest-0000000a"], "data": "p1"}), nb, &mut turns);
        let got = events_of(na, &ta);
        assert!(got.iter().any(|e| e["type"] == "fast" && e["member"]["id"] == "guest-0000000b"), "{got:?}");
        // Not from a link that doesn't hold the seat, and not past its rate.
        fast_frame(node, &json!({"token": tb, "to": ["guest-0000000a"], "data": "p2"}), na, &mut turns);
        assert!(events_of(na, &ta).iter().all(|e| e["type"] != "fast"));
        let mut none = (0.0, Instant::now());
        fast_frame(node, &json!({"token": tb, "to": ["guest-0000000a"], "data": "p3"}), nb, &mut none);
        assert!(events_of(na, &ta).iter().all(|e| e["type"] != "fast"));
        // The lanes, for the page's peer states.
        assert!(as_link(node, na, pa, json!({"do": "rt.lanes", "token": ta})).is_ok());
        // b's link ends: its seat goes, and a hears b leave.
        drop(Seats { node, n: nb });
        assert!(!has_seats(nb));
        assert!(events_of(na, &ta).iter().any(|e| e["type"] == "leave" && e["member"]["id"] == "guest-0000000b"), "a hears b leave");
        let b = here("world-1", "guest-0000000b").expect("free again");
        crate::realtime::leave(node, b["token"].as_str().unwrap()).unwrap();
        // At most MAX_SEATS_PER_LINK seats a link.
        for i in 1..MAX_SEATS_PER_LINK {
            as_link(node, na, pa, json!({"do": "rt.join", "page": "pg", "room": format!("more-{i}"), "member": "guest-0000000a"})).unwrap();
        }
        assert!(as_link(node, na, pa, json!({"do": "rt.join", "page": "pg", "room": "one-too-many", "member": "guest-0000000a"})).unwrap_err().starts_with("at most"));
        // The cert's words, for an address of this arcade's chain.
        assert!(as_link(node, na, pa, json!({"do": "rt.cert", "address": "nope"})).is_err());
        drop(Seats { node, n: na });
        assert!(!has_seats(na));
    }

    fn fresh(peer: &str, ip: &str) -> Light {
        let _ = peer;
        Light { links: 1, app: "Arcade Browser 0.1.0".into(), since: 1, unlisted: false, ip: Some(ip.parse().unwrap()), window: Instant::now(), asks: 0, bytes: 0, partial: None }
    }

    #[test]
    fn a_light_link_is_held_to_its_allowance() {
        let peer = "test-light-allowance";
        lights().insert(peer.into(), fresh(peer, "203.0.113.50"));
        for _ in 0..ASKS_PER_WINDOW {
            assert!(take_turn(peer));
        }
        assert!(!take_turn(peer), "one more in the same window is refused");
        lights().get_mut(peer).unwrap().window = Instant::now() - WINDOW;
        assert!(take_turn(peer), "a new window starts over");
        assert!(take_bytes(peer, BYTES_PER_WINDOW), "a whole allowance of bytes");
        assert!(!take_bytes(peer, 1), "and not a byte more in that window");
        assert!(list().iter().any(|c| c["node"] == peer && c["app"] == "Arcade Browser 0.1.0"), "listed by what it said it is");
        link_down(peer);
        assert!(!is_light(peer));
        assert!(!take_turn(peer), "no hi, no questions");
    }

    #[test]
    fn the_mesh_budget_is_shared_by_all_light_clients() {
        let mut n = 0;
        while mesh_turn() {
            n += 1;
            assert!(n <= MESH_PER_WINDOW, "the budget ends");
        }
        assert!(!mesh_turn());
        shared().0 = Instant::now() - WINDOW;
        assert!(mesh_turn(), "a new window starts over");
    }

    /// A browser's post is stamped as a website's is: only with the author's own signature on it, and only for a client
    /// with a registered @handle.
    #[test]
    fn a_light_client_gets_a_post_stamped() {
        // (Its own arcade: the shared one has no wallet, and other tests count on that.)
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        node.app.create_wallet(None).unwrap();
        let f = crate::dproto::feed("doge").unwrap();
        let sk = arcade_wallet::SecretKey::from_slice(&[7; 32]).unwrap();
        let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk);
        let addr = arcade_ledger::address::base58check(f.params().p2pkh_version, &arcade_ledger::address::hash160(&pk.serialize()));
        let mut rec = json!({"p": "D://", "v": 1, "b": {"mime": "text/markdown", "text": "gm"}, "map": {"app": f.app, "type": "post", "ts": 1_800_000_000_000u64}, "aip": {"alg": f.alg, "addr": addr}});
        rec["aip"]["sig"] = json!(arcade_wallet::keys::signmessage(&sk, f.magic, &crate::dproto::signed_string(&rec)));
        let ask = json!({"do": "stamp", "chain": "doge", "record": rec});
        let peer = "5a".repeat(32);
        assert!(ask_once(node, &peer, &ask, &[]).is_err_and(|e| e == crate::handlegate::NEED));
        crate::handlegate::set_proven(&peer, "poster");
        let stamped = |ask: &Value| match ask_once(node, &peer, ask, &[]) {
            Ok(Answer::Json(v)) => v,
            Ok(_) => panic!("not JSON"),
            Err(e) => panic!("{e}"),
        };
        let v = stamped(&ask);
        let (own, _) = crate::dproto::own(node, f).unwrap();
        assert!(v["att"]["kid"] == own.kid && v["fee_address"] == own.fee_address);
        assert!(arcade_wallet::keys::verifymessage(&own.address, v["att"]["sig"].as_str().unwrap(), f.magic, &crate::dproto::att_message(&v["record"])));
        let mut other = ask.clone();
        other["record"]["b"]["text"] = json!("gm, changed");
        assert!(ask_once(node, &peer, &other, &[]).is_err(), "not what its author signed");
        let like = json!({"do": "act_stamp", "chain": "doge", "op": "like", "target": format!("{}i0", "ab".repeat(32)), "inputs": [{"txid": "cd".repeat(32), "vout": 1}],
            "recipient": {"address": addr, "value": 80_000_000}, "fee": {"value": 10_000_000}});
        let v = stamped(&like);
        assert!(v["data"].as_str().is_some_and(|d| d.len() == 160 && d.starts_with("443a2f2f11")) && v["fee_address"] == own.fee_address);
    }

    #[test]
    fn without_a_handle_only_what_it_takes_to_get_one_is_open() {
        for ask in [json!({"do": "chains"}), json!({"do": "coins"}), json!({"do": "fee"}), json!({"do": "faucet"}), json!({"do": "send"}), json!({"do": "x", "cmd": "explorer.tag"})] {
            assert!(open_to_all(&ask), "{ask}");
        }
        for ask in [json!({"do": "x", "cmd": "explorer.summary"}), json!({"do": "x", "cmd": "explorer.inscriptions"}), json!({"do": "x"}), json!({"do": "content"}), json!({"do": "site"}), json!({"do": "app"}), json!({"do": "git"}), json!({"do": "blobs"}), json!({})] {
            assert!(!open_to_all(&ask), "{ask}");
        }
    }

    #[test]
    fn whole_file_reads_run_two_at_a_time() {
        let (a, b) = (WholeRead::take(), WholeRead::take());
        assert!(a.is_some() && b.is_some());
        assert!(WholeRead::take().is_none(), "a third waits");
        drop(a);
        assert!(WholeRead::take().is_some(), "its place given back");
    }

    #[test]
    fn a_client_stays_while_it_has_another_link() {
        let peer = "test-light-two-links";
        lights().insert(peer.into(), Light { links: 2, ..fresh(peer, "203.0.113.51") });
        link_down(peer);
        assert!(is_light(peer) && take_turn(peer), "its other link is still served");
        link_down(peer);
        assert!(!is_light(peer));
    }

    /// Reads one answer to question `id` (slices gathered): Ok(result or bytes) or Err(err).
    fn read_answer(link: &mut Link, id: u64) -> Result<(Value, Vec<u8>), String> {
        let mut what = Value::Null;
        let mut bytes = Vec::new();
        loop {
            let f = link.recv().unwrap();
            if f.kind() == "ping" {
                link.send(&Frame::pong(&f)).unwrap();
                continue;
            }
            if f.kind() != "lc" || f.head["op"] != "a" || f.head["id"] != id {
                continue;
            }
            if let Some(e) = f.head["err"].as_str() {
                return Err(e.to_string());
            }
            if !f.head["seq"].is_u64() {
                return Ok((f.head["result"].clone(), Vec::new()));
            }
            if f.head["seq"] == 0 {
                what = f.head["what"].clone();
            }
            bytes.extend_from_slice(&f.blob);
            if f.head["end"] == true {
                return Ok((what, bytes));
            }
        }
    }

    /// A light client over a real link: hi, a chain read, an index read refused without a proven handle, a sliced
    /// question, the per-link allowance, and arcade frames from it ignored (the link stays up and answers pings).
    #[test]
    fn a_light_client_over_a_link() {
        let t = crate::sitesvc::tests::setup();
        let net = t.p.net;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::scope(|sc| {
            sc.spawn(|| {
                let (s, from) = l.accept().unwrap();
                let mut link = Link::handshake(s, net, &SigningKey::from_bytes(&[3; 32]), false, None).unwrap();
                // As meshsvc's loop does: frames before hi are answered "say lc hi first", hi hands the link over.
                loop {
                    let f = link.recv().unwrap();
                    if f.kind() == "lc" && on_hi(&t.node, &mut link, &f, Some(from.ip())).unwrap() {
                        break;
                    }
                }
                let _ = serve(&t.node, &mut link);
            });
            let mut c = Link::dial(&addr, net, &SigningKey::from_bytes(&[4; 32]), None).unwrap();
            // Before hi: refused.
            c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 1, "ask": {"do": "chains"}}))).unwrap();
            assert_eq!(read_answer(&mut c, 1).unwrap_err(), "say lc hi first");
            c.send(&Frame::new(json!({"t": "lc", "op": "hi", "app": "Arcade Browser", "v": "0.1.0"}))).unwrap();
            let hi = loop {
                let f = c.recv().unwrap();
                if f.kind() == "lc" && f.head["op"] == "hi" {
                    break f;
                }
            };
            assert!(hi.head["err"].is_null(), "{}", hi.head);
            assert!(hi.head["chains"].as_array().is_some_and(|a| !a.is_empty()), "the home chain at least: {}", hi.head);
            let me = SigningKey::from_bytes(&[4; 32]);
            let me_id = hex::encode(me.verifying_key().to_bytes());
            assert!(list().iter().any(|x| x["node"] == me_id.as_str() && x["app"] == "Arcade Browser 0.1.0"), "listed in mesh.overview's light_clients");
            // Arcade traffic from a light link is ignored; the link stays and answers.
            c.send(&Frame::new(json!({"t": "sh", "op": "hold", "nets": {}}))).unwrap();
            c.send(&Frame::new(json!({"t": "ping", "n": "x"}))).unwrap();
            let pong = loop {
                let f = c.recv().unwrap();
                if f.kind() == "pong" {
                    break f;
                }
            };
            assert_eq!(pong.head["n"], "x");
            // A chain read and the fee, answered.
            c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 2, "ask": {"do": "chains"}}))).unwrap();
            assert!(read_answer(&mut c, 2).unwrap().0.is_array());
            // An index read with no proven @handle: refused as for arcades.
            c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 3, "ask": {"do": "x", "cmd": "explorer.inscriptions", "chain": t.p.key, "req": {}}}))).unwrap();
            assert_eq!(read_answer(&mut c, 3).unwrap_err(), crate::handlegate::NEED);
            c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 30, "ask": {"do": "x", "cmd": "explorer.summary", "chain": t.p.key, "req": {}}}))).unwrap();
            assert_eq!(read_answer(&mut c, 30).unwrap_err(), crate::handlegate::NEED);
            // The rest with one.
            crate::handlegate::set_proven(&me_id, "tester");
            // Not an explorer read at all.
            c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 4, "ask": {"do": "x", "cmd": "wallet.send", "req": {}}}))).unwrap();
            assert_eq!(read_answer(&mut c, 4).unwrap_err(), "not an explorer read");
            // Repositories: only /r/git/ reads; many small blobs at once, null for those not here.
            c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 40, "ask": {"do": "git", "path": "/r/wallet"}}))).unwrap();
            assert_eq!(read_answer(&mut c, 40).unwrap_err(), "path must be /r/git/...");
            c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 41, "ask": {"do": "git", "path": "/r/git/nothing"}}))).unwrap();
            let (what, body) = read_answer(&mut c, 41).unwrap();
            assert_eq!((what["code"].as_u64(), what["size"].as_u64()), (Some(404), Some(body.len() as u64)));
            c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 42, "ask": {"do": "git", "path": "/r/git/nothing", "from": 10}}))).unwrap();
            assert_eq!(read_answer(&mut c, 42).unwrap().1, body[10..], "from where it ended");
            c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 43, "ask": {"do": "blobs", "ids": ["00".repeat(32), "x"]}}))).unwrap();
            assert_eq!(read_answer(&mut c, 43).unwrap().0["sizes"], json!([null, null]));
            // A transaction sent as a blob in two slices (not a valid one: the broadcast check answers).
            let mut f = Frame::new(json!({"t": "lc", "op": "q", "id": 5, "seq": 0, "ask": {"do": "send", "chain": t.p.key}}));
            f.blob = vec![1, 2, 3];
            c.send(&f).unwrap();
            let mut f = Frame::new(json!({"t": "lc", "op": "q", "id": 5, "seq": 1, "end": true}));
            f.blob = vec![4, 5];
            c.send(&f).unwrap();
            assert!(read_answer(&mut c, 5).is_err(), "a bad transaction is refused by the broadcast check");
            // Too big a sliced question.
            let mut f = Frame::new(json!({"t": "lc", "op": "q", "id": 6, "seq": 0, "ask": {"do": "send", "chain": t.p.key}}));
            f.blob = vec![0; 60 * 1024];
            c.send(&f).unwrap();
            for k in 1..6u64 {
                let mut f = Frame::new(json!({"t": "lc", "op": "q", "id": 6, "seq": k, "end": k == 5}));
                f.blob = vec![0; 60 * 1024];
                c.send(&f).unwrap();
            }
            assert_eq!(read_answer(&mut c, 6).unwrap_err(), "the question is too big");
            // The allowance: every frame counts, so a burst runs out.
            let mut refused = false;
            for i in 0..ASKS_PER_WINDOW as u64 {
                c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 100 + i, "ask": {"do": "chains"}}))).unwrap();
            }
            for i in 0..ASKS_PER_WINDOW as u64 {
                if read_answer(&mut c, 100 + i).is_err_and(|e| e.contains("too many questions")) {
                    refused = true;
                }
            }
            assert!(refused, "a burst past ASKS_PER_WINDOW is refused");
            drop(c);
        });
    }

    /// Sends the ARCADE transaction LIGHT_HEX with the blob in the file LIGHT_BLOB, in slices, to the arcade at LIGHT_ADDR, as a
    /// browser does, for tests/regtest/lightblobnet.py.
    #[test]
    #[ignore]
    fn a_browser_sends_a_blob_for_a_net_test() {
        let var = |k: &str| std::env::var(k).unwrap();
        let mut c = Link::dial(&var("LIGHT_ADDR"), "arcade-main", &SigningKey::from_bytes(&[0x5b; 32]), None).unwrap();
        c.send(&Frame::new(json!({"t": "lc", "op": "hi", "app": "Arcade Browser", "v": "9.9.9"}))).unwrap();
        let blob = std::fs::read(var("LIGHT_BLOB")).unwrap();
        let mut ask = json!({"do": "send", "chain": "arctest", "hex": var("LIGHT_HEX")});
        let slices: Vec<&[u8]> = blob.chunks(60 * 1024).collect();
        for (k, s) in slices.iter().enumerate() {
            let mut head = json!({"t": "lc", "op": "q", "id": 1, "seq": k, "end": k + 1 == slices.len()});
            if k == 0 {
                head["ask"] = ask.take();
            }
            let mut f = Frame::new(head);
            f.blob = s.to_vec();
            c.send(&f).unwrap();
        }
        println!("answer {}", match read_answer(&mut c, 1) { Ok((v, _)) => v, Err(e) => json!({"err": e}) });
    }

    #[test]
    fn only_the_bytes_a_transaction_brings_go_with_it() {
        use arcade_arc::blob::{id_of_bytes, Class, Encoding, Record};
        let net = arcade_arc::params::TESTNET;
        let picture = vec![7u8; 5_000];
        let k = arcade_wallet::SecretKey::from_slice(&[7u8; 32]).unwrap();
        let script = arcade_wallet::keys::p2pkh_script_for(&arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &k));
        let coin = arcade_wallet::tx::Utxo { outpoint: arcade_chain::OutPoint { txid: arcade_chain::Hash256([9; 32]), vout: 0 }, value: 100_000_000, script };
        let record = Record::of(&picture, Class::Permanent, Encoding::Plain, "image/webp").script();
        let tx = arcade_wallet::tx::sign_p2pkh(&arcade_chain::params::DOGECOIN_MAIN, &[coin], &[arcade_wallet::tx::TxOutSpec { value: 0, script: record }], &k, 1);
        assert_eq!(brings(&net, &tx, &picture), Some(id_of_bytes(&net, &picture)));
        assert_eq!(brings(&net, &tx, &picture[1..]), None, "other bytes are not held for it");
    }

    /// A browser with no @handle asks the arcade at LIGHT_ADDR for its first ARCADE at LIGHT_FAUCET, for
    /// tests/regtest/lightfaucetnet.py: prints the answer.
    #[test]
    #[ignore]
    fn a_browser_asks_for_its_first_arcade_for_a_net_test() {
        let var = |k: &str| std::env::var(k).unwrap();
        let mut c = Link::dial(&var("LIGHT_ADDR"), "arcade-main", &SigningKey::from_bytes(&[0x5c; 32]), None).unwrap();
        c.send(&Frame::new(json!({"t": "lc", "op": "hi", "app": "Arcade Browser", "v": "9.9.9"}))).unwrap();
        c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": 1, "ask": {"do": "faucet", "address": var("LIGHT_FAUCET")}}))).unwrap();
        println!("answer {}", match read_answer(&mut c, 1) { Ok((v, _)) => v, Err(e) => json!({"err": e}) });
    }

    /// A browser linked to an arcade at LIGHT_ADDR for LIGHT_SECS, for tests/regtest/browsernet.py.
    #[test]
    #[ignore]
    fn a_browser_for_a_net_test() {
        let (addr, secs) = (std::env::var("LIGHT_ADDR").unwrap(), std::env::var("LIGHT_SECS").unwrap().parse().unwrap());
        // LIGHT_KEY: another browser (a byte of its key); LIGHT_UNLISTED: it asks not to be listed.
        let key = SigningKey::from_bytes(&[std::env::var("LIGHT_KEY").ok().and_then(|k| k.parse().ok()).unwrap_or(0x5a); 32]);
        let mut c = Link::dial(&addr, "arcade-main", &key, None).unwrap();
        let mut hi = json!({"t": "lc", "op": "hi", "app": "Arcade Browser", "v": "9.9.9"});
        if std::env::var("LIGHT_UNLISTED").is_ok() {
            hi["unlisted"] = json!(true);
        }
        c.send(&Frame::new(hi)).unwrap();
        println!("id {}", hex::encode(key.verifying_key().to_bytes()));
        let until = Instant::now() + Duration::from_secs(secs);
        let mut asked = false;
        while Instant::now() < until {
            if !c.ready(Duration::from_millis(250)).unwrap() {
                continue;
            }
            let f = c.recv().unwrap();
            match f.kind() {
                "ping" => c.send(&Frame::pong(&f)).unwrap(),
                "lc" if f.head["op"] == "hi" && !asked => {
                    asked = true;
                    for (id, ask) in [json!({"do": "x", "cmd": "explorer.summary", "chain": "peptest", "req": {}}), json!({"do": "chains"})].into_iter().enumerate() {
                        c.send(&Frame::new(json!({"t": "lc", "op": "q", "id": id, "ask": ask}))).unwrap();
                    }
                }
                "lc" if f.head["op"] == "a" => println!("answer {}", json!({"id": f.head["id"], "err": f.head["err"]})),
                _ => {}
            }
        }
    }

    #[test]
    fn hi_is_refused_without_an_inbound_place_and_past_the_caps() {
        let t = crate::sitesvc::tests::setup();
        let net = t.p.net;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::scope(|sc| {
            sc.spawn(|| {
                for ip in [None, Some("198.51.100.7"), Some("198.51.100.8")] {
                    let (s, _) = l.accept().unwrap();
                    let mut link = Link::handshake(s, net, &SigningKey::from_bytes(&[5; 32]), false, None).unwrap();
                    let f = link.recv().unwrap();
                    assert!(!on_hi(&t.node, &mut link, &f, ip.map(|x| x.parse().unwrap())).unwrap());
                }
            });
            // Fill one address's light places.
            for i in 0..MAX_LIGHT_PER_IP {
                lights().insert(format!("cap-test-{i}"), fresh("", "198.51.100.7"));
            }
            // One client linked twice already: not a third time.
            let twice = hex::encode(SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes());
            lights().insert(twice.clone(), Light { links: MAX_LINKS_PER_LIGHT, ..fresh("", "198.51.100.8") });
            for (k, want) in [(6u8, "light clients link in to an arcade"), (7, "too many light clients from your address here"), (8, "this light client is linked here twice already")] {
                let mut c = Link::dial(&addr, net, &SigningKey::from_bytes(&[k; 32]), None).unwrap();
                c.send(&Frame::new(json!({"t": "lc", "op": "hi", "app": "x"}))).unwrap();
                let f = c.recv().unwrap();
                assert!(f.head["err"].as_str().is_some_and(|e| e.starts_with(want)), "{}", f.head);
            }
            for i in 0..MAX_LIGHT_PER_IP {
                link_down(&format!("cap-test-{i}"));
            }
            lights().remove(&twice);
        });
    }
}
