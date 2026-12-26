//! Sites kept in a name's own dns records (https://github.com/jonheaven/dns, spec §7.1).
//!
//! A name is a p:dns inscription (names.rs). The same protocol has records for it, so its holder can say where its site
//! is without a second protocol:
//!
//!   {"p":"dns","op":"config","name":"frog.doge","map":{"/":"<id>","/about":"<id>"}}    this inscription is the site
//!   {"p":"dns","op":"config","name":"frog.doge","site":"<id>"}                          the site is that inscription: a
//!                                                                                       page, a map, or a deploy v2
//!   {"p":"dns","op":"config","name":"frog.doge","site":""}                              no site here
//!
//! A JSON claim ({"p":"dns","op":"reg",…}) may carry the same records; they count when it is the name's winning claim.
//!
//! **Who may write one** (spec §5.8): the key of the address that holds the name signed the reveal, and the inscription
//! went to that address (ordlaunch::wrote). Anybody can inscribe to the holder, so where it lands is not enough.
//!
//! One is a site like any other: of the records, deploys and dns records that count, the newest is the name's site
//! (sites::site). A dns record that clears `site` ends the older dns records and leaves the others as they are. Unlike
//! a deploy, a record counts only for the holding that wrote it (spec §5.3): once the name moves, the old ones never
//! count again, also when it comes back to the same holder.
//!
//! **Listed only when its holder made it** (sites::records_split): a dns record naming a site is listed for a name that
//! exists when that name's holder signed it, and the dns ones have a window of their own (sites::DNS_SCAN), so no
//! number of anybody's dns inscriptions can push a deploy, a deploy key or a record out of view.
//!
//! **One that can't be checked here never hides a site** (sites::site): it is passed over, and the answer says so
//! (`unchecked`, trust yellow); an older site that counts is still the site.
//!
//! Not read here: `url` and `cname` (spec §7.3), and any dns record of a .mesh name, whose site is MeshText only.

use crate::{ord, ordlaunch, sites};
use arcade_chain::params::ChainParams;
use arcade_chaindb::ChainDb;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const PROTO: &str = "dns";
/// Files one map may name.
pub const FILES_MAX: usize = 2_000;
/// The most bytes of an inscription a `site` names that are read as a map or a deploy (arcaded's DEPLOY_MOST).
const MAP_MOST: u64 = 1 << 20;
/// `site` and the names older tools gave it.
const SITE_KEYS: [&str; 4] = ["site", "relay", "insc", "html"];

/// What a dns body says about its name's site.
#[derive(Debug, Clone, PartialEq)]
pub enum Says {
    /// The body has a map of its own: the site is this inscription.
    Here,
    /// The site is this inscription.
    At(String),
    /// `"site":""`: the name has no dns site.
    Nothing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub name: String,
    /// A claim that carries records, not a config.
    pub claim: bool,
    pub says: Says,
}

/// A dns body's fields: its own, then those of its `config` object.
fn fields(v: &Value) -> Option<Map<String, Value>> {
    let top = v.as_object()?;
    let mut out = top.get("config").and_then(Value::as_object).cloned().unwrap_or_default();
    out.extend(top.iter().map(|(k, x)| (k.clone(), x.clone())));
    Some(out)
}

fn path_ok(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 256
        && !path.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '\\'))
        && !sites::has_dot_segment(path)
}

/// `map` when it is a site map: 1 to FILES_MAX paths, each with an inscription id. One bad entry voids it, so every
/// reader agrees on what is a site.
fn files(f: &Map<String, Value>) -> Option<Map<String, Value>> {
    let map = f.get("map")?.as_object()?;
    if map.is_empty() || map.len() > FILES_MAX {
        return None;
    }
    let mut out = Map::new();
    for (path, id) in map {
        let id = id.as_str()?.trim().to_ascii_lowercase();
        if !path_ok(path) || !sites::is_inscription_id(&id) {
            return None;
        }
        out.insert(path.clone(), json!(id));
    }
    Some(out)
}

/// What a dns inscription says about its name's site, or None when it says nothing about one.
pub fn parse(body: &[u8]) -> Option<Record> {
    if body.len() > sites::RECORD_MAX {
        return None;
    }
    let v: Value = serde_json::from_slice(body).ok()?;
    if v["p"] != PROTO {
        return None;
    }
    let claim = match v["op"].as_str().unwrap_or("").to_ascii_lowercase().as_str() {
        "reg" | "register" => true,
        "config" | "update" | "upd" | "" => false,
        _ => return None,
    };
    let name = sites::site_name(v["name"].as_str()?).filter(|n| !sites::is_mesh(n))?;
    let f = fields(&v)?;
    let said = SITE_KEYS.iter().find_map(|k| f.get(*k)?.as_str()).map(|s| s.trim().to_ascii_lowercase());
    let says = match said {
        Some(s) if s.is_empty() => Says::Nothing,
        Some(s) if sites::is_inscription_id(&s) => Says::At(s),
        _ if files(&f).is_some() => Says::Here,
        _ => return None,
    };
    Some(Record { name, claim, says })
}

/// The site map in a JSON body, whatever its "p": {p: "dns", entry, map}, for [`lookup`].
pub fn map_of(v: &Value) -> Option<Value> {
    let f = if v["p"] == PROTO { fields(v)? } else { v.as_object()?.clone() };
    let map = files(&f)?;
    Some(json!({"p": PROTO, "entry": f.get("entry").and_then(Value::as_str), "map": map}))
}

/// The file `path` means in a map from [`map_of`]: (the entry it was found under, its inscription).
pub fn lookup(d: &Value, path: &str) -> Option<(String, String)> {
    let map = d["map"].as_object()?;
    let bare = path.trim_end_matches('/');
    let tries = if bare.is_empty() {
        let entry = d["entry"].as_str().filter(|e| !e.is_empty()).map(|e| if e.starts_with('/') { e.to_string() } else { format!("/{e}") });
        [Some("/".to_string()), entry, Some("/index.html".to_string()), None]
    } else {
        [Some(path.to_string()), Some(bare.to_string()), Some(format!("{bare}.html")), Some(format!("{bare}/index.html"))]
    };
    tries.into_iter().flatten().find_map(|t| map.get(&t)?.as_str().map(|id| (t.clone(), id.to_string())))
}

// ---------------- reading the chain ----------------

/// A dns record of a name that counts.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    /// As sites::record gives a record: one page, the inscription `site` names.
    Page(Value),
    /// As sites::deploy gives a deploy, `id` being the map (or deploy v2) and `record` the dns inscription.
    Deploy(Value),
    Cleared,
}

/// Whether inscription `id` holds a map or a deploy v2. One not readable here is taken as a page.
fn is_map(db: &ChainDb, p: &ChainParams, id: &str) -> bool {
    let Some(meta) = ord::inscription(db, p, id) else { return false };
    let ct = meta["ct"].as_str().unwrap_or("").to_ascii_lowercase();
    if meta["size"].as_u64().is_none_or(|n| n > MAP_MOST) || !(ct.contains("json") || ct.starts_with("text/plain")) {
        return false;
    }
    let Ok((_, body)) = ord::content(db, p, id) else { return false };
    serde_json::from_slice::<Value>(&body).is_ok_and(|v| (v["p"] == sites::DEPLOY && v["v"] == 2) || map_of(&v).is_some())
}

/// Inscription `id` as a dns record of `name`, when it counts: `who` holds the name, `claim` is its winning claim, and
/// the record was inscribed at or after `since`, the block from which `who` has held the claim (sites::held_since).
/// Records belong to a holding, not to the name (dns spec §5.3): after a sale none of the old holding's count, also
/// when the name comes back. Err when its transactions aren't kept here, so it can't be told whether it counts.
pub fn read(db: &ChainDb, p: &ChainParams, id: &str, name: &str, who: &str, claim: &str, since: u32) -> Result<Option<Found>, String> {
    let Some(meta) = ord::inscription(db, p, id).filter(|m| m["proto"] == PROTO) else { return Ok(None) };
    if meta["h"].as_u64().is_none_or(|h| h < since as u64) {
        return Ok(None);
    }
    let Ok((_, body)) = ord::content(db, p, id) else { return Ok(None) };
    let Some(rec) = parse(&body).filter(|r| r.name == name && (!r.claim || id == claim)) else { return Ok(None) };
    if !ordlaunch::wrote(db, p, id, who).map_err(|e| format!("dns record {id} of {name}: {e}"))? {
        return Ok(None);
    }
    let site = match rec.says {
        Says::Nothing => return Ok(Some(Found::Cleared)),
        Says::Here => id.to_string(),
        Says::At(s) if is_map(db, p, &s) => s,
        Says::At(s) => {
            return Ok(Some(Found::Page(json!({"id": id, "number": meta["n"], "height": meta["h"], "name": name, "pages": {"/": {"id": s}},
                "chains": [], "collections": [], "launch": null, "size": body.len(), "sha256": hex::encode(Sha256::digest(&body))}))));
        }
    };
    Ok(Some(Found::Deploy(json!({"id": site, "kind": "deploy", "number": meta["n"], "height": meta["h"], "by": who, "record": id}))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(b: &str) -> String {
        format!("{}i0", b.repeat(32))
    }

    #[test]
    fn what_a_body_says() {
        let says = |body: &str| parse(body.as_bytes()).map(|r| r.says);
        let (a, b) = (id("aa"), id("bb"));
        assert_eq!(
            parse(format!(r#"{{"p":"dns","op":"config","name":"Frog.doge","map":{{"/":"{a}"}}}}"#).as_bytes()),
            Some(Record { name: "frog.doge".into(), claim: false, says: Says::Here })
        );
        // `site` and its old names; it wins over a map in the same body; "" clears; no op is a config.
        assert_eq!(says(&format!(r#"{{"p":"dns","op":"config","name":"frog.doge","site":"{b}","map":{{"/":"{a}"}}}}"#)), Some(Says::At(b.clone())));
        assert_eq!(says(&format!(r#"{{"p":"dns","op":"upd","name":"frog.doge","relay":" {} "}}"#, b.to_uppercase())), Some(Says::At(b.clone())));
        assert_eq!(says(&format!(r#"{{"p":"dns","name":"frog.doge","site":"{b}"}}"#)), Some(Says::At(b.clone())));
        assert_eq!(says(&format!(r#"{{"p":"dns","op":"config","name":"frog.doge","site":"","map":{{"/":"{a}"}}}}"#)), Some(Says::Nothing));
        // Fields in a `config` object count; one at the top wins.
        assert_eq!(says(&format!(r#"{{"p":"dns","op":"config","name":"frog.doge","config":{{"site":"{a}"}}}}"#)), Some(Says::At(a.clone())));
        assert_eq!(says(&format!(r#"{{"p":"dns","op":"config","name":"frog.doge","site":"{b}","config":{{"site":"{a}"}}}}"#)), Some(Says::At(b)));
        // A claim that carries a site is one too.
        assert!(parse(format!(r#"{{"p":"dns","op":"reg","name":"frog.doge","site":"{a}"}}"#).as_bytes()).is_some_and(|r| r.claim));
        // Nothing about a site: a claim, other records, another op, another protocol, a .mesh name, a bad id.
        for none in [
            r#"{"p":"dns","op":"reg","name":"frog.doge"}"#.to_string(),
            r#"{"p":"dns","op":"config","name":"frog.doge","content":"hi"}"#.to_string(),
            format!(r#"{{"p":"dns","op":"primary","name":"frog.doge","site":"{a}"}}"#),
            format!(r#"{{"p":"deploy","v":2,"name":"frog.doge","map":{{"/":"{a}"}}}}"#),
            format!(r#"{{"p":"dns","op":"config","name":"frog.mesh","site":"{a}"}}"#),
            r#"{"p":"dns","op":"config","name":"frog.doge","site":"frog"}"#.to_string(),
            "frog.doge".to_string(),
        ] {
            assert_eq!(says(&none), None, "{none}");
        }
    }

    /// One bad entry voids a map.
    #[test]
    fn a_map_is_whole_or_nothing() {
        let a = id("aa");
        assert!(map_of(&json!({"p": "x", "map": {"/": a, "/a-b.css": a}})).is_some(), "any p");
        for bad in [json!({}), json!({"/": "nope"}), json!({"/": a, "about": a}), json!({"/": a, "/a/../b": a}), json!({"/": a, "/a?b": a}), json!({"/": a, "/a b": a}), json!({"/": 1})] {
            assert!(map_of(&json!({"p": "dns", "map": bad})).is_none(), "{bad}");
        }
    }

    /// The spec's own lookups (vectors/conformance.json, site_lookups).
    #[test]
    fn paths_in_a_map() {
        let (a, b) = (id("aa"), id("bb"));
        let site = |entry: Value, map: Value| map_of(&json!({"p": "dns", "entry": entry, "map": map})).unwrap();
        let get = |d: &Value, path: &str| lookup(d, path).map(|(_, id)| id);
        let root = site(Value::Null, json!({"/": a, "/index.html": b}));
        assert_eq!(get(&root, "/"), Some(a.clone()));
        assert_eq!(get(&root, "/index.html"), Some(b.clone()));
        let blog = json!({"/index.html": a, "/about.html": b, "/blog/index.html": a, "/art": b});
        let d = site(Value::Null, blog.clone());
        for (path, want) in [("/", &a), ("/about", &b), ("/about/", &b), ("/about.html", &b), ("/blog", &a), ("/blog/", &a), ("/art", &b)] {
            assert_eq!(get(&d, path).as_ref(), Some(want), "{path}");
        }
        assert_eq!(get(&d, "/nope"), None);
        assert_eq!(lookup(&d, "/about"), Some(("/about.html".into(), b.clone())));
        assert_eq!(get(&site(json!("about.html"), blog), "/"), Some(b));
    }
}
