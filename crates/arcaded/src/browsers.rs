//! Browsers on the mesh: the light clients (lightsvc.rs: the Arcade Browser and the like) linked to each arcade, told
//! across the mesh, so every arcade's Home tab shows who is on it and not only those linked to itself.
//!
//! - **The record** (`{t:"lb", v:1, node, at, n, list:[{id, app, since, tag?}], sig}`): the light clients one arcade
//!   serves now, signed with its mesh key. `id` is a day's id for the client ([`browser_id`]: 16 hex of a hash of the UTC
//!   day and its mesh id), the same at every arcade it links to that day, new the next, and never its mesh id or a part
//!   of it: a browser can't be followed from day to day by its id. `app` what it said it is, `tag` its @handle when that arcade checked the proof
//!   (handlegate.rs). `n` counts them all. Never an IP address, nor anything a client asked for.
//! - **How it travels:** as the shared system info does (sysinfo.rs): on every link at link-up, passed on when it is
//!   newer than what an arcade had, with per-arcade and per-link limits. Sent when the list changes (CHANGE_GAP apart
//!   at least) and every EVERY while there are any; an empty list once, when the last one left. Newest `at` wins; a
//!   record is dropped KEEP after its `at`, so an arcade that went away takes its list with it.
//! - A browser may be linked to several arcades at once: it is listed once, with each of them.
//! - Reported by the arcade a browser links to: shown only, nothing that pays, weighs or opens a read uses it.

use crate::node::Node;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

/// A record is dropped this long after its `at`.
pub const KEEP: u64 = 25 * 60;
/// A record whose `at` is further ahead than this is never kept.
const FUTURE: u64 = 600;
/// Sent again this often while there are any.
const EVERY: u64 = 600;
/// A changed list is sent at most this often.
const CHANGE_GAP: u64 = 120;
/// An arcade's records are taken at most once in this long.
const ORIGIN_GAP: u64 = 60;
/// Records one link may bring per LINK_WINDOW.
const PER_LINK: usize = 600;
const LINK_WINDOW: u64 = 600;
/// Arcades' records kept, at most (node ids cost nothing to make).
const HEARD_MAX: usize = 1024;
/// Light clients one record lists, and its most bytes (compact JSON, signature included).
const LIST_MAX: usize = crate::lightsvc::MAX_LIGHT;
const RECORD_MAX: usize = 32 << 10;
const ID_LEN: usize = 16;
const APP_MAX: usize = 48;

fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn app_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '+' | '(' | ')')
}

fn tag_ok(t: &str) -> bool {
    !t.is_empty() && t.len() <= 64 && t.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-'))
}

/// The id a browser with mesh id `node` (hex) is listed by on UTC day `day` (seconds / 86400): the first 8 bytes of
/// sha256("arcade-browser-id" || day as 8 bytes big-endian || the mesh id's 32 bytes), in hex. Every arcade it links to
/// that day lists it by the same id; the next day's has nothing to do with it, nor with the mesh id.
pub fn browser_id(node: &str, day: u64) -> String {
    use sha2::{Digest, Sha256};
    let key = hex::decode(node).unwrap_or_else(|_| node.as_bytes().to_vec());
    let h = Sha256::new().chain_update(b"arcade-browser-id").chain_update(day.to_be_bytes()).chain_update(&key).finalize();
    hex::encode(&h[..ID_LEN / 2])
}

/// The light clients linked here (lightsvc::list) as the record lists them on `now`'s day.
fn entries(lights: &[Value], now: u64) -> Vec<Value> {
    let mut v: Vec<Value> = lights
        .iter()
        .filter_map(|l| {
            let id = browser_id(l["node"].as_str()?, now / 86_400);
            let app: String = l["app"].as_str().unwrap_or("").chars().filter(|c| app_char(*c)).take(APP_MAX).collect();
            let mut e = json!({"id": id, "app": app.trim(), "since": l["since"].as_u64().unwrap_or(0)});
            if let Some(t) = l["tag"].as_str().filter(|t| tag_ok(t)) {
                e["tag"] = json!(t);
            }
            Some(e)
        })
        .collect();
    v.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    v.truncate(LIST_MAX);
    v
}

/// Whether a record as heard is one an arcade would have made. Anything else is dropped whole.
fn well_formed(r: &Value) -> Result<(), &'static str> {
    let o = r.as_object().ok_or("not an object")?;
    if r["t"] != "lb" || r["v"] != 1 || o.keys().any(|k| !matches!(k.as_str(), "t" | "v" | "node" | "at" | "n" | "list" | "sig")) {
        return Err("not a v1 record");
    }
    if !r["node"].as_str().is_some_and(|n| is_hex(n, 64)) || !r["sig"].as_str().is_some_and(|s| is_hex(s, 128)) || r["at"].as_u64().is_none() {
        return Err("no node, time or signature");
    }
    let list = r["list"].as_array().filter(|l| l.len() <= LIST_MAX).ok_or("no list")?;
    if !r["n"].as_u64().is_some_and(|n| n >= list.len() as u64 && n <= 65_536) {
        return Err("a count out of form");
    }
    let ok = |e: &Value| {
        e.as_object().is_some_and(|m| {
            ["id", "app", "since"].iter().all(|k| m.contains_key(*k))
                && m.iter().all(|(k, v)| match k.as_str() {
                    "id" => v.as_str().is_some_and(|s| is_hex(s, ID_LEN)),
                    "app" => v.as_str().is_some_and(|s| s.len() <= APP_MAX && s.chars().all(app_char)),
                    "since" => v.as_u64().is_some(),
                    "tag" => v.as_str().is_some_and(tag_ok),
                    _ => false,
                })
        })
    };
    if !list.iter().all(ok) {
        return Err("an entry out of form");
    }
    if serde_json::to_string(r).map_or(true, |s| s.len() > RECORD_MAX) {
        return Err("too big");
    }
    Ok(())
}

struct Entry {
    rec: Value,
    at: u64,
    got: u64,
}

/// Every other arcade's newest record.
#[derive(Default)]
struct Heard {
    recs: BTreeMap<String, Entry>,
    links: HashMap<String, (u64, usize)>,
}

impl Heard {
    /// A record heard from link `from` at `now`: Ok when it was taken and is to be passed on.
    fn take(&mut self, me: &str, from: &str, r: &Value, now: u64) -> Result<(), &'static str> {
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
        if let Some(e) = self.recs.get(&node) {
            if at <= e.at {
                return Err("not newer");
            }
            if e.got + ORIGIN_GAP > now {
                return Err("too soon after its last");
            }
        }
        if self.links.len() > 4096 {
            self.links.retain(|_, (t, _)| t.saturating_add(LINK_WINDOW) > now);
        }
        let l = self.links.entry(from.to_string()).or_insert((now, 0));
        if l.0 + LINK_WINDOW <= now {
            *l = (now, 0);
        }
        if l.1 >= PER_LINK {
            return Err("that link brought too many");
        }
        l.1 += 1;
        // Checked last: the dearest step.
        if !arcade_mesh::canon::verify_json(r, &["sig"], "node", b"") {
            return Err("bad signature");
        }
        if !self.recs.contains_key(&node) && self.recs.len() >= HEARD_MAX {
            self.expire(now);
            while self.recs.len() >= HEARD_MAX {
                let Some(k) = self.recs.iter().min_by_key(|(_, e)| e.got).map(|(k, _)| k.clone()) else { break };
                self.recs.remove(&k);
            }
        }
        self.recs.insert(node, Entry { rec: r.clone(), at, got: now });
        Ok(())
    }

    fn expire(&mut self, now: u64) {
        self.recs.retain(|_, e| e.at + KEEP >= now);
    }

    /// Every browser once, longest on first: `own` are those linked to `me`. `via`: the arcades it is linked to.
    /// A tag is each arcade's own word: ours wins; two other arcades naming the same browser differently name none.
    fn all(&self, me: &str, own: &[Value], now: u64) -> Vec<Value> {
        let mut out: BTreeMap<String, Value> = BTreeMap::new();
        let (mut sure, mut disputed) = (std::collections::HashSet::new(), std::collections::HashSet::new());
        let mut add = |node: &str, e: &Value| {
            let Some(id) = e["id"].as_str() else { return };
            let b = out.entry(id.to_string()).or_insert_with(|| json!({"id": id, "app": e["app"], "since": e["since"], "tag": null, "via": []}));
            if e["tag"].is_string() && !sure.contains(id) && !disputed.contains(id) {
                if b["tag"].is_null() {
                    b["tag"] = e["tag"].clone();
                    if node == me {
                        sure.insert(id.to_string());
                    }
                } else if b["tag"] != e["tag"] {
                    b["tag"] = Value::Null;
                    disputed.insert(id.to_string());
                }
            }
            if e["since"].as_u64() < b["since"].as_u64() {
                b["since"] = e["since"].clone();
            }
            if let Some(v) = b["via"].as_array_mut() {
                v.push(json!(node));
            }
        };
        own.iter().for_each(|e| add(me, e));
        for (node, x) in self.recs.iter().filter(|(_, x)| x.at + KEEP >= now) {
            x.rec["list"].as_array().into_iter().flatten().for_each(|e| add(node, e));
        }
        let mut v: Vec<Value> = out.into_values().collect();
        v.sort_by_key(|b| b["since"].as_u64().unwrap_or(0));
        v
    }
}

fn heard() -> MutexGuard<'static, Heard> {
    static H: OnceLock<Mutex<Heard>> = OnceLock::new();
    H.get_or_init(Default::default).lock().unwrap()
}

/// The record sent last.
fn mine() -> MutexGuard<'static, Option<Value>> {
    static M: OnceLock<Mutex<Option<Value>>> = OnceLock::new();
    M.get_or_init(Default::default).lock().unwrap()
}

/// Whether the list goes out now: `last` the record sent last, `list` what it would say.
fn due(last: Option<&Value>, list: &[Value], n: usize, now: u64) -> bool {
    let Some(last) = last else { return !list.is_empty() };
    let at = last["at"].as_u64().unwrap_or(0);
    let changed = last["list"].as_array().map(Vec::as_slice) != Some(list) || last["n"] != json!(n);
    (changed && at + CHANGE_GAP <= now) || (!list.is_empty() && at + EVERY <= now)
}

fn record(node: &Node, list: Vec<Value>, n: usize, at: u64) -> Value {
    let mut r = json!({"t": "lb", "v": 1, "node": node.id_hex(), "at": at, "n": n, "list": list});
    arcade_mesh::canon::sign_json(&node.identity, &mut r, &["sig"], b"");
    r
}

/// The frame a new link gets: our record, while it stands.
pub fn link_frame() -> Option<Value> {
    mine().clone().filter(|m| m["at"].as_u64().unwrap_or(0) + KEEP >= arcade_app::now())
}

/// An "lb" frame from link `from`.
pub fn on_frame(node: &Node, from: &str, h: &Value) {
    if heard().take(&node.id_hex(), from, h, arcade_app::now()).is_ok() {
        node.mesh_outbox.lock().unwrap().push_from(h.clone(), Some(from));
    }
}

/// The browsers on the mesh, for mesh.overview.
pub fn list(node: &Node) -> Vec<Value> {
    let own = entries(&crate::lightsvc::list(), arcade_app::now());
    heard().all(&node.id_hex(), &own, arcade_app::now())
}

/// Background: tells the mesh which light clients are linked here.
pub fn run(node: std::sync::Arc<Node>) {
    loop {
        std::thread::sleep(Duration::from_secs(5));
        let now = arcade_app::now();
        heard().expire(now);
        let lights = crate::lightsvc::list();
        let list = entries(&lights, now);
        let last = mine().clone();
        if due(last.as_ref(), &list, lights.len(), now) {
            let r = record(&node, list, lights.len(), now);
            *mine() = Some(r.clone());
            node.mesh_outbox.lock().unwrap().push(r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    const NOW: u64 = 1_800_000_000;

    fn light(id: &str, tag: Option<&str>, since: u64) -> Value {
        json!({"node": id.repeat(64), "app": "Arcade Browser 0.1.0", "since": since, "tag": tag})
    }

    /// Light client `id`'s day id on NOW's day.
    fn bid(id: &str) -> String {
        browser_id(&id.repeat(64), NOW / 86_400)
    }

    #[test]
    fn a_browser_s_id_is_the_day_s_and_not_its_mesh_id() {
        let mesh = "ab".repeat(32);
        let today = browser_id(&mesh, NOW / 86_400);
        assert_eq!(today.len(), ID_LEN);
        assert!(is_hex(&today, ID_LEN));
        assert_eq!(today, browser_id(&mesh, NOW / 86_400), "the same all day, at every arcade");
        assert_ne!(today, browser_id(&mesh, NOW / 86_400 + 1), "a new one the next day");
        assert_ne!(today, browser_id(&"cd".repeat(32), NOW / 86_400));
        assert!(!mesh.contains(&today), "no part of the mesh id");
        let e = entries(&[json!({"node": mesh, "app": "x", "since": 1, "tag": "someone"})], NOW);
        assert_eq!(e[0]["id"], json!(today));
    }

    fn rec(key: u8, at: u64, lights: &[Value]) -> Value {
        let k = SigningKey::from_bytes(&[key; 32]);
        let mut r = json!({"t": "lb", "v": 1, "node": hex::encode(k.verifying_key().to_bytes()), "at": at, "n": lights.len(), "list": entries(lights, at)});
        arcade_mesh::canon::sign_json(&k, &mut r, &["sig"], b"");
        r
    }

    #[test]
    fn a_browser_is_listed_once_with_every_arcade_it_links_to() {
        let mut h = Heard::default();
        let (a, b) = (rec(1, NOW, &[light("a", Some("somebody"), 50), light("b", None, 40)]), rec(2, NOW, &[light("a", None, 30)]));
        assert_eq!(h.take("me", "l1", &a, NOW), Ok(()));
        assert_eq!(h.take("me", "l1", &b, NOW), Ok(()));
        let v = h.all("me", &entries(&[light("c", Some("here"), 60)], NOW), NOW);
        assert_eq!(v.len(), 3, "{v:?}");
        let one = v.iter().find(|x| x["id"] == bid("a")).unwrap();
        assert_eq!((one["tag"].as_str(), one["since"].as_u64(), one["via"].as_array().unwrap().len()), (Some("somebody"), Some(30), 2));
        assert!(v.iter().any(|x| x["id"] == bid("b") && x["tag"].is_null()), "one without a name is listed by its id");
        assert!(v.iter().any(|x| x["tag"] == "here" && x["via"] == json!(["me"])), "our own too");
        assert!(h.all("me", &[], NOW + KEEP + 1).is_empty(), "gone with the arcade that told of them");
    }

    #[test]
    fn another_arcade_cannot_name_a_browser_differently() {
        let mut h = Heard::default();
        let (a, b) = (rec(1, NOW, &[light("a", Some("alice"), 5), light("b", Some("bob"), 5)]), rec(2, NOW, &[light("a", Some("mallory"), 5), light("b", Some("mallory"), 5)]));
        assert_eq!(h.take("me", "l1", &a, NOW), Ok(()));
        assert_eq!(h.take("me", "l1", &b, NOW), Ok(()));
        let v = h.all("me", &entries(&[light("a", Some("alice"), 5)], NOW), NOW);
        let tag = |id: &str| v.iter().find(|x| x["id"] == bid(id)).unwrap()["tag"].clone();
        assert_eq!(tag("a"), json!("alice"), "ours wins");
        assert_eq!(tag("b"), Value::Null, "two others disagree: no name");
    }

    #[test]
    fn only_newer_signed_records_in_form_are_taken() {
        let mut h = Heard::default();
        let a = rec(1, NOW, &[light("a", None, 1)]);
        let me = a["node"].as_str().unwrap().to_string();
        assert_eq!(h.take(&me, "l", &a, NOW), Err("our own"));
        assert_eq!(h.take("me", "l", &rec(1, NOW + FUTURE + 1, &[]), NOW), Err("from the future"));
        assert_eq!(h.take("me", "l", &rec(1, NOW - KEEP - 1, &[]), NOW), Err("too old"));
        let mut bad = a.clone();
        bad["list"][0]["tag"] = json!("someone");
        assert_eq!(h.take("me", "l", &bad, NOW), Err("bad signature"), "a name put in on the way");
        for (k, v) in [("ip", json!("203.0.113.9")), ("tag", json!("<b>")), ("id", json!("zz"))] {
            let mut r = a.clone();
            r["list"][0][k] = v;
            assert_eq!(h.take("me", "l", &r, NOW), Err("an entry out of form"), "{k}");
        }
        assert_eq!(h.take("me", "l", &a, NOW), Ok(()));
        assert_eq!(h.take("me", "l", &a, NOW + 70), Err("not newer"));
        assert_eq!(h.take("me", "l", &rec(1, NOW + 1, &[]), NOW + 1), Err("too soon after its last"));
        assert_eq!(h.take("me", "l", &rec(1, NOW + 70, &[]), NOW + 70), Ok(()), "the last one left");
        assert!(h.all("me", &[], NOW + 70).is_empty());
    }

    #[test]
    fn a_link_brings_only_so_many_and_the_kept_are_capped() {
        let mut h = Heard::default();
        h.links.insert("l".into(), (NOW, PER_LINK));
        assert_eq!(h.take("me", "l", &rec(3, NOW, &[]), NOW), Err("that link brought too many"));
        for i in 0..HEARD_MAX {
            h.recs.insert(format!("{i:064x}"), Entry { rec: json!({"list": []}), at: NOW, got: NOW });
        }
        assert_eq!(h.take("me", "l2", &rec(3, NOW, &[]), NOW), Ok(()));
        assert_eq!(h.recs.len(), HEARD_MAX);
    }

    #[test]
    fn told_on_a_change_and_now_and_then_never_while_empty() {
        let one = entries(&[light("a", None, 1)], NOW);
        assert!(!due(None, &[], 0, NOW), "nothing to say");
        assert!(due(None, &one, 1, NOW));
        let last = json!({"at": NOW, "n": 1, "list": one});
        assert!(!due(Some(&last), &one, 1, NOW + EVERY - 1));
        assert!(due(Some(&last), &one, 1, NOW + EVERY));
        assert!(!due(Some(&last), &[], 0, NOW + CHANGE_GAP - 1));
        assert!(due(Some(&last), &[], 0, NOW + CHANGE_GAP), "the last one left");
        assert!(!due(Some(&json!({"at": NOW, "n": 0, "list": []})), &[], 0, NOW + 10 * EVERY));
    }

    /// The fullest record fits, and is in form.
    #[test]
    fn a_full_record_is_in_form() {
        let many: Vec<Value> = (0..LIST_MAX + 9).map(|i| json!({"node": format!("{i:064x}").chars().rev().collect::<String>(), "app": "é<Arcade> Browser ".repeat(9), "since": u64::MAX, "tag": "a".repeat(64)})).collect();
        let r = rec(5, NOW, &many);
        assert_eq!(well_formed(&r), Ok(()));
        assert_eq!(r["list"].as_array().unwrap().len(), LIST_MAX);
    }
}
