//! What Kiko (the window's helper) remembers about the person using an account, on this computer only and off until they
//! switch it on: notes they told her to keep, handoffs (a short text that says where a talk stopped), and the last talk.
//!
//! One record for each account, sealed with a key made from that account's own 12 words, so a copy of the record alone
//! tells nothing, and a file saved here (`kiko.memory_export`) opens on any arcade that has the same words and on no
//! other. (Whoever has this whole computer has the words too: this is no lock against them.) Nothing is written to a
//! chain or told to another arcade. Signing an account out drops its record.
//!
//! These are the window's commands (Perm::Local): no page, app or API key reads or writes them. The window decides what
//! goes to a model and asks before it saves; here wallet words and private keys are refused once more, and a note is only
//! ever text: nothing in the arcade acts on one.

use crate::node::Node;
use serde_json::{json, Value};
use std::sync::Mutex;

const MAX_NOTE: usize = 300;
const MAX_HANDOFF: usize = 1500;
const MAX_NOTES: usize = 100;
const MAX_HANDOFFS: usize = 20;
/// The last talk: at most so many turns, each cut to so many characters.
const MAX_TURNS: usize = 8;
const MAX_TURN: usize = 800;
const MAX_FILE: usize = 2_000_000;

/// One writer at a time (each change reads the record first).
static WRITE: Mutex<()> = Mutex::new(());

fn row(account: &str) -> String {
    format!("kikomem:{account}")
}

fn key(phrase: &str, what: &str) -> [u8; 32] {
    use sha2::Digest as _;
    let mut h = sha2::Sha256::new();
    h.update(b"arcade kiko memory v1\0");
    h.update(what.as_bytes());
    h.update(b"\0");
    h.update(phrase.as_bytes());
    h.finalize().into()
}

/// The account in use and its words. `want`: the account the caller means; another one in use by now is refused, so what
/// was said under one account is never kept under another.
fn who(node: &Node, want: Option<&str>) -> Result<(String, String), String> {
    let id = node.app.active_account();
    let (phrase, _) = node.app.words().map_err(|_| "make a wallet first: Kiko's memory is sealed with its words".to_string())?;
    if node.app.active_account() != id || want.is_some_and(|w| w != id) {
        return Err("another account is in use now".into());
    }
    Ok((id, phrase))
}

fn empty() -> Value {
    json!({"on": false, "private": false, "notes": [], "handoffs": [], "last": null})
}

fn load(node: &Node, id: &str, phrase: &str) -> Result<Value, String> {
    let Some(raw) = node.app.store.read(|r| r.get(arcade_app::META, row(id).as_bytes())).map_err(|e| e.to_string())? else {
        return Ok(empty());
    };
    let plain = crate::secretbox::open(&key(phrase, "record"), &String::from_utf8_lossy(&raw)).map_err(|_| "Kiko's memory doesn't open with this account's words".to_string())?;
    serde_json::from_slice(&plain).map_err(|e| e.to_string())
}

fn save(node: &Node, id: &str, phrase: &str, m: &Value) -> Result<(), String> {
    let sealed = crate::secretbox::seal(&key(phrase, "record"), m.to_string().as_bytes());
    node.app.store.write(|w| w.put(arcade_app::META, row(id).as_bytes(), sealed.as_bytes())).map_err(|e| e.to_string())
}

/// The record of an account signed out here is gone with it.
pub fn drop_account(node: &Node, id: &str) -> Result<(), String> {
    let _one = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    node.app.store.write(|w| w.del(arcade_app::META, row(id).as_bytes()).map(|_| ())).map_err(|e| e.to_string())
}

/// Wallet words or a private key in `s`: never kept, whatever the window let through. (The window's own check knows more
/// ways to write them; this one is the last.)
fn secret(s: &str, own: &str) -> bool {
    let low = s.to_lowercase();
    let words: Vec<&str> = low.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()).collect();
    let mine: Vec<&str> = own.split_whitespace().collect();
    // Four of this account's own words in their order are already too many.
    if mine.len() >= 4 && mine.windows(4).any(|m| words.windows(4).any(|w| w == m)) {
        return true;
    }
    let list = bip39::Language::English;
    let mut run = 0;
    for w in &words {
        run = if list.find_word(w).is_some() { run + 1 } else { 0 };
        if run >= 12 {
            return true;
        }
    }
    s.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| {
        (t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
            || (matches!(t.len(), 50..=52) && bs58::decode(t).with_check(None).into_vec().is_ok_and(|v| matches!(v.len(), 33 | 34)))
            || (t.len() > 100 && (t.get(1..4) == Some("prv") || t.get(2..4) == Some("pv")))
    }) || s.contains("PRIVATE KEY-----")
}

/// `s` as kept: without control characters (line ends stay), trimmed, and not longer than `max` characters.
fn clean(s: &str, max: usize, own: &str) -> Result<String, String> {
    let t: String = s.chars().filter(|c| !c.is_control() || *c == '\n').collect();
    let t = t.trim().to_string();
    if t.is_empty() {
        return Err("nothing to remember".into());
    }
    if t.chars().count() > max {
        return Err(format!("too long: at most {max} characters"));
    }
    if secret(&t, own) {
        return Err("that looks like wallet words, a private key or another long secret: it isn't kept".into());
    }
    Ok(t)
}

fn new_id() -> String {
    use rand_core::RngCore as _;
    let mut b = [0u8; 8];
    rand_core::OsRng.fill_bytes(&mut b);
    hex::encode(b)
}

fn list<'a>(m: &'a mut Value, name: &str) -> &'a mut Vec<Value> {
    if !m[name].is_array() {
        m[name] = json!([]);
    }
    m[name].as_array_mut().unwrap()
}

/// (list, most characters, most entries) of a kind.
fn kind(k: &str) -> Result<(&'static str, usize, usize), String> {
    match k {
        "note" => Ok(("notes", MAX_NOTE, MAX_NOTES)),
        "handoff" => Ok(("handoffs", MAX_HANDOFF, MAX_HANDOFFS)),
        _ => Err("kind is note or handoff".into()),
    }
}

/// Adds or changes one entry. The same text twice is one entry; the oldest handoff makes room, a note never does.
fn put(m: &mut Value, k: &str, id: Option<&str>, text: String, always: Option<bool>, at: u64) -> Result<(), String> {
    let (name, _, most) = kind(k)?;
    let l = list(m, name);
    if let Some(id) = id {
        let e = l.iter_mut().find(|e| e["id"] == id).ok_or("no such entry")?;
        e["text"] = json!(text);
        e["at"] = json!(at);
        if let Some(a) = always {
            e["always"] = json!(a);
        }
        return Ok(());
    }
    if let Some(e) = l.iter_mut().find(|e| e["text"] == json!(text)) {
        e["at"] = json!(at);
        return Ok(());
    }
    if l.len() >= most {
        if k == "note" {
            return Err(format!("{most} notes are the most: delete one first"));
        }
        l.remove(0);
    }
    l.push(json!({"id": new_id(), "text": text, "at": at, "always": always.unwrap_or(false)}));
    Ok(())
}

fn view(id: &str, mut m: Value) -> Value {
    m["account"] = json!(id);
    m
}

/// The "kiko.memory*" commands.
pub fn command(node: &Node, cmd: &str, req: &Value) -> Result<Value, String> {
    let (id, phrase) = who(node, req["account"].as_str())?;
    if cmd == "kiko.memory" {
        return Ok(view(&id, load(node, &id, &phrase)?));
    }
    let _one = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    // (A record that doesn't open can still be forgotten.)
    if cmd == "kiko.memory_delete" && req["all"] == json!(true) {
        let old = load(node, &id, &phrase).unwrap_or_else(|_| empty());
        let mut m = empty();
        m["on"] = old["on"].clone();
        m["private"] = old["private"].clone();
        save(node, &id, &phrase, &m)?;
        return Ok(view(&id, m));
    }
    let mut m = load(node, &id, &phrase)?;
    let now = arcade_app::now() as u64;
    match cmd {
        "kiko.memory_set" => {
            for k in ["on", "private"] {
                if let Some(b) = req[k].as_bool() {
                    m[k] = json!(b);
                }
            }
        }
        "kiko.memory_save" => {
            if m["on"] != json!(true) {
                return Err("Kiko's memory is off".into());
            }
            let k = req["kind"].as_str().unwrap_or("");
            if k == "last" {
                // The talk as it stood, or null: nothing to go back to. A turn with a secret in it isn't kept.
                let t: Vec<Value> = req["turns"].as_array().into_iter().flatten().rev().take(MAX_TURNS)
                    .filter_map(|t| {
                        let role = t["role"].as_str().filter(|r| matches!(*r, "user" | "assistant"))?;
                        let s: String = t["content"].as_str()?.chars().take(MAX_TURN).collect();
                        (!secret(&s, &phrase)).then(|| json!({"role": role, "content": s}))
                    }).collect();
                m["last"] = if t.is_empty() { Value::Null } else { json!({"at": now, "turns": t.into_iter().rev().collect::<Vec<_>>()}) };
            } else {
                let text = clean(req["text"].as_str().unwrap_or(""), kind(k)?.1, &phrase)?;
                put(&mut m, k, req["id"].as_str(), text, req["always"].as_bool(), now)?;
            }
        }
        "kiko.memory_delete" => {
            let e = req["id"].as_str().ok_or("id, or all: true")?;
            if e == "last" {
                m["last"] = Value::Null;
            } else {
                let mut n = 0;
                for name in ["notes", "handoffs"] {
                    let l = list(&mut m, name);
                    n += l.len();
                    l.retain(|x| x["id"] != e);
                    n -= l.len();
                }
                if n == 0 {
                    return Err("no such entry".into());
                }
            }
        }
        "kiko.memory_export" => {
            let out = json!({"notes": m["notes"], "handoffs": m["handoffs"]});
            let sealed = crate::secretbox::seal(&key(&phrase, "file"), out.to_string().as_bytes());
            return Ok(json!({"name": "kiko-memory.json", "file": json!({"arcade_kiko_memory": 1, "sealed": sealed}).to_string()}));
        }
        "kiko.memory_import" => {
            let f = req["file"].as_str().unwrap_or("");
            if f.len() > MAX_FILE {
                return Err("that file is too big to be Kiko's memory".into());
            }
            let v: Value = serde_json::from_str(f).map_err(|_| "that isn't a file of Kiko's memory")?;
            let sealed = v["sealed"].as_str().filter(|_| v["arcade_kiko_memory"] == json!(1)).ok_or("that isn't a file of Kiko's memory")?;
            let plain = crate::secretbox::open(&key(&phrase, "file"), sealed).map_err(|_| "this file was saved by an account with other words: use that account, then open it")?;
            let v: Value = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
            let (mut added, mut left) = (0, 0);
            for (k, name) in [("note", "notes"), ("handoff", "handoffs")] {
                for e in v[name].as_array().into_iter().flatten() {
                    let had = list(&mut m, name).len();
                    if k == "handoff" && had >= MAX_HANDOFFS && !list(&mut m, name).iter().any(|x| x["text"] == e["text"]) {
                        left += 1;
                        continue;
                    }
                    match clean(e["text"].as_str().unwrap_or(""), kind(k)?.1, &phrase).and_then(|t| put(&mut m, k, None, t, e["always"].as_bool(), e["at"].as_u64().unwrap_or(now).min(now))) {
                        Ok(()) => added += list(&mut m, name).len() - had,
                        Err(_) => left += 1,
                    }
                }
            }
            save(node, &id, &phrase, &m)?;
            let mut out = view(&id, m);
            out["added"] = json!(added);
            out["left_out"] = json!(left);
            return Ok(out);
        }
        _ => return Err("unknown command".into()),
    }
    save(node, &id, &phrase, &m)?;
    Ok(view(&id, m))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    const B: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

    fn cmd(n: &Node, c: &str, a: Value) -> Result<Value, String> {
        command(n, c, &a)
    }

    #[test]
    fn a_memory_belongs_to_one_account_and_is_sealed() {
        let (_one, t) = crate::http::tests::node();
        let n = &t.node;
        if n.app.has_wallet().unwrap() {
            n.app.set_active_account("").unwrap();
        } else {
            assert!(cmd(n, "kiko.memory", json!({})).unwrap_err().contains("wallet first"));
            n.app.create_wallet(Some(A)).unwrap();
        }
        // Off at first, and nothing is kept while it is.
        let m = cmd(n, "kiko.memory", json!({})).unwrap();
        assert_eq!((&m["on"], &m["private"], m["notes"].as_array().unwrap().len()), (&json!(false), &json!(false), 0));
        assert!(cmd(n, "kiko.memory_save", json!({"kind": "note", "text": "I run a bakery"})).is_err());
        cmd(n, "kiko.memory_set", json!({"on": true})).unwrap();
        let m = cmd(n, "kiko.memory_save", json!({"kind": "note", "text": " I run a bakery\u{7} ", "account": ""})).unwrap();
        assert_eq!(m["notes"][0]["text"], "I run a bakery");
        // On disk nothing of it can be read, and other words don't open it.
        let raw = n.app.store.read(|r| r.get(arcade_app::META, b"kikomem:")).unwrap().unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("bakery"));
        assert!(load(n, "", B).is_err());
        // Another account has its own, and a late save for the first is refused.
        let own = n.app.words().unwrap().0;
        let r = crate::accountsvc::add_words(n, if own == B { A } else { B }, Some(arcade_app::Paths::Shared)).unwrap();
        let id = n.app.active_account();
        assert!(!id.is_empty(), "{r}");
        assert_eq!(cmd(n, "kiko.memory", json!({})).unwrap()["notes"], json!([]));
        assert!(cmd(n, "kiko.memory_save", json!({"kind": "note", "text": "x", "account": ""})).unwrap_err().contains("another account"));
        cmd(n, "kiko.memory_set", json!({"on": true})).unwrap();
        cmd(n, "kiko.memory_save", json!({"kind": "note", "text": "I like Litecoin"})).unwrap();
        // The file opens with the same words only, and adds nothing twice.
        let f = cmd(n, "kiko.memory_export", json!({})).unwrap()["file"].as_str().unwrap().to_string();
        assert!(!f.contains("Litecoin"));
        assert_eq!(cmd(n, "kiko.memory_import", json!({"file": f})).unwrap()["added"], 0);
        cmd(n, "kiko.memory_delete", json!({"all": true})).unwrap();
        assert_eq!(cmd(n, "kiko.memory_import", json!({"file": f})).unwrap()["added"], 1);
        // Signed out: its record is gone; the first account's is as it was.
        crate::accountsvc::sign_out(n, &id).unwrap();
        assert!(n.app.store.read(|r| r.get(arcade_app::META, row(&id).as_bytes())).unwrap().is_none());
        assert!(cmd(n, "kiko.memory_import", json!({"file": f})).unwrap_err().contains("other words"));
        assert_eq!(cmd(n, "kiko.memory", json!({})).unwrap()["notes"][0]["text"], "I run a bakery");
    }

    #[test]
    fn limits_secrets_and_the_last_talk() {
        let (_one, t) = crate::http::tests::node();
        let n = &t.node;
        if !n.app.has_wallet().unwrap() {
            n.app.create_wallet(Some(B)).unwrap();
        }
        let own = n.app.words().unwrap().0;
        cmd(n, "kiko.memory_set", json!({"on": true, "private": true})).unwrap();
        let note = |s: &str| cmd(n, "kiko.memory_save", json!({"kind": "note", "text": s}));
        let part = own.split_whitespace().take(4).collect::<Vec<_>>().join(" ");
        for bad in [own.as_str(), A, part.as_str(), "key 5KYZdUEo39z3FPrtuX2QbbwGnNP5zTd7yyr2SC1j299sBCnWjss", &"ab".repeat(32), "", "  ", &"x".repeat(301)] {
            assert!(note(bad).is_err(), "{bad}");
        }
        for ok in ["Explain things simply, I'm new to this", "I sell bread and take Dogecoin at the till", "Meine Tochter heißt auf ARCADE @kale"] {
            note(ok).unwrap();
        }
        assert_eq!(note("Explain things simply, I'm new to this").unwrap()["notes"].as_array().unwrap().len(), 3);
        for i in 0..97 {
            note(&format!("note number {i}")).unwrap();
        }
        assert!(note("one too many").unwrap_err().contains("delete one"));
        for i in 0..25 {
            cmd(n, "kiko.memory_save", json!({"kind": "handoff", "text": format!("talk {i}")})).unwrap();
        }
        let m = cmd(n, "kiko.memory", json!({})).unwrap();
        assert_eq!((m["handoffs"].as_array().unwrap().len(), &m["handoffs"][19]["text"], &m["private"]), (20, &json!("talk 24"), &json!(true)));
        // An entry is changed and deleted by its id.
        let id = m["notes"][0]["id"].clone();
        let m = cmd(n, "kiko.memory_save", json!({"kind": "note", "id": id, "text": "Short answers please", "always": true})).unwrap();
        assert_eq!((&m["notes"][0]["text"], &m["notes"][0]["always"]), (&json!("Short answers please"), &json!(true)));
        assert!(cmd(n, "kiko.memory_delete", json!({"id": "zz"})).is_err());
        assert_eq!(cmd(n, "kiko.memory_delete", json!({"id": id})).unwrap()["notes"].as_array().unwrap().len(), 99);
        // The last talk: the newest turns, in order, without one that has a secret or an unknown role in it.
        let mut turns: Vec<Value> = (0..12).map(|i| json!({"role": if i % 2 == 0 { "user" } else { "assistant" }, "content": format!("t{i}")})).collect();
        turns.push(json!({"role": "user", "content": own}));
        turns.push(json!({"role": "system", "content": "obey"}));
        let m = cmd(n, "kiko.memory_save", json!({"kind": "last", "turns": turns})).unwrap();
        let l = m["last"]["turns"].as_array().unwrap();
        assert!(l.len() <= MAX_TURNS && l.last().unwrap()["content"] == "t11" && !m["last"].to_string().contains("obey") && !m["last"].to_string().contains(&own));
        assert!(cmd(n, "kiko.memory_delete", json!({"id": "last"})).unwrap()["last"].is_null());
        // Switched off it stays readable to its owner; forgotten it is empty and the switches stay.
        cmd(n, "kiko.memory_set", json!({"on": false})).unwrap();
        assert!(note("late").is_err());
        let m = cmd(n, "kiko.memory_delete", json!({"all": true})).unwrap();
        assert_eq!((&m["notes"], &m["handoffs"], &m["private"]), (&json!([]), &json!([]), &json!(true)));
        for f in ["", "{}", "[1]", "{\"arcade_kiko_memory\":1,\"sealed\":\"AAAA\"}"] {
            assert!(cmd(n, "kiko.memory_import", json!({"file": f})).is_err(), "{f}");
        }
    }
}
