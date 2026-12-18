//! What sites and games on a chain save here (their localStorage), when the operator has turned it on (Options, or ☰ in
//! the Browser; off by default).
//!
//! The Browser shows a site in an opaque origin, where a browser gives no localStorage, and that stays so: the sandbox
//! isn't loosened. The page is given one of its own by a script put first in it (shims/localstorage.js), and what it
//! saves goes to the Browser's window, which hands it to this arcade ("browse.saves_put"). Each name's site has a shelf
//! of its own, as does each inscription opened by id.
//!
//! A page is served with its shelf only when the Browser asked for it with the shelf's pass (`?saves=<pass>`, a mac keyed
//! by this arcade's identity, from "browse.saves_pass": the window's command, never a page's or the web API's). So a
//! page can't read another's saves by fetching or framing it, another website on this computer gets the page as it is on
//! the chain, and a pass reaches its own shelf alone. A private tab asks for none. What is served is screened as the
//! chain has it, before the script goes in. Limits are arcade.storage's.

use crate::node::Node;
use serde_json::{json, Map, Value};
use std::sync::Mutex;

const MAX_KEY: usize = 256;
const MAX_VALUE: usize = 65_536;
const MAX_TOTAL: usize = 1_048_576;
const MAX_KEYS: usize = 1000;
const MAX_SITES: usize = 500;
/// {on, sites: {<site>: {title, at, size}}}; a site's items are in "sitesave:<site>".
const INDEX: &str = "sitesaves";

/// One writer at a time (a put reads the shelf first).
static WRITE: Mutex<()> = Mutex::new(());
/// The least time between two writes of one site's shelf: each is the whole shelf (up to a MiB or so), and a page
/// that saves without pause would otherwise keep the store writing. (The window gathers what comes meanwhile.)
const GAP: std::time::Duration = std::time::Duration::from_millis(300);
static LAST: Mutex<Option<std::collections::HashMap<String, std::time::Instant>>> = Mutex::new(None);

/// Waits until `site` may be written again, and marks it written now.
fn pace(site: &str) {
    let wait = {
        let mut g = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let m = g.get_or_insert_with(Default::default);
        let now = std::time::Instant::now();
        if m.len() > 1000 {
            m.retain(|_, at| *at > now);
        }
        let at = m.get(site).map_or(now, |last| (*last + GAP).max(now));
        m.insert(site.to_string(), at);
        at - now
    };
    std::thread::sleep(wait);
}

fn meta_get(node: &Node, k: &str) -> Value {
    node.app.store.read(|r| r.get(arcade_app::META, k.as_bytes())).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or(Value::Null)
}

fn index(node: &Node) -> Value {
    Some(meta_get(node, INDEX)).filter(Value::is_object).unwrap_or_else(|| json!({"on": false, "sites": {}}))
}

fn shelf_key(site: &str) -> String {
    format!("sitesave:{site}")
}

fn items_of(node: &Node, site: &str) -> Map<String, Value> {
    meta_get(node, &shelf_key(site)).as_object().cloned().unwrap_or_default()
}

/// The index and a site's items (None: gone), as one write.
fn write(node: &Node, index: &Value, site: &str, items: Option<&Map<String, Value>>) -> Result<(), String> {
    let (ix, items) = (index.to_string(), items.map(|i| json!(i).to_string()));
    node.app.store.write(|w| {
        match &items {
            Some(i) => w.put(arcade_app::META, shelf_key(site).as_bytes(), i.as_bytes())?,
            None => {
                w.del(arcade_app::META, shelf_key(site).as_bytes())?;
            }
        }
        w.put(arcade_app::META, INDEX.as_bytes(), ix.as_bytes())
    }).map_err(|e| e.to_string())
}

pub fn on(node: &Node) -> bool {
    index(node)["on"] == json!(true)
}

/// A shelf's name as the Browser gives it: "<chain>/<name>" for a name's site, "insc/<id>" for an inscription.
fn site_ok(site: &str) -> Option<String> {
    let s = site.trim().to_lowercase();
    let (chain, name) = s.split_once('/')?;
    let ok = !chain.is_empty() && chain.len() <= 32 && chain.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !name.is_empty() && name.len() <= 300 && !name.chars().any(|c| c == '/' || c.is_control() || c.is_whitespace());
    ok.then_some(s)
}

fn pass(node: &Node, site: &str) -> String {
    format!("{}.{}", hex::encode(site), crate::http::saves_mac(node, site))
}

/// The shelf a pass opens, if this arcade made the pass.
fn site_of(node: &Node, pass: &str) -> Option<String> {
    let (site, mac) = pass.split_once('.')?;
    let site = String::from_utf8(hex::decode(site).ok()?).ok()?;
    crate::http::same_mac(mac, &crate::http::saves_mac(node, &site)).then_some(site)
}

/// JSON as part of a script, in a page of any encoding.
fn in_script(v: &Value) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        match c {
            '<' | '>' | '&' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if c.is_ascii() => out.push(c),
            c => c.encode_utf16(&mut [0; 2]).iter().for_each(|u| out.push_str(&format!("\\u{u:04x}"))),
        }
    }
    out
}

/// An HTML page asked for with its shelf's pass: its type and bytes with its localStorage in it. None: served as it is.
pub fn dress(node: &Node, query: &str, ctype: &str, html: &[u8]) -> Option<(String, Vec<u8>)> {
    let pass = query.split('&').find_map(|kv| kv.strip_prefix("saves="))?;
    let lower = ctype.to_ascii_lowercase();
    if !lower.trim_start().starts_with("text/html") {
        return None;
    }
    let site = site_of(node, pass)?;
    if !on(node) {
        return None;
    }
    // A UTF-16 page (its byte order mark first) can't take a script in ASCII before it: served as it is.
    if html.starts_with(b"\xFF\xFE") || html.starts_with(b"\xFE\xFF") {
        return None;
    }
    let init = in_script(&json!({"pass": pass, "items": items_of(node, &site)}));
    let script = format!("{}({init});", include_str!("shims/localstorage.js").trim_end());
    // The page's own word on its encoding may come too late to be read after the script: told with the type.
    let head = String::from_utf8_lossy(&html[..html.len().min(1024)]).to_ascii_lowercase().replace(['"', '\'', ' '], "");
    let label: String = head.split_once("charset=").map(|(_, r)| r.chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')).collect()).unwrap_or_default();
    // (A page that says UTF-16 in its bytes is read as UTF-8, as a browser does.)
    let label = if label.starts_with("utf-16") { "utf-8".to_string() } else { label };
    let ctype = if !lower.contains("charset") && !label.is_empty() { format!("text/html; charset={label}") } else { ctype.to_string() };
    Some((ctype, crate::http::script_first(html, &script)))
}

fn size(items: &Map<String, Value>) -> usize {
    items.iter().map(|(k, v)| k.chars().count() + v.as_str().map_or(0, |v| v.chars().count())).sum()
}

/// What a page saved: `items` {key: value, or null for one removed}. All of it, or an error and nothing.
fn put(node: &Node, pass: &str, items: &Value, title: &str) -> Result<Value, String> {
    let site = site_of(node, pass).ok_or("no such pass")?;
    pace(&site);
    let _one = WRITE.lock().unwrap();
    let mut ix = index(node);
    if ix["on"] != json!(true) {
        return Err("saving is off".into());
    }
    let mut shelf = items_of(node, &site);
    for (k, v) in items.as_object().ok_or("saved must be an object")? {
        match v {
            Value::String(t) => {
                if k.is_empty() || k.chars().count() > MAX_KEY {
                    return Err("a key is 1 to 256 characters".into());
                }
                if t.chars().count() > MAX_VALUE {
                    return Err("a value is at most 65,536 characters".into());
                }
                shelf.insert(k.clone(), v.clone());
            }
            Value::Null => {
                shelf.remove(k);
            }
            _ => return Err("a value is text, or null to remove it".into()),
        }
    }
    let size = size(&shelf);
    if shelf.len() > MAX_KEYS || size > MAX_TOTAL {
        return Err("a site may keep at most 1000 keys and 1,048,576 characters in all".into());
    }
    let sites = ix["sites"].as_object_mut().ok_or("the list of saves can't be read")?;
    if shelf.is_empty() {
        sites.remove(&site);
        return write(node, &ix, &site, None).map(|_| json!({}));
    }
    if !sites.contains_key(&site) && sites.len() >= MAX_SITES {
        return Err("too many sites have saves here: delete some".into());
    }
    let title: String = title.chars().filter(|c| !c.is_control()).take(120).collect();
    sites.insert(site.clone(), json!({"title": title, "at": arcade_app::now(), "size": size}));
    write(node, &ix, &site, Some(&shelf)).map(|_| json!({}))
}

/// Every site with saves, the latest first, each key with the beginning of its value.
fn list(node: &Node) -> Value {
    let ix = index(node);
    let mut sites: Vec<Value> = ix["sites"].as_object().into_iter().flatten().map(|(site, v)| {
        let items: Vec<Value> = items_of(node, site).iter().map(|(k, v)| {
            let t = v.as_str().unwrap_or("");
            json!({"key": k, "size": t.chars().count(), "text": t.chars().take(160).collect::<String>()})
        }).collect();
        json!({"site": site, "title": v["title"], "at": v["at"], "size": v["size"], "items": items})
    }).collect();
    sites.sort_by_key(|v| std::cmp::Reverse(v["at"].as_u64().unwrap_or(0)));
    json!({"on": ix["on"] == json!(true), "sites": sites})
}

/// `key` of `site`, or all of `site`.
fn delete(node: &Node, site: &str, key: Option<&str>) -> Result<Value, String> {
    let _one = WRITE.lock().unwrap();
    let mut ix = index(node);
    let mut shelf = items_of(node, site);
    match key {
        Some(k) => drop(shelf.remove(k)),
        None => shelf.clear(),
    }
    let left = size(&shelf);
    if let Some(sites) = ix["sites"].as_object_mut() {
        if shelf.is_empty() {
            sites.remove(site);
        } else if let Some(v) = sites.get_mut(site) {
            v["size"] = json!(left);
        }
    }
    write(node, &ix, site, (!shelf.is_empty()).then_some(&shelf))?;
    Ok(json!({}))
}

/// The Browser's "browse.saves*" commands (this computer's window only: Perm::Local).
pub fn command(node: &Node, cmd: &str, req: &Value) -> Result<Value, String> {
    let s = |k: &str| req[k].as_str().unwrap_or("");
    match cmd {
        "browse.saves" => Ok(list(node)),
        "browse.saves_set" => {
            let _one = WRITE.lock().unwrap();
            let mut ix = index(node);
            ix["on"] = json!(req["on"] == json!(true));
            node.app.store.write(|w| w.put(arcade_app::META, INDEX.as_bytes(), ix.to_string().as_bytes())).map_err(|e| e.to_string())?;
            Ok(json!({"on": ix["on"]}))
        }
        "browse.saves_pass" => {
            let site = site_ok(s("site")).ok_or("site is <chain>/<name> or insc/<inscription id>")?;
            let on = on(node);
            Ok(json!({"on": on, "pass": on.then(|| pass(node, &site))}))
        }
        "browse.saves_put" => put(node, s("pass"), &req["saved"], s("title")),
        "browse.saves_delete" => delete(node, &site_ok(s("site")).ok_or("site required")?, req["key"].as_str()),
        _ => Err("unknown command".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page's encoding, said in its bytes, goes with the type (the script put first may push it past what a
    /// browser reads before it starts), and a UTF-16 page is served as it is.
    #[test]
    fn a_dressed_page_keeps_its_encoding() {
        let (_one, t) = crate::http::tests::node();
        command(&t.node, "browse.saves_set", &json!({"on": true})).unwrap();
        let p = command(&t.node, "browse.saves_pass", &json!({"site": "doge/pet.doge"})).unwrap()["pass"].as_str().unwrap().to_string();
        let q = format!("saves={p}");
        let ct = |html: &[u8], ctype: &str| dress(&t.node, &q, ctype, html).map(|(c, _)| c);
        assert_eq!(ct(b"<!doctype html><meta charset='Shift_JIS'><p>x", "text/html").as_deref(), Some("text/html; charset=shift_jis"));
        assert_eq!(ct(b"<meta http-equiv=content-type content=\"text/html; charset=UTF-8\">", "text/html").as_deref(), Some("text/html; charset=utf-8"));
        assert_eq!(ct(b"<meta charset=utf-16le>", "text/html").as_deref(), Some("text/html; charset=utf-8"));
        assert_eq!(ct(b"<p>x", "text/html").as_deref(), Some("text/html"));
        assert_eq!(ct(b"<meta charset=gbk>", "text/html; charset=windows-1252").as_deref(), Some("text/html; charset=windows-1252"));
        assert!(ct(b"\xFF\xFE<\0h\0", "text/html").is_none() && ct(b"<p>x", "text/plain").is_none());
    }
}
