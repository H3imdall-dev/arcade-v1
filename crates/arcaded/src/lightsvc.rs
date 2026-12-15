//! Light clients on the mesh (t:"lc"): programs that link to an arcade but keep no chain of their own (the Arcade
//! Browser, a phone wallet). They link as any arcade does (TCP to the mesh port, or wss://<host>/mesh) with no listen
//! port, say what they are, and then ask; this arcade answers from what it holds or finds on the mesh, as it answers
//! its own window. Existing arcades ignore the kind, so a light client simply gets no answer from them.
//!
//!   lc hi   {app, v}                                  "I am a light client" (answered with lc hi: chains, tips)
//!   lc q    {id, ask, [seq, end]} [+ blob slice]      a question; a big one (a raw transaction) in slices of a blob
//!   lc a    {id, result | err, [seq, end, ctype]}     the answer; big JSON as zlib slices, bytes as raw slices
//!
//! Questions (`ask.do`):
//!   chains                              the chains this arcade serves, with their tips
//!   x       {chain, cmd, req}           an Explorer read (explorer::FORWARDABLE); index reads need a proven @handle,
//!                                       as for arcades (handlegate.rs: the client sends the same `op me` proof)
//!   content {id}                        an inscription's bytes (namesites::content), screened as /content is
//!   site    {path, query}               a name's website file (/site/<name>/<path>, namesites::route), screened
//!   app     {chain, id}                 an app from that chain's arcade ledger (pagechain::content), as /app/ serves it:
//!                                       an app page is code (not screened), anything else is screened
//!   coins   {chain, addresses}          the spendable coins of up to sitesvc's limit of addresses, coins carrying an
//!                                       inscription held back (sitesvc::coins, as website wallets get them)
//!   fee     {chain}                     the chain's fee rate and dust (sitesvc::fee)
//!   send    {chain, hex | blob}         broadcast a signed transaction (sitesvc::broadcast: checked, then relayed)
//!
//! A light link is never a holder, never dialed back and never named to other arcades. Each one may ask at most
//! ASKS_PER_WINDOW questions per WINDOW, and at most MAX_LIGHT light links are served at once.

use crate::node::Node;
use arcade_mesh::link::{Frame, Link, LinkError};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Light links served at once (beyond: told so, and closed by the client).
pub const MAX_LIGHT: usize = 512;
/// Questions one light link may ask per WINDOW.
pub const ASKS_PER_WINDOW: u32 = 60;
pub const WINDOW: Duration = Duration::from_secs(10);
/// A question sent in slices (a raw transaction): at most this many bytes in all.
pub const MAX_ASK_BLOB: usize = 1 << 20;
/// An answer: at most this many bytes (JSON after zlib, or content).
pub const MAX_ANSWER: usize = 16 << 20;
/// One answer slice (a frame is at most 64 KiB with its head).
const SLICE: usize = 60 * 1024;
/// A transaction's hex in the question itself (bigger ones come as a blob).
const MAX_HEX: usize = 48 * 1024;

struct Light {
    /// What it said it is ("Arcade Browser 0.1.0"), shown in mesh.overview.
    app: String,
    since: u64,
    window: Instant,
    asks: u32,
    /// A question arriving in slices: (id, head, bytes so far).
    partial: Option<(Value, Value, Vec<u8>)>,
}

fn lights() -> std::sync::MutexGuard<'static, HashMap<String, Light>> {
    static L: OnceLock<Mutex<HashMap<String, Light>>> = OnceLock::new();
    L.get_or_init(Default::default).lock().unwrap()
}

/// Whether the link to `peer` is a light client's.
pub fn is_light(peer: &str) -> bool {
    lights().contains_key(peer)
}

/// Light clients linked here now, for mesh.overview: what each said it is, since when, and its proven @handle.
pub fn list() -> Vec<Value> {
    let mut v: Vec<Value> = lights()
        .iter()
        .map(|(id, l)| json!({"node": id, "app": l.app, "since": l.since, "tag": crate::handlegate::proven(id)}))
        .collect();
    v.sort_by_key(|x| x["since"].as_u64().unwrap_or(0));
    v
}

/// The link to `peer` ended.
pub fn link_down(peer: &str) {
    lights().remove(peer);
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

/// A frame of kind "lc" on a link.
pub fn on_frame(node: &Node, link: &mut Link, f: &Frame) -> Result<(), LinkError> {
    let peer = link.peer_id.clone();
    match f.head["op"].as_str().unwrap_or("") {
        "hi" => {
            let mut l = lights();
            if !l.contains_key(&peer) && l.len() >= MAX_LIGHT {
                drop(l);
                return link.send(&Frame::new(json!({"t": "lc", "op": "hi", "err": "this arcade serves as many light clients as it can right now: try another"})));
            }
            let app: String = f.head["app"].as_str().unwrap_or("light client").chars().filter(|c| !c.is_control()).take(64).collect();
            let v: String = f.head["v"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(32).collect();
            if !l.contains_key(&peer) {
                let what = format!("{app} {v}").trim().to_string();
                eprintln!("mesh: light client {} linked ({what})", &peer[..peer.len().min(16)]);
                l.insert(peer.clone(), Light { app: what, since: arcade_app::now(), window: Instant::now(), asks: 0, partial: None });
            }
            drop(l);
            link.send(&Frame::new(json!({"t": "lc", "op": "hi", "chains": chains(node), "name": crate::meshsvc::public_name(node), "v": env!("CARGO_PKG_VERSION")})))
        }
        "q" => {
            let id = f.head["id"].clone();
            // A question in slices: gathered first.
            let whole = {
                let mut l = lights();
                let Some(me) = l.get_mut(&peer) else {
                    drop(l);
                    return answer(link, &id, Err("say lc hi first".into()), None);
                };
                if f.head["seq"].is_u64() {
                    let first = f.head["seq"] == 0;
                    let same = me.partial.as_ref().is_some_and(|p| p.0 == id);
                    if first {
                        me.partial = Some((id.clone(), f.head["ask"].clone(), Vec::new()));
                    } else if !same {
                        drop(l);
                        return answer(link, &id, Err("a slice of a question not begun".into()), None);
                    }
                    let p = me.partial.as_mut().unwrap();
                    if p.2.len() + f.blob.len() > MAX_ASK_BLOB {
                        me.partial = None;
                        drop(l);
                        return answer(link, &id, Err("the question is too big".into()), None);
                    }
                    p.2.extend_from_slice(&f.blob);
                    if f.head["end"] != true {
                        return Ok(());
                    }
                    let (_, ask, blob) = me.partial.take().unwrap();
                    Some((ask, blob))
                } else {
                    Some((f.head["ask"].clone(), f.blob.clone()))
                }
            };
            let Some((ask, blob)) = whole else { return Ok(()) };
            if !take_turn(&peer) {
                return answer(link, &id, Err("too many questions: wait a few seconds".into()), None);
            }
            let r = ask_once(node, &peer, &ask, &blob);
            match r {
                Ok(Answer::Json(v)) => answer(link, &id, Ok(v), None),
                Ok(Answer::Bytes { ctype, bytes, more }) => answer_bytes(link, &id, &ctype, &bytes, more),
                Err(e) => answer(link, &id, Err(e), None),
            }
        }
        _ => Ok(()),
    }
}

/// Counts a question against its link's allowance: false when it is used up.
fn take_turn(peer: &str) -> bool {
    let mut l = lights();
    let Some(me) = l.get_mut(peer) else { return false };
    if me.window.elapsed() >= WINDOW {
        me.window = Instant::now();
        me.asks = 0;
    }
    me.asks += 1;
    me.asks <= ASKS_PER_WINDOW
}

pub enum Answer {
    Json(Value),
    Bytes { ctype: String, bytes: Vec<u8>, more: Value },
}

/// One question from light client `peer` (`blob`: what came with it).
pub fn ask_once(node: &Node, peer: &str, ask: &Value, blob: &[u8]) -> Result<Answer, String> {
    match ask["do"].as_str().unwrap_or("") {
        "chains" => Ok(Answer::Json(chains(node))),
        "x" => {
            let cmd = ask["cmd"].as_str().unwrap_or("");
            if !crate::explorer::FORWARDABLE.contains(&cmd) {
                return Err("not an explorer read".into());
            }
            if crate::handlegate::is_gated_read(cmd) && crate::handlegate::proven(peer).is_none() {
                return Err(crate::handlegate::NEED.to_string());
            }
            let mut req = if ask["req"].is_object() { ask["req"].clone() } else { json!({}) };
            if let Some(c) = ask["chain"].as_str() {
                req["chain"] = json!(c);
            }
            // Pictures as links (/content ids), never inlined: the client fetches what it shows (explorer::addr).
            req["img"] = json!("links");
            crate::explorer::handle(node, cmd, &req).map(Answer::Json)
        }
        "content" => {
            let id = ask["id"].as_str().unwrap_or("").trim().to_lowercase();
            if id.is_empty() || id.len() > 80 {
                return Err("id required (an inscription id)".into());
            }
            let (ctype, bytes, vouched) = crate::namesites::content(node, &id, true).ok_or("no arcade on the mesh has that inscription")?;
            let vouched = format!("{vouched:?}");
            screen(node, &ctype, bytes, json!({"vouched": vouched}))
        }
        "site" => {
            let path = ask["path"].as_str().unwrap_or("");
            if !(path.starts_with("/site/") || path.starts_with("/lib/")) || path.len() > 2048 {
                return Err("path must be /site/<name>/... or /lib/...".into());
            }
            let q = ask["query"].as_object().cloned().unwrap_or_default();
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
        "coins" => {
            let chain = ask["chain"].as_str().ok_or("chain required")?;
            crate::sitesvc::coins(node, &json!({"chain": chain, "addresses": ask["addresses"]})).map(Answer::Json)
        }
        "fee" => {
            let chain = ask["chain"].as_str().ok_or("chain required")?;
            crate::sitesvc::fee(node, &json!({"chain": chain})).map(Answer::Json)
        }
        "send" => {
            let chain = ask["chain"].as_str().ok_or("chain required")?;
            let hex_tx = match ask["hex"].as_str() {
                Some(h) if h.len() <= MAX_HEX => h.to_string(),
                Some(_) => return Err("a big transaction comes as a blob".into()),
                None if !blob.is_empty() => hex::encode(blob),
                None => return Err("hex or a blob required (the signed transaction)".into()),
            };
            crate::sitesvc::broadcast(node, &json!({"chain": chain, "hex": hex_tx})).map(Answer::Json)
        }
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

fn answer(link: &mut Link, id: &Value, r: Result<Value, String>, _more: Option<Value>) -> Result<(), LinkError> {
    let v = match r {
        Err(e) => return link.send(&Frame::new(json!({"t": "lc", "op": "a", "id": id, "err": e}))),
        Ok(v) => v,
    };
    let text = v.to_string();
    if text.len() <= 40 * 1024 {
        return link.send(&Frame::new(json!({"t": "lc", "op": "a", "id": id, "result": v})));
    }
    // Big: zlib JSON in slices.
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    std::io::Write::write_all(&mut z, text.as_bytes()).map_err(LinkError::Io)?;
    let data = z.finish().map_err(LinkError::Io)?;
    if data.len() > MAX_ANSWER {
        return link.send(&Frame::new(json!({"t": "lc", "op": "a", "id": id, "err": "the answer is too big"})));
    }
    slices(link, id, &data, json!({"z": true}))
}

fn answer_bytes(link: &mut Link, id: &Value, ctype: &str, bytes: &[u8], more: Value) -> Result<(), LinkError> {
    if bytes.len() > MAX_ANSWER {
        return link.send(&Frame::new(json!({"t": "lc", "op": "a", "id": id, "err": "the content is too big"})));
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

    #[test]
    fn a_light_link_is_held_to_its_allowance() {
        let peer = "test-light-allowance";
        lights().insert(peer.into(), Light { app: "Arcade Browser 0.1.0".into(), since: 1, window: Instant::now(), asks: 0, partial: None });
        for _ in 0..ASKS_PER_WINDOW {
            assert!(take_turn(peer));
        }
        assert!(!take_turn(peer), "one more in the same window is refused");
        lights().get_mut(peer).unwrap().window = Instant::now() - WINDOW;
        assert!(take_turn(peer), "a new window starts over");
        assert!(list().iter().any(|c| c["node"] == peer && c["app"] == "Arcade Browser 0.1.0"), "listed by what it said it is");
        link_down(peer);
        assert!(!is_light(peer));
        assert!(!take_turn(peer), "no hi, no questions");
    }

    #[test]
    fn index_reads_are_gated_for_light_clients_as_for_arcades() {
        // The gate is the arcades' own: a light client without a proven @handle reads chain data only.
        assert!(crate::handlegate::is_gated_read("explorer.inscriptions"));
        assert!(!crate::handlegate::is_gated_read("explorer.address"));
        assert!(crate::explorer::FORWARDABLE.contains(&"explorer.site"));
    }
}
