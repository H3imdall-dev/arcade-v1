//! Private groups, compatible with the original arcade's browser groups (docs/compat/MSG.md §7),
//! plus V1.0 extras (picture, description, pinned message, admins) that old arcades ignore.
//!
//! - A group is a fresh X25519 key pair; id = hex(sha256(public)[:8]); root = the first id.
//! - Invite: an ordinary private message to each member (and one to ourselves) with text
//!   "\u0000arcade-group/1\n" + {id, root, name, secret, public, members:[{tag,key,address}],
//!   creator, rotated_from, created, invited} (+ "v1": {admins, description, picture, pinned}).
//! - Line: a private message sealed to the group's public key; credited to the funding
//!   address (any member could forge the inner sender key). V1.0 shows a line only when that
//!   address belongs to a current member.
//! - Leave: a line "\u0000arcade-group-left/1\n" + {"at"}, honored only from the member's own address.
//! - Remove: a new key pair with rotated_from, sent to the remaining members (V1.0: only an
//!   admin's rotation is accepted, and from then on lines under the old key only from who is still a member).
//!   Update (V1.0): "\u0000arcade-group-v1/1\n" + extras, from an admin's own address.

use crate::node::Node;
use arcade_msg::content::Body;
use arcade_msg::envelope as env;
use serde_json::{json, Value};

pub const INVITE: &str = "\u{0}arcade-group/1\n";
pub const LEFT: &str = "\u{0}arcade-group-left/1\n";
pub const UPDATE: &str = "\u{0}arcade-group-v1/1\n";
/// Body field naming the members a line adds (V1.0; the invite went to them alone).
pub const ADDED_KEY: &str = "v1_added";

#[cfg(test)]
#[test]
fn gid_is_unchanged() {
    // sha256(bytes([1]*32)).hexdigest()[:16]: group ids are user-visible, must not change.
    assert_eq!(gid(&[1; 32]), "72cd6e8422c407fb");
    assert_eq!(gid(&core::array::from_fn(|i| i as u8)), "630dcd2966c43366");
}

fn gid(public: &[u8; 32]) -> String {
    arcade_msg::keys::key_id(public)
}

/// Every group we hold (newest key of each lineage marked "current").
pub fn all(node: &Node) -> Vec<Value> {
    node.app.scan_sealed(arcade_app::GROUPS, b"").unwrap_or_default().into_iter().filter_map(|(_, v)| serde_json::from_slice(&v).ok()).collect()
}

fn get(node: &Node, id: &str) -> Option<Value> {
    node.app.get_sealed(arcade_app::GROUPS, id.as_bytes()).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok())
}

fn put(node: &Node, g: &Value) -> Result<(), String> {
    node.app.put_sealed(arcade_app::GROUPS, g["id"].as_str().unwrap_or("").as_bytes(), g.to_string().as_bytes()).map_err(|e| e.to_string())
}

/// Group secrets to try on candidates: (secret, group id).
pub fn secrets(node: &Node) -> Vec<(crypto_box::SecretKey, String)> {
    all(node)
        .into_iter()
        .filter_map(|g| {
            let s: [u8; 32] = hex::decode(g["secret"].as_str()?).ok()?.try_into().ok()?;
            Some((crypto_box::SecretKey::from(s), g["id"].as_str()?.to_string()))
        })
        .collect()
}

fn is_admin(g: &Value, key: &str) -> bool {
    g["creator"] == key || g["v1"]["admins"].as_array().is_some_and(|a| a.iter().any(|x| x == key))
}

/// Whether a line's writer is an admin: the member whose own address paid for it holds an admin's key. The sender key
/// inside alone says nothing, as every member can write another's there.
fn admin_wrote(g: &Value, from_address: &str, read: bool, sender: &str) -> bool {
    is_admin(g, sender) && g["members"].as_array().is_some_and(|m| m.iter().any(|x| wrote(x, from_address, read) && x["key"] == sender))
}

/// Every newer key of group `id` among `gs` (someone was removed), and of those.
fn newer<'a>(gs: &'a [Value], id: &str) -> Vec<&'a Value> {
    let mut out: Vec<&Value> = Vec::new();
    let mut from = vec![id.to_string()];
    while let Some(f) = from.pop() {
        for g in gs.iter().filter(|g| g["rotated_from"] == f.as_str()) {
            if g["id"] != id && !out.iter().any(|o| o["id"] == g["id"]) {
                from.push(g["id"].as_str().unwrap_or("").to_string());
                out.push(g);
            }
        }
    }
    out
}

/// A person a line adds, as this arcade keeps them: under the @tag their address holds (never the one the line says),
/// not with a key the address doesn't publish, and never under an admin's key or in another member's place.
fn newcomer(node: &Node, g: &Value, members: &[Value], m: &Value) -> Option<Value> {
    let (key, address) = (m["key"].as_str()?, m["address"].as_str()?);
    if key.len() != 64 || hex::decode(key).is_err() || is_admin(g, key) || members.iter().any(|x| x["key"] == key || same_person(x["address"].as_str().unwrap_or(""), address)) {
        return None;
    }
    // (As looked up: the key is the one the line gives, so nothing is sealed on this answer's word.)
    let tag = match crate::msgsvc::look_up(node, address, false) {
        Ok(w) if w["key"] == key => w["tag"].clone(),
        Ok(_) => return None,
        // Nothing published there that this arcade can read (yet): by the address alone.
        Err(_) => Value::Null,
    };
    Some(json!({"tag": tag, "key": key, "address": address}))
}

/// An invite opened from someone (sender = their messaging key). Returns the group id when kept.
pub fn on_invite(node: &Node, sender: &str, text: &str) -> Option<String> {
    let g: Value = serde_json::from_str(text.strip_prefix(INVITE)?).ok()?;
    let secret: [u8; 32] = hex::decode(g["secret"].as_str()?).ok()?.try_into().ok()?;
    let public: [u8; 32] = hex::decode(g["public"].as_str()?).ok()?.try_into().ok()?;
    // The key pair must be whole and the id must be its own.
    if *crypto_box::SecretKey::from(secret).public_key().as_bytes() != public || g["id"] != gid(&public).as_str() {
        return None;
    }
    let id = gid(&public);
    if get(node, &id).is_some() {
        return Some(id);
    }
    // A new key for a group we're in (someone was removed): only from an admin of the old one.
    let mut g = g;
    if let Some(prev) = g["rotated_from"].as_str().and_then(|p| get(node, p)) {
        // And of every newer one: an admin who was removed since makes no more keys for it.
        if !is_admin(&prev, sender) || newer(&all(node), prev["id"].as_str().unwrap_or("")).iter().any(|n| !is_admin(n, sender)) {
            return None;
        }
        // Still the same group: its first id, and its creator unless it was them who was removed.
        g["root"] = if prev["root"].is_string() { prev["root"].clone() } else { prev["id"].clone() };
        let stays = g["members"].as_array().is_some_and(|m| m.iter().any(|x| x["key"] == prev["creator"]));
        g["creator"] = if stays { prev["creator"].clone() } else { json!(sender) };
        let mut prev = prev;
        prev["current"] = json!(false);
        let _ = put(node, &prev);
    }
    g["current"] = json!(true);
    g["left"] = json!([]);
    put(node, &g).ok()?;
    let _ = node.app.event("messages", &format!("added to the group \"{}\"", g["name"].as_str().unwrap_or("")));
    Some(id)
}

/// Whether two addresses are one person's as groups name people: the same address, or the same key's written for another
/// chain. A member writes on the chain they have coins on (ARCADE, or Pepecoin testnet: a website's user, or anyone while
/// ARCADE is stalled), and is named in the group by the address of either. Only key-hash addresses (20 bytes) of one key.
fn same_person(a: &str, b: &str) -> bool {
    if a == b {
        return !a.is_empty();
    }
    let hash = |x: &str| arcade_ledger::address::decode_base58check(x).map(|(_, h)| h).filter(|h| h.len() == 20);
    matches!((hash(a), hash(b)), (Some(x), Some(y)) if x == y)
}

/// Whether member `x` wrote a line from `from`. Across chains only for one this arcade `read` on its own copy: the address
/// on a borrowed chain is one arcade's word, and counts only as the very address the group names.
fn wrote(x: &Value, from: &str, read: bool) -> bool {
    let a = x["address"].as_str().unwrap_or("");
    a == from || (read && same_person(a, from))
}

#[cfg(test)]
#[test]
fn a_member_is_one_person_on_every_chain() {
    let (arc, pep) = ("achnf6NhwsVzJESoZRsxzUxJQd5cfQ9vic", "ngqtCMKMFHQGqEdQJ1sXYF7uHkouup59cQ");
    assert!(same_person(arc, pep) && same_person(pep, arc) && same_person(arc, arc));
    assert!(!same_person(arc, "njxt8TyzxjHkfGEq4wMQp7vTuLaKievh9Y") && !same_person("", "") && !same_person("x", "y"));
    assert!(!same_person("ngqtCMKMFHQGqEdQJ1sXYF7uHkouup59cR", pep), "a wrong checksum is nobody's");
    let m = json!({"address": arc, "key": "aa"});
    assert!(wrote(&m, pep, true) && !wrote(&m, pep, false) && wrote(&m, arc, false), "another chain's address only as read here");
    let g = json!({"creator": "aa", "members": [m]});
    assert!(admin_wrote(&g, pep, true, "aa") && !admin_wrote(&g, pep, false, "aa") && !admin_wrote(&g, pep, true, "bb"));
}

/// A line opened with a group's key, written at `at`: what kind of row it makes. `from_address` is who wrote it, and
/// whether this arcade read that on its own copy of the chain ([`wrote`]).
pub fn line_kind(node: &Node, id: &str, (from_address, read): (&str, bool), sender: &str, text: &str, extra: &Value, at: u64) -> &'static str {
    let Some(mut g) = get(node, id) else { return "group" };
    let in_it = |g: &Value| g["members"].as_array().is_some_and(|m| m.iter().any(|x| wrote(x, from_address, read)));
    // Under a key the group has replaced since: only who is still a member (whoever was removed holds it for ever).
    let member = in_it(&g) && newer(&all(node), id).iter().all(|n| n["invited"].as_u64().is_some_and(|t| at < t) || in_it(n));
    // A member added people: the line names them (the invite went to them alone).
    if let Some(added) = extra.get(ADDED_KEY).and_then(|a| a.as_array()) {
        if member {
            let mut members = g["members"].as_array().cloned().unwrap_or_default();
            for m in added.iter().take(50) {
                if let Some(m) = newcomer(node, &g, &members, m) {
                    members.push(m);
                }
            }
            g["members"] = json!(members);
            let _ = put(node, &g);
            return "group_added";
        }
        return "group_stranger";
    }
    if text.starts_with(LEFT) {
        if member {
            let mut left = g["left"].as_array().cloned().unwrap_or_default();
            if !left.iter().any(|x| x == from_address) {
                left.push(json!(from_address));
                g["left"] = json!(left);
                let _ = put(node, &g);
            }
        }
        return "group_left";
    }
    if let Some(u) = text.strip_prefix(UPDATE) {
        if member && admin_wrote(&g, from_address, read, sender) {
            if let Ok(v) = serde_json::from_str::<Value>(u) {
                for k in ["admins", "description", "picture", "pinned"] {
                    if !v[k].is_null() {
                        g["v1"][k] = v[k].clone();
                    }
                }
                let _ = put(node, &g);
            }
        }
        return "group_update";
    }
    if member { "group" } else { "group_stranger" }
}

fn members_of(node: &Node, names: &[String]) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for n in names {
        let w = crate::msgsvc::who(node, n)?;
        out.push(json!({"tag": w["tag"], "key": w["key"], "address": w["address"]}));
    }
    Ok(out)
}

/// Seal and send one invite to every member (and ourselves), from our key.
fn send_invites(node: &Node, g: &Value) -> Result<(Vec<String>, u64), String> {
    send_invites_first(node, g, &[])
}

/// The longest payload of an invite to `people`: small pieces on ARCADE (crate::msgsvc::private_room) while all of
/// them fit one row of waiting transactions, else whole Class B transactions.
fn invite_room(node: &Node, len: usize, people: usize) -> usize {
    let room = crate::msgsvc::private_room(node, len);
    if env::private_count(len, room) * people.max(1) <= crate::chainlimit::LIMIT { room } else { env::MAX_PAYLOAD }
}

/// The invite to these members only (people just added).
fn send_invites_to(node: &Node, g: &Value, keys: &[String]) -> Result<(Vec<String>, u64), String> {
    let k = crate::msgsvc::keys(node)?;
    let body = Body::text(&format!("{INVITE}{}", g)).encode();
    let room = invite_room(node, body.len(), keys.len());
    let mut payloads = Vec::new();
    for key in keys {
        let pk: [u8; 32] = hex::decode(key).ok().and_then(|b| b.try_into().ok()).ok_or("bad member key")?;
        payloads.extend(env::private_within(&k.secret, &crypto_box::PublicKey::from(pk), &body, room));
    }
    crate::msgsvc::send_payloads(node, &payloads)
}

/// As send_invites, with these members' invites first.
fn send_invites_first(node: &Node, g: &Value, first: &[String]) -> Result<(Vec<String>, u64), String> {
    let k = crate::msgsvc::keys(node)?;
    let text = format!("{INVITE}{}", g);
    let body = Body::text(&text).encode();
    let mut payloads = Vec::new();
    let me = hex::encode(k.public_bytes());
    let mut keys: Vec<String> = g["members"].as_array().cloned().unwrap_or_default().iter().filter_map(|m| m["key"].as_str().map(String::from)).collect();
    keys.retain(|k| *k != me);
    // Newcomers first, then everyone else, our own copy last.
    keys.sort_by_key(|k| !first.contains(k));
    keys.push(me);
    let room = invite_room(node, body.len(), keys.len());
    for key in keys {
        let pk: [u8; 32] = hex::decode(&key).ok().and_then(|b| b.try_into().ok()).ok_or("bad member key")?;
        payloads.extend(env::private_within(&k.secret, &crypto_box::PublicKey::from(pk), &body, room));
    }
    crate::msgsvc::send_payloads(node, &payloads)
}

/// Make a group with these members (@tags or addresses; we are added ourselves).
pub fn create(node: &Node, name: &str, names: &[String], description: &str) -> Result<Value, String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 60 {
        return Err("a group name is 1-60 characters".into());
    }
    let k = crate::msgsvc::keys(node)?;
    let me = hex::encode(k.public_bytes());
    let mut members = members_of(node, names)?;
    let (my_address, my_tag, _) = crate::msgsvc::sender_key(node)?;
    if !members.iter().any(|m| m["key"] == me.as_str()) {
        members.push(json!({"tag": my_tag, "key": me, "address": my_address}));
    }
    let sk = crypto_box::SecretKey::generate(&mut rand_core::OsRng);
    let pk = *sk.public_key().as_bytes();
    let id = gid(&pk);
    let now = arcade_app::now();
    let g = json!({
        "id": id, "root": id, "name": name, "secret": hex::encode(sk.to_bytes()), "public": hex::encode(pk),
        "members": members, "creator": me, "rotated_from": Value::Null, "created": now, "invited": now,
        "v1": {"admins": [me], "description": description, "picture": Value::Null, "pinned": Value::Null},
    });
    let (txids, fee) = send_invites(node, &g)?;
    let mut kept = g.clone();
    kept["current"] = json!(true);
    kept["left"] = json!([]);
    put(node, &kept)?;
    Ok(json!({"id": id, "txids": txids, "fee": fee}))
}

/// Write a line to a group (text and/or a file), sealed to the group's key.
pub fn say(node: &Node, id: &str, text: &str, file: Option<arcade_msg::content::File>) -> Result<Value, String> {
    say_with(node, id, text, file, serde_json::Map::new())
}

/// The key in a line's sealed extras for what the app that wrote it says about it.
const META_KEY: &str = "app";
/// Its most, as JSON: a line is paid by the byte, and this is a note beside the words, not a second message.
const META_MOST: usize = 1024;

/// What an app says beside a line (send's meta): any small JSON object. The arcade carries it sealed with the line and
/// hands it back as it was (app_read), and never reads it: what it means is between the app's own readers. The words
/// stay the line for everything else, Messages and older arcades among them.
fn meta_of(meta: &Value) -> Result<serde_json::Map<String, Value>, String> {
    let mut extra = serde_json::Map::new();
    match meta {
        Value::Null => {}
        Value::Object(o) if o.is_empty() => {}
        Value::Object(_) if meta.to_string().len() <= META_MOST => {
            extra.insert(META_KEY.into(), meta.clone());
        }
        Value::Object(_) => return Err(format!("meta is at most {META_MOST} bytes of JSON")),
        _ => return Err("meta is a JSON object".into()),
    }
    Ok(extra)
}

/// A line from an app, with its meta.
pub fn app_say(node: &Node, id: &str, text: &str, file: Option<arcade_msg::content::File>, meta: &Value) -> Result<Value, String> {
    say_with(node, id, text, file, meta_of(meta)?)
}

fn say_with(node: &Node, id: &str, text: &str, file: Option<arcade_msg::content::File>, extra: serde_json::Map<String, Value>) -> Result<Value, String> {
    let g = get(node, id).ok_or("no such group")?;
    let k = crate::msgsvc::keys(node)?;
    let pk: [u8; 32] = hex::decode(g["public"].as_str().unwrap_or("")).ok().and_then(|b| b.try_into().ok()).ok_or("bad group key")?;
    let mut body = Body::text(text);
    body.file = file;
    body.extra = extra.clone();
    let (txids, fee) = crate::msgsvc::send_payloads(node, &env::private(&k.secret, &crypto_box::PublicKey::from(pk), &body.encode()))?;
    let (addr, _, _) = crate::msgsvc::sender_key(node)?;
    let row = json!({
        "id": txids[0], "txids": txids, "dir": "out", "peer": id, "group": id, "peer_address": addr, "from_address": addr,
        "sender": hex::encode(k.public_bytes()), "at": arcade_app::now(), "height": 0,
        "kind": if text.starts_with(LEFT) { "group_left" } else if text.starts_with(UPDATE) { "group_update" } else if extra.contains_key(ADDED_KEY) { "group_added" } else { "group" },
        "text": text, "file": body.file.as_ref().map(|f| json!({"name": f.name, "type": f.mime, "size": f.bytes.len()})),
        "extra": Value::Object(extra), "unread": false, "fee": fee,
    });
    crate::msgsvc::keep(node, &row, body.file.as_ref().map(|f| f.bytes.as_slice()))?;
    Ok(json!({"id": txids[0], "txids": txids, "fee": fee}))
}

pub fn leave(node: &Node, id: &str) -> Result<Value, String> {
    let r = say(node, id, &format!("{LEFT}{}", json!({"at": arcade_app::now()})), None)?;
    if let Some(mut g) = get(node, id) {
        g["current"] = json!(false);
        g["mine_left"] = json!(true);
        put(node, &g)?;
    }
    Ok(r)
}

/// Admin: change the V1.0 extras (description, picture as a small data URL, pinned message id, admins).
pub fn update(node: &Node, id: &str, changes: &Value) -> Result<Value, String> {
    let g = get(node, id).ok_or("no such group")?;
    let me = hex::encode(crate::msgsvc::keys(node)?.public_bytes());
    if !is_admin(&g, &me) {
        return Err("only the group's admins can change it".into());
    }
    let mut v = json!({});
    for k in ["admins", "description", "picture", "pinned"] {
        if !changes[k].is_null() {
            v[k] = changes[k].clone();
        }
    }
    if v["picture"].as_str().is_some_and(|p| p.len() > 6000) {
        return Err("the group picture must be small (about 4 KB); pick a smaller image".into());
    }
    let r = say(node, id, &format!("{UPDATE}{v}"), None)?;
    let mut g = g;
    for (k, x) in v.as_object().unwrap() {
        g["v1"][k] = x.clone();
    }
    put(node, &g)?;
    Ok(r)
}

/// Admin: remove members (by messaging key, "@tag" or address): a new key pair for everyone else.
pub fn remove(node: &Node, id: &str, keys: &[String]) -> Result<Value, String> {
    let g = get(node, id).ok_or("no such group")?;
    let me = hex::encode(crate::msgsvc::keys(node)?.public_bytes());
    if !is_admin(&g, &me) {
        return Err("only the group's admins can remove members".into());
    }
    let keys = &member_keys(&g, keys);
    if keys.is_empty() {
        return Err("nobody named is in this group".into());
    }
    if keys.iter().any(|k| *k == me) {
        return Err("to go yourself, leave the group".into());
    }
    let members: Vec<Value> = g["members"].as_array().cloned().unwrap_or_default().into_iter().filter(|m| !keys.iter().any(|k| m["key"] == k.as_str())).collect();
    let sk = crypto_box::SecretKey::generate(&mut rand_core::OsRng);
    let pk = *sk.public_key().as_bytes();
    let nid = gid(&pk);
    let now = arcade_app::now();
    let mut v1 = g["v1"].clone();
    if let Some(a) = v1["admins"].as_array() {
        v1["admins"] = json!(a.iter().filter(|x| !keys.iter().any(|k| *x == k.as_str())).cloned().collect::<Vec<_>>());
    }
    let ng = json!({
        // a group from before roots were kept has none: its id then is the root, as app_list shows it
        "id": nid, "root": if g["root"].is_string() { g["root"].clone() } else { json!(id) }, "name": g["name"], "secret": hex::encode(sk.to_bytes()), "public": hex::encode(pk),
        "members": members, "creator": if keys.iter().any(|k| g["creator"] == k.as_str()) { json!(me) } else { g["creator"].clone() }, "rotated_from": id, "created": g["created"], "invited": now, "v1": v1,
    });
    let (txids, fee) = send_invites(node, &ng)?;
    let mut old = g;
    old["current"] = json!(false);
    put(node, &old)?;
    let mut kept = ng;
    kept["current"] = json!(true);
    kept["left"] = json!([]);
    put(node, &kept)?;
    Ok(json!({"id": nid, "txids": txids, "fee": fee}))
}

/// The messaging keys of the members named by key, "@tag" or address (apps know members by tag and address).
fn member_keys(g: &Value, names: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for m in g["members"].as_array().into_iter().flatten() {
        let Some(key) = m["key"].as_str() else { continue };
        let named = names.iter().any(|n| {
            n == key || m["address"] == n.as_str() || n.strip_prefix('@').is_some_and(|t| m["tag"].as_str().is_some_and(|mt| mt.eq_ignore_ascii_case(t)))
        });
        if named && !out.iter().any(|k| k == key) {
            out.push(key.to_string());
        }
    }
    out
}

#[cfg(test)]
#[test]
fn members_are_named_by_key_tag_or_address() {
    let g = json!({"members": [{"tag": "Ann", "key": "aa", "address": "A1"}, {"tag": null, "key": "bb", "address": "B1"}, {"tag": "cy", "key": "cc", "address": "C1"}]});
    let k = |n: &[&str]| member_keys(&g, &n.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(k(&["@ann", "B1"]), ["aa", "bb"]);
    assert_eq!(k(&["cc", "@cy", "C1"]), ["cc"]);
    assert!(k(&["@nobody", "ann", ""]).is_empty());
}

/// Who may change a group: an admin from their own address; nobody by writing an admin's key into a line; and a removed
/// member not at all.
#[cfg(test)]
#[test]
fn only_admins_change_a_group_and_removed_members_are_out() {
    let t = crate::sitesvc::tests::setup();
    let node = &t.node;
    let pair = |b: u8| {
        let sk = crypto_box::SecretKey::from([b; 32]);
        (hex::encode(sk.to_bytes()), hex::encode(sk.public_key().as_bytes()), gid(sk.public_key().as_bytes()))
    };
    let (ann, bob, cat, puppet) = ("aa".repeat(32), "bb".repeat(32), "cc".repeat(32), "dd".repeat(32));
    let who = |k: &str, a: &str| json!({"tag": null, "key": k, "address": a});
    let group = |b: u8, from: Value, members: Value, creator: &str, invited: u64| {
        let (secret, public, id) = pair(b);
        (id.clone(), format!("{INVITE}{}", json!({"id": id, "root": "made up", "name": "G", "secret": secret, "public": public, "members": members, "creator": creator, "rotated_from": from, "created": 1, "invited": invited, "v1": {"admins": [creator]}})))
    };
    let (g0, text) = group(1, Value::Null, json!([who(&ann, "A"), who(&bob, "B"), who(&cat, "C")]), &ann, 100);
    assert_eq!(on_invite(node, &ann, &text), Some(g0.clone()));
    let admins = || get(node, &g0).unwrap()["v1"]["admins"].clone();
    let line = |id: &str, from: &str, key: &str, text: &str, extra: Value, at: u64| line_kind(node, id, (from, true), key, text, &extra, at);
    // Bob writes Ann's key into a line of his own: nothing changes. Ann's own line does.
    let up = |a: &[&str]| format!("{UPDATE}{}", json!({"admins": a}));
    line(&g0, "B", &ann, &up(&[&bob]), json!({}), 110);
    assert_eq!(admins(), json!([ann]));
    line(&g0, "A", &ann, &up(&[&ann, &cat]), json!({}), 111);
    assert_eq!(admins(), json!([ann, cat]));
    // Bob adds people: under no tag he picks, not in Ann's place, not under her key.
    let added = json!({ADDED_KEY: [{"tag": "ann", "key": puppet, "address": "P"}, {"tag": "x", "key": "ee".repeat(32), "address": "A"}, {"tag": "x", "key": ann, "address": "B2"}]});
    assert_eq!(line(&g0, "B", &bob, "B added", added, 112), "group_added");
    let m = get(node, &g0).unwrap()["members"].clone();
    assert_eq!((m.as_array().unwrap().len(), &m[3]), (4, &who(&puppet, "P")));
    // Bob is no admin: his new key for the group isn't taken. Cat's is, with the group's own root and creator.
    let (_, text) = group(2, json!(g0), json!([who(&bob, "B")]), &bob, 200);
    assert_eq!(on_invite(node, &bob, &text), None);
    let (g1, text) = group(3, json!(g0), json!([who(&ann, "A"), who(&cat, "C")]), &cat, 200);
    assert_eq!(on_invite(node, &cat, &text), Some(g1.clone()));
    let g = get(node, &g1).unwrap();
    assert_eq!((&g["creator"], &g["root"]), (&json!(ann), &json!("made up")));
    // Bob still holds the old key: what he wrote before stands, what he writes now is a stranger's. Ann, who hasn't
    // seen the new key yet, is still heard.
    assert_eq!(line(&g0, "B", &bob, "hi", json!({}), 199), "group");
    assert_eq!(line(&g0, "B", &bob, "hi", json!({}), 201), "group_stranger");
    assert_eq!(line(&g0, "B", &bob, "add", json!({ADDED_KEY: [who(&"ff".repeat(32), "F")]}), 201), "group_stranger");
    assert_eq!(line(&g0, "A", &ann, "hi", json!({}), 201), "group");
    // Cat's key had Cat as its only admin: Ann, its creator, removes Cat, and Cat makes no key from the first one again.
    let (g2, text) = group(4, json!(g1), json!([who(&ann, "A")]), &ann, 300);
    assert_eq!(on_invite(node, &ann, &text), Some(g2));
    let (_, text) = group(5, json!(g0), json!([who(&cat, "C"), who(&ann, "A")]), &cat, 400);
    assert_eq!(on_invite(node, &cat, &text), None);
}

/// Groups for the Messages tab: current ones, with their last line and unread count.
pub fn list(node: &Node) -> Value {
    let rows = crate::msgsvc::all(node);
    let mut out: Vec<Value> = all(node)
        .into_iter()
        .filter(|g| g["current"] == true)
        .map(|g| {
            let lineage: Vec<String> = lineage(node, &g);
            let lines: Vec<&Value> = rows.iter().filter(|m| (m["kind"] == "group" || m["kind"] == "group_added") && lineage.iter().any(|l| m["group"] == l.as_str())).collect();
            let last = lines.iter().max_by_key(|m| m["at"].as_u64().unwrap_or(0));
            json!({"id": g["id"], "name": g["name"], "members": g["members"], "v1": g["v1"], "left": g["left"],
                   "last": last.map(|m| json!({"text": m["text"], "at": m["at"], "dir": m["dir"]})),
                   "unread": lines.iter().filter(|m| m["unread"] == true).count()})
        })
        .collect();
    out.sort_by_key(|g| std::cmp::Reverse(g["last"]["at"].as_u64().unwrap_or(0)));
    json!(out)
}

/// A group and every key it had before (lines sealed to older keys are still its history).
fn lineage(node: &Node, g: &Value) -> Vec<String> {
    let mut ids = vec![g["id"].as_str().unwrap_or("").to_string()];
    let mut cur = g.clone();
    while let Some(prev) = cur["rotated_from"].as_str().and_then(|p| get(node, p)) {
        ids.push(prev["id"].as_str().unwrap_or("").to_string());
        cur = prev;
    }
    ids
}

pub fn thread(node: &Node, id: &str) -> Result<Value, String> {
    let g = get(node, id).ok_or("no such group")?;
    let ids = lineage(node, &g);
    let mut lines: Vec<Value> = crate::msgsvc::all(node).into_iter().filter(|m| (m["kind"] == "group" || m["kind"] == "group_added") && ids.iter().any(|l| m["group"] == l.as_str())).collect();
    lines.sort_by_key(|m| m["at"].as_u64().unwrap_or(0));
    let mut info = g.clone();
    if let Some(o) = info.as_object_mut() {
        o.remove("secret");
    }
    Ok(json!({"group": info, "lines": lines}))
}

pub fn mark_read(node: &Node, id: &str) -> Result<Value, String> {
    let g = get(node, id).ok_or("no such group")?;
    let ids = lineage(node, &g);
    let mut n = 0;
    for mut m in crate::msgsvc::all(node).into_iter().filter(|m| m["unread"] == true && ids.iter().any(|l| m["group"] == l.as_str())) {
        m["unread"] = json!(false);
        crate::msgsvc::rewrite(node, &m)?;
        n += 1;
    }
    Ok(json!({"read": n}))
}

// ---------------- groups for apps (arcade.groups, docs/compat/APP_API.md B3) ----------------

fn secret_of(g: &Value) -> Option<Vec<u8>> {
    hex::decode(g["secret"].as_str()?).ok().filter(|s| s.len() == 32)
}

/// The original's live room and key for a group: room = hex(sha512("arcade-group-room/1\n" || secret)[:16]),
/// key = sha512("arcade-group-live/1\n" || secret)[:32].
fn live(secret: &[u8], label: &str, n: usize) -> Vec<u8> {
    use sha2::Digest;
    let mut h = sha2::Sha512::new();
    h.update(label.as_bytes());
    h.update(secret);
    h.finalize()[..n].to_vec()
}

pub fn app_list(node: &Node) -> Result<Value, String> {
    let (me, _, _) = crate::msgsvc::sender_key(node)?;
    let my_key = crate::msgsvc::keys(node).map(|k| hex::encode(k.public_bytes())).unwrap_or_default();
    let gs: Vec<Value> = all(node)
        .into_iter()
        .filter(|g| g["current"] == true)
        .filter_map(|g| {
            let s = secret_of(&g)?;
            // root: the group's first id, the same through every new key (a removal gives the group a new id);
            // admin: whether we can remove members.
            Some(json!({"id": g["id"], "root": if g["root"].is_string() { g["root"].clone() } else { g["id"].clone() }, "admin": is_admin(&g, &my_key),
                        "description": g["v1"]["description"], "picture": g["v1"]["picture"], "pinned": g["v1"]["pinned"],
                        "name": g["name"], "room": hex::encode(live(&s, "arcade-group-room/1\n", 16)),
                        "members": g["members"].as_array().cloned().unwrap_or_default().iter().map(|m| json!({"tag": m["tag"], "address": m["address"]})).collect::<Vec<_>>()}))
        })
        .collect();
    Ok(json!({"me": me, "groups": gs}))
}

/// A kept line as apps read it; meta only when its writer gave one.
fn app_line(l: Value) -> Value {
    let mut v = json!({"txid": l["id"], "when": l["at"], "height": l["height"], "mine": l["dir"] != "in", "from": l["peer_address"], "text": l["text"]});
    if l["extra"][META_KEY].is_object() {
        v["meta"] = l["extra"][META_KEY].clone();
    }
    v
}

#[cfg(test)]
#[test]
fn an_apps_meta_goes_round_and_nothing_else_does() {
    let m = json!({"any": ["thing", 1], "n": {"x": null}});
    let mut body = Body::text("words");
    body.extra = meta_of(&m).unwrap();
    // As it goes on the chain and comes back.
    let back = Body::parse(&body.encode());
    assert_eq!(back.text, "words");
    let line = app_line(json!({"id": "t", "at": 5, "height": 1, "dir": "in", "peer_address": "A1", "text": back.text, "extra": Value::Object(back.extra)}));
    assert_eq!((&line["meta"], &line["text"], &line["mine"]), (&m, &json!("words"), &json!(false)));
    // The arcade's own extras (members added) are not the app's, and a line without meta is as it was.
    let plain = app_line(json!({"id": "t", "at": 5, "height": 1, "dir": "out", "peer_address": "A1", "text": "x", "extra": {"added": [1]}}));
    assert!(plain.get("meta").is_none() && plain["mine"] == true);
    assert!(meta_of(&Value::Null).unwrap().is_empty() && meta_of(&json!({})).unwrap().is_empty());
    assert!(meta_of(&json!("text")).is_err() && meta_of(&json!([1])).is_err());
    assert!(meta_of(&json!({"x": "y".repeat(META_MOST)})).is_err());
}

pub fn app_read(node: &Node, id: &str, after: u64, limit: usize) -> Result<Value, String> {
    let t = thread(node, id).map_err(|_| "not a group of yours".to_string())?;
    let lines: Vec<Value> = t["lines"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|l| l["at"].as_u64().unwrap_or(0) > after)
        .take(limit.clamp(1, 1000))
        .map(app_line)
        .collect();
    Ok(json!({"lines": lines}))
}

/// Seal text for the group's live room (secretbox under the group's live key, base64(nonce || box)).
pub fn seal_live(node: &Node, id: &str, text: &str) -> Result<Value, String> {
    let key = live_key(node, id)?;
    Ok(json!({"sealed": crate::secretbox::seal(&key, text.as_bytes())}))
}

pub fn open_live(node: &Node, id: &str, sealed: &str) -> Result<Value, String> {
    let key = live_key(node, id)?;
    let text = crate::secretbox::open(&key, sealed).ok().and_then(|p| String::from_utf8(p).ok());
    Ok(json!({"text": text}))
}

/// The group's live-room key: sha512("arcade-group-live/1\n" || group secret)[..32].
fn live_key(node: &Node, id: &str) -> Result<[u8; 32], String> {
    let g = get(node, id).ok_or("not a group of yours")?;
    Ok(live(&secret_of(&g).ok_or("bad group key")?, "arcade-group-live/1\n", 32).try_into().unwrap())
}

/// Add members to a group: the invite (with the key) goes to them alone, and one line to the
/// group names them so everyone's member list takes them in.
pub fn add(node: &Node, id: &str, names: &[String]) -> Result<Value, String> {
    let mut g = get(node, id).ok_or("not a group of yours")?;
    if names.len() > 50 {
        return Err("at most 50 members at a time".into());
    }
    let mut members = g["members"].as_array().cloned().unwrap_or_default();
    let mut added = Vec::new();
    for m in members_of(node, names)? {
        if !members.iter().any(|x| x["key"] == m["key"]) {
            added.push(m["key"].as_str().unwrap_or("").to_string());
            members.push(m);
        }
    }
    g["members"] = json!(members);
    g["invited"] = json!(arcade_app::now());
    let mut sent = g.clone();
    if let Some(o) = sent.as_object_mut() {
        o.remove("current");
        o.remove("left");
        o.remove("mine_left");
    }
    if added.is_empty() {
        return Err("everybody named is already in this group".into());
    }
    // The key goes to the people added, and nobody else; one line sealed to the group tells
    // everyone already in it who joined (original arcades show it as a chat line).
    let (mut txids, mut fee) = send_invites_to(node, &sent, &added)?;
    put(node, &g)?;
    let newcomers: Vec<Value> = members.iter().filter(|m| m["key"].as_str().is_some_and(|k| added.iter().any(|a| a == k))).cloned().collect();
    let names: Vec<String> = newcomers.iter().map(|m| m["tag"].as_str().map(|t| format!("@{t}")).unwrap_or_else(|| m["address"].as_str().unwrap_or("").to_string())).collect();
    let (_, my_tag, _) = crate::msgsvc::sender_key(node)?;
    let who = my_tag.map(|t| format!("@{t}")).unwrap_or_else(|| "A member".into());
    let mut extra = serde_json::Map::new();
    extra.insert(ADDED_KEY.into(), json!(newcomers));
    match say_with(node, id, &format!("{who} added {}", names.join(", ")), None, extra) {
        Ok(r) => {
            txids.extend(r["txids"].as_array().cloned().unwrap_or_default().into_iter().filter_map(|t| t.as_str().map(String::from)));
            fee += r["fee"].as_u64().unwrap_or(0);
        }
        Err(e) => return Err(format!("{} invited, but the line telling the group failed: {e}", names.join(", "))),
    }
    let mut info = g.clone();
    if let Some(o) = info.as_object_mut() {
        o.remove("secret");
    }
    Ok(json!({"group": info, "txids": txids, "fee": fee}))
}
