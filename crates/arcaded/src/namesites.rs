//! Sites on names for app pages (docs/APPCOMPAT.md gap 8): the existing arcades' page routes
//!   GET /r/mesh                      the .mesh names with a site
//!   GET /r/mesh/<address>            a .mesh page ("yours.mesh/about")
//!   GET /r/sites?page=&per=          every name with a site, every chain, newest first
//!   GET /r/site/<address>?chain=     any name's page
//!   GET /site/<chain>/<address>      that page on its own (HTML sandboxed, MeshText drawn)
//! and /content/<inscription id> for the pictures and inscription pages those name.
//!
//! The rules are arcade_ledger::sites. A chain's answer comes from this arcade when it keeps
//! the chain's names index, else from a V1.0 arcade on the mesh that does (the Explorer's
//! questions "explorer.site" and "explorer.sites"; that arcade's word, not checked here).
//!
//! Nothing new is indexed. The site records of a chain (inscriptions whose JSON "p" is "mesh")
//! are found by reading the ord rows once, in the background, newest first; the list is kept in
//! HOME/cache/sites-<chain>.json. The newest TAIL inscriptions are always read live, so a reorg
//! that renumbers them never leaves a stale entry.

use crate::node::Node;
use arcade_chain::params::{by_net, ChainParams, ALL_CHAINS};
use arcade_ledger::{ord, sites};
use base64::Engine as _;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The newest inscriptions, read live on every ask.
const TAIL: u64 = 4096;
/// Inscriptions read per background step.
const STEP: u64 = 16_384;
/// Not listed yet and above the list: read live up to this many on an ask.
const LIVE_MAX: u64 = 4 * STEP;
/// Seconds a directory is kept before it is made again.
const KEEP: u64 = 60;
/// The chain .mesh names are read on (its mesh name, as the existing arcades say it).
const MESH_NET: &str = "main";
/// Inscription bodies kept for /content (they never change).
const CONTENT_KEEP: usize = 32 << 20;

// ---------------- the record list of a chain ----------------

/// Records among the inscriptions numbered lo..hi, oldest first: the records, deploys and deploy keys in `recs`, the dns
/// records that may be a site in `dns` (sites::records_split), so each has its own window.
#[derive(Default, Clone)]
struct Scan {
    lo: u64,
    hi: u64,
    recs: Vec<(u64, String)>,
    dns: Vec<(u64, String)>,
}

static SCANS: Mutex<Option<HashMap<u16, Scan>>> = Mutex::new(None);
static RUNNING: Mutex<Option<HashSet<u16>>> = Mutex::new(None);
static NODE: std::sync::OnceLock<std::sync::Weak<Node>> = std::sync::OnceLock::new();

pub fn init(node: &std::sync::Arc<Node>) {
    let _ = NODE.set(std::sync::Arc::downgrade(node));
}

fn file(node: &Node, p: &ChainParams) -> std::path::PathBuf {
    // "sites4": records, deploys and deploy keys, and apart from them the dns records that may be a site; an older list
    // lacks the last and is listed again ("sites2" held the first three, "sites3" had dns records among them).
    node.home.join("cache").join(format!("sites4-{}.json", p.key))
}

fn load(node: &Node, p: &ChainParams, settled: u64) -> Scan {
    let v: Value = std::fs::read(file(node, p)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    let rows = |a: &Vec<Value>| a.iter().filter_map(|r| Some((r[0].as_u64()?, r[1].as_str()?.to_string()))).collect();
    match (v["lo"].as_u64(), v["hi"].as_u64(), v["recs"].as_array(), v["dns"].as_array()) {
        (Some(lo), Some(hi), Some(recs), Some(dns)) if lo <= hi => Scan { lo, hi, recs: rows(recs), dns: rows(dns) },
        // Nothing listed yet: start at the newest settled inscription and work down.
        _ => Scan { lo: settled, hi: settled, recs: Vec::new(), dns: Vec::new() },
    }
}

fn save(node: &Node, p: &ChainParams, s: &Scan) {
    let f = file(node, p);
    let _ = std::fs::create_dir_all(f.parent().unwrap());
    let tmp = f.with_extension("tmp");
    if std::fs::write(&tmp, json!({"lo": s.lo, "hi": s.hi, "recs": s.recs, "dns": s.dns}).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &f);
    }
}

fn with_scan<T>(node: &Node, p: &ChainParams, settled: u64, f: impl FnOnce(&mut Scan) -> T) -> T {
    let mut g = SCANS.lock().unwrap();
    let s = g.get_or_insert_with(HashMap::new).entry(p.chain_no).or_insert_with(|| load(node, p, settled));
    if s.hi > settled {
        // The chain shrank (reorg): what was above is read live again.
        s.recs.retain(|r| r.0 < settled);
        s.dns.retain(|r| r.0 < settled);
        s.hi = settled;
        s.lo = s.lo.min(settled);
    }
    f(s)
}

/// List what is not listed yet, in the background (one thread per chain at a time): first up
/// to the newest settled inscription, then down to the first.
pub fn ensure(node: &Node, p: &'static ChainParams) {
    let settled = ord::count(&node.chain, p.chain_no).saturating_sub(TAIL);
    if with_scan(node, p, settled, |s| s.lo == 0 && s.hi >= settled) {
        return;
    }
    {
        let mut r = RUNNING.lock().unwrap();
        if !r.get_or_insert_with(HashSet::new).insert(p.chain_no) {
            return;
        }
    }
    let Some(arc) = NODE.get().and_then(|w| w.upgrade()) else {
        RUNNING.lock().unwrap().as_mut().map(|r| r.remove(&p.chain_no));
        return;
    };
    std::thread::spawn(move || {
        let node: &Node = &arc;
        let mut steps = 0;
        loop {
            let settled = ord::count(&node.chain, p.chain_no).saturating_sub(TAIL);
            let (lo, hi) = with_scan(node, p, settled, |s| (s.lo, s.hi));
            let (from, to, up) = if hi < settled {
                (hi, (hi + STEP).min(settled), true)
            } else if lo > 0 {
                (lo.saturating_sub(STEP), lo, false)
            } else {
                break;
            };
            let (found, dns) = sites::records_split(&node.chain, p, from, to);
            with_scan(node, p, settled, |s| {
                // Unless the list moved meanwhile (a reorg cut it back).
                if up && s.hi == from && to <= settled {
                    s.recs.extend(found);
                    s.dns.extend(dns);
                    s.hi = to;
                } else if !up && s.lo == to {
                    s.recs.splice(0..0, found);
                    s.dns.splice(0..0, dns);
                    s.lo = from;
                }
            });
            steps += 1;
            if steps % 64 == 0 {
                with_scan(node, p, settled, |s| save(node, p, s));
            }
        }
        let settled = ord::count(&node.chain, p.chain_no).saturating_sub(TAIL);
        with_scan(node, p, settled, |s| save(node, p, s));
        RUNNING.lock().unwrap().as_mut().map(|r| r.remove(&p.chain_no));
    });
}

/// The chain's newest records, newest first: at most sites::SCAN records, deploys and deploy keys and, in a window of
/// their own, at most sites::DNS_SCAN dns records, so no number of dns records pushes the others out. And whether older
/// ones are still being listed.
fn newest(node: &Node, p: &'static ChainParams) -> (Vec<(u64, String)>, bool) {
    ensure(node, p);
    let total = ord::count(&node.chain, p.chain_no);
    let settled = total.saturating_sub(TAIL);
    let (lo, hi, mut recs, mut dns) = with_scan(node, p, settled, |s| {
        let from = s.recs.len().saturating_sub(sites::SCAN);
        let dns_from = s.dns.len().saturating_sub(sites::DNS_SCAN);
        (s.lo, s.hi, s.recs[from..].to_vec(), s.dns[dns_from..].to_vec())
    });
    let live_from = hi.max(total.saturating_sub(TAIL + LIVE_MAX));
    let (live, live_dns) = sites::records_split(&node.chain, p, live_from, total);
    recs.extend(live);
    dns.extend(live_dns);
    recs.reverse();
    recs.truncate(sites::SCAN);
    dns.reverse();
    dns.truncate(sites::DNS_SCAN);
    recs.extend(dns);
    recs.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    (recs, lo > 0 || live_from > hi)
}

/// Shared storage keeping only part of the chain's inscriptions: a record may be in a part
/// this arcade doesn't hold, so it doesn't answer for sites.
fn whole(node: &Node, p: &ChainParams) -> Result<(), String> {
    match crate::shares::groups_of(&node.share_of(p.key)["ord"]) {
        Some(_) => Err(format!("this arcade keeps only a part of {}'s inscriptions; an arcade keeping all of them answers for sites", p.name)),
        None => Ok(()),
    }
}

type Kept = Mutex<HashMap<String, (Instant, Value)>>;
static DIRS: std::sync::OnceLock<Kept> = std::sync::OnceLock::new();

/// "explorer.site": {name, claim, holder, page, scanning} from this arcade's own index.
pub fn site_here(node: &Node, p: &'static ChainParams, name: &str) -> Result<Value, String> {
    whole(node, p)?;
    let (recs, scanning) = newest(node, p);
    let mut v = sites::site(&node.chain, p, name, &recs);
    v["scanning"] = json!(scanning);
    Ok(v)
}

/// "explorer.sites": {names: [{name, page, number, height, title}], scanning}, newest first;
/// `all`: every name, not only .mesh names.
pub fn directory_here(node: &Node, p: &'static ChainParams, all: bool) -> Result<Value, String> {
    whole(node, p)?;
    let key = format!("{}|{all}", p.key);
    let kept = DIRS.get_or_init(Default::default);
    if let Some((at, v)) = kept.lock().unwrap().get(&key) {
        if at.elapsed().as_secs() < KEEP {
            return Ok(v.clone());
        }
    }
    let (recs, scanning) = newest(node, p);
    let v = json!({"names": sites::directory(&node.chain, p, &recs, !all), "scanning": scanning});
    kept.lock().unwrap().insert(key, (Instant::now(), v.clone()));
    Ok(v)
}

// ---------------- asking: here, else the mesh ----------------

fn keeps(node: &Node, ix: &str) -> Vec<&'static ChainParams> {
    let mut out = Vec::new();
    if crate::chains::home_indexes(node).iter().any(|i| i == ix) {
        out.push(node.params);
    }
    for r in node.extra.lock().unwrap().values() {
        if r.indexes.iter().any(|i| i == ix) {
            out.push(r.params);
        }
    }
    out
}

/// Chains whose names can be read: kept here, or by a V1.0 arcade on the mesh. The .mesh
/// chain first.
fn chains(node: &Node) -> Vec<&'static ChainParams> {
    let here = keeps(node, "names");
    let mut out: Vec<&'static ChainParams> = ALL_CHAINS
        .iter()
        .copied()
        .filter(|p| here.iter().any(|h| h.chain_no == p.chain_no) || !crate::shares::index_holders(node, p.net, "names").is_empty())
        .collect();
    // .arcade names (ARCADE testnet): over Arcade inscriptions (arcade_ledger::inscnames), or the retired items.
    out.extend(arc_names_chain().or_else(insc_names_chain));
    out.sort_by_key(|p| p.net != MESH_NET);
    out
}

/// The ARCADE chain when this arcade runs its own copy, and so indexes its .arcade names (ARCADE testnet only). Read
/// from that index even while a borrowed copy answers for the chain (a restart, a short catch-up).
pub fn arc_names_chain() -> Option<&'static ChainParams> {
    crate::arcsvc::defined().filter(|p| arcade_ledger::arcnames::runs_on(p) && arcade_ledger::arcnames::shown(p) && crate::arcsvc::runs(p))
}

/// The ARCADE chain when this arcade runs its own copy and reads .arcade names over Arcade inscriptions
/// (arcade_ledger::inscnames): Browse lists it and asks it for .arcade names.
pub fn insc_names_chain() -> Option<&'static ChainParams> {
    crate::arcsvc::defined().filter(|p| arcade_ledger::inscnames::runs_on(p) && crate::arcsvc::runs(p))
}

/// A .arcade index item's (content type, bytes): an inline item's body, or a blob item's bytes (fetched from linked
/// arcades when not here, as /content/<blob id> is; a gzipped blob undone).
fn arcade_item(node: &Node, id: &str) -> Option<(String, Vec<u8>)> {
    let p = arc_names_chain()?;
    let v = arcade_ledger::arcnames::item(&node.chain, p.chain_no, id)?;
    let ct = v["ct"].as_str()?.to_string();
    if v["k"] == "in" {
        return Some((ct, hex::decode(v["b"].as_str()?).ok()?));
    }
    let rec = arcade_arc::blob::Record::parse(&hex::decode(v["s"].as_str()?).ok()?)?;
    let bid = rec.id(&crate::arcsvc::svc_net()?);
    let bytes = crate::arcblob::view(&bid)?;
    if !crate::arcblob::gzipped(&bid) {
        return Some((ct, bytes));
    }
    Some((ct, gunzip_capped(&bytes, GUNZIP_MOST).or_else(|| {
        eprintln!("content {id}: its gzipped blob is damaged or undoes to more than {GUNZIP_MOST} bytes: not served");
        None
    })?))
}

// ---------------- deploys (v2): blocks served in place ----------------
//
// A name's site is its newest deploy that counts (arcade_ledger::inscnames). /site/<chain>/<name>/<path> looks <path>
// up in the deploy's map (an exact path; a path ending "/" or empty takes index.html under it, "/" the entry), then in
// its mounts (a prefix → another deploy, pinned by id; a prefix holds a path only at a "/" boundary: /a holds /a and
// /a/x, never /abc), and answers the block's bytes with its content type, at that path: a page's relative links stay
// inside the site. One request reads at most MOUNT_MOST deploys in all, the name's own included, and none twice (so no
// loops): a bound on the whole walk, not on how deep it goes, so a deploy with many nested mounts can't make one ask
// read deploys without end. The /site/ answer keeps CONTENT_CSP (sandboxed scripts, 'self' only, no connections).

const MOUNT_MOST: usize = 4;

/// The most bytes of a deploy that are parsed (review of PRs 108-116, 2026-12-07: a deploy is parsed on every request
/// for its site). A map of ten thousand files is well under it.
const DEPLOY_MOST: usize = 1 << 20;

/// A deploy's JSON (an Arcade inscription, by id).
fn deploy_json(node: &Node, p: &ChainParams, id: &str) -> Option<Value> {
    deploy_json_at(node, p, id, false)
}

/// [`deploy_json`]; `mesh`: its chain isn't kept here, and the deploy is read as /content reads an inscription.
fn deploy_json_at(node: &Node, p: &ChainParams, id: &str, mesh: bool) -> Option<Value> {
    let (_, bytes) = block_at(node, p, id, mesh)?;
    if bytes.len() > DEPLOY_MOST {
        eprintln!("deploy {id}: {} bytes, more than the {DEPLOY_MOST} a deploy may be: not served", bytes.len());
        return None;
    }
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    (v["p"] == "deploy" && v["v"] == 2).then_some(v)
}

/// A name's site by its id: a deploy v2, else a dns site map (dnssites::map_of).
fn site_json_at(node: &Node, p: &ChainParams, id: &str, mesh: bool) -> Option<Value> {
    let (_, bytes) = block_at(node, p, id, mesh)?;
    if bytes.len() > DEPLOY_MOST {
        eprintln!("site {id}: {} bytes, more than the {DEPLOY_MOST} a deploy may be: not served", bytes.len());
        return None;
    }
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    if v["p"] == "deploy" && v["v"] == 2 {
        return Some(v);
    }
    arcade_ledger::dnssites::map_of(&v)
}

/// An ord id as the ord index takes it ("<txid>i0").
fn ord_id(id: &str) -> String {
    let id = id.trim().to_ascii_lowercase();
    if id.len() == 64 { format!("{id}i0") } else { id }
}

/// A block of a deploy: (content type, bytes). On ARCADE an Arcade inscription (by txid); on a coin chain an ord
/// inscription of that chain (blocks and mounted deploys are read by id, whoever holds them).
fn block_of(node: &Node, p: &ChainParams, id: &str) -> Option<(String, Vec<u8>)> {
    if arcade_ledger::inscnames::runs_on(p) {
        let c = arcade_ledger::content::content(&node.chain, p, &arcade_ledger::inscnames::norm(id)).ok()?;
        return Some((c.content_type, c.bytes));
    }
    arcade_ledger::ord::content(&node.chain, p, &ord_id(id)).ok()
}

/// A block of a deploy, read here, else (`mesh`: a coin chain not kept here) as /content reads an inscription: from an
/// arcade keeping the chain, rebuilt from its transactions (only then: never another arcade's preview alone).
fn block_at(node: &Node, p: &ChainParams, id: &str, mesh: bool) -> Option<(String, Vec<u8>)> {
    block_of(node, p, id).or_else(|| {
        if !mesh || arcade_ledger::inscnames::runs_on(p) {
            return None;
        }
        // Only as read from its own transactions (Vouched::Chain): what one arcade's preview says isn't a site's file (a
        // deploy needn't give a file's sha256, and nothing checks the deploy's own bytes).
        content(node, &ord_id(id), true).filter(|(_, _, v)| matches!(v, Vouched::Chain)).map(|(ct, b, _)| (ct, b))
    })
}

/// The chain a /site/ address names, the id of its name's deploy when its site is a deploy (ARCADE: inscnames; a coin
/// chain: its sites, read here), and whether it is read over the mesh: a coin chain whose names or inscriptions aren't
/// kept here has its site asked of arcades keeping them, and the deploy's blocks then too (before, such an arcade
/// answered a deploy with an empty page).
fn deploy_site(node: &Node, chain: &str, name: &str) -> Option<(&'static ChainParams, String, bool)> {
    if let Some(p) = crate::arcsvc::defined().filter(|p| arcade_ledger::inscnames::runs_on(p) && crate::arcsvc::runs(p) && (chain == p.key || chain == p.net)) {
        let site = arcade_ledger::inscnames::site(&node.chain, p.chain_no, name)?;
        return (site["kind"] == "deploy").then(|| Some((p, site["id"].as_str()?.to_string(), false))).flatten();
    }
    let p = crate::chains::find_net(chain).or_else(|| crate::chains::find(chain))?;
    let here = keeps(node, "names").iter().any(|k| k.chain_no == p.chain_no) && keeps(node, "ord").iter().any(|k| k.chain_no == p.chain_no);
    // Kept as explorer.site's answers are (KEEP seconds, per chain and name), so the any_site that follows when the
    // name's site isn't a deploy, and every file of a page, don't read the name's site again (review of PR 120, M4).
    let found = if here { ask_sites_with(&[p], name, |p| site_here(node, p, name)) } else { ask_sites(node, &[p], name) };
    let (_, v) = found.into_iter().next()?;
    let v = v.ok()?;
    (v["site"]["kind"] == "deploy").then(|| Some((p, v["site"]["id"].as_str()?.to_string(), !here))).flatten()
}

/// What a path means in a deploy: the block to serve, the map entry it was found under (in the deploy that holds it:
/// "/index.html" for "/", the path inside a mounted deploy for a mounted one), and the hash that deploy gives for it.
#[derive(Debug, PartialEq)]
struct Found {
    id: String,
    entry: String,
    sha256: Option<String>,
}

/// The rest of `want` under mount `prefix`, or None when the prefix doesn't hold it. Only at a "/" boundary: "/a" holds
/// "/a" and "/a/x", not "/abc" (which was served from /a's deploy as "/bc" before 2026-12-07).
fn under_mount<'a>(want: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = want.strip_prefix(prefix.trim_end_matches('/'))?;
    (rest.is_empty() || rest.starts_with('/')).then_some(rest)
}

/// The block `path` means in deploy `d` (and its mounts; `fetch`: a mounted deploy by its id). `seen`: every deploy
/// read for this request so far (see MOUNT_MOST).
fn deploy_lookup(fetch: &dyn Fn(&str) -> Option<Value>, d: &Value, path: &str, seen: &mut Vec<String>) -> Option<Found> {
    // A dns site map has its own order for "/" and no mounts.
    if d["p"] == arcade_ledger::dnssites::PROTO {
        return arcade_ledger::dnssites::lookup(d, path).map(|(entry, id)| Found { id, entry, sha256: None });
    }
    let map = d["map"].as_object();
    let want = if path.is_empty() || path == "/" { d["entry"].as_str().unwrap_or("/index.html").to_string() } else { path.to_string() };
    let tries = if want.ends_with('/') { vec![format!("{want}index.html")] } else { vec![want.clone(), format!("{want}.html"), format!("{want}/index.html")] };
    for t in &tries {
        if let Some(id) = map.and_then(|m| m.get(t.as_str())).and_then(|v| v.as_str()) {
            // The hash is looked up under the entry found, not the path asked for: "/" and "/about" and a mounted
            // path are checked as "/index.html" and "/about.html" are (they were skipped before 2026-12-07).
            return Some(Found { id: id.to_string(), entry: t.clone(), sha256: d["sha256"].get(t.as_str()).and_then(|v| v.as_str()).map(String::from) });
        }
    }
    // The longest mount prefix that holds the path.
    let mut mounts: Vec<(&String, &Value)> = d["mount"].as_object().map(|m| m.iter().collect()).unwrap_or_default();
    mounts.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
    for (prefix, did) in mounts {
        let (Some(rest), Some(did)) = (under_mount(&want, prefix), did.as_str()) else { continue };
        let did = arcade_ledger::inscnames::norm(did);
        if seen.contains(&did) {
            continue;
        }
        if seen.len() >= MOUNT_MOST {
            return None;
        }
        let Some(sub) = fetch(&did) else { continue };
        seen.push(did);
        let sub_path = if rest.starts_with('/') { rest.to_string() } else { format!("/{rest}") };
        if let Some(found) = deploy_lookup(fetch, &sub, &sub_path, seen) {
            return Some(found);
        }
    }
    None
}

/// Whether `bytes` have the sha256 `want` (hex, any case).
fn hash_matches(want: &str, bytes: &[u8]) -> bool {
    hex::encode(<sha2::Sha256 as sha2::Digest>::digest(bytes)).eq_ignore_ascii_case(want.trim())
}

/// A content type the HTTP answer can carry (a fixed string), from what the block says or its path.
fn served_type(ct: &str, path: &str) -> &'static str {
    let base = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let by_path = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match (base.as_str(), by_path.as_str()) {
        ("text/html", _) | ("", "html") | ("", "htm") => "text/html; charset=utf-8",
        ("text/css", _) | ("", "css") => "text/css; charset=utf-8",
        ("text/javascript" | "application/javascript", _) | ("", "js" | "mjs") => "text/javascript; charset=utf-8",
        ("application/json", _) | ("", "json") => "application/json",
        ("image/svg+xml", _) | ("", "svg") => "image/svg+xml",
        ("image/png", _) | ("", "png") => "image/png",
        ("image/jpeg", _) | ("", "jpg" | "jpeg") => "image/jpeg",
        ("image/webp", _) | ("", "webp") => "image/webp",
        ("image/gif", _) | ("", "gif") => "image/gif",
        ("font/woff2", _) | ("", "woff2") => "font/woff2",
        ("text/plain", _) | ("", "txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// /site/<chain>/<name>/<path> when the name's site is a deploy. None to fall back to the other sites (v1 records,
/// coin chains' names).
fn deploy_reply(node: &Node, chain: &str, address: &str) -> Option<Reply> {
    let (name, path) = match address.split_once('/') {
        Some((n, rest)) => (n.to_ascii_lowercase(), format!("/{rest}")),
        None => (address.to_ascii_lowercase(), "/".to_string()),
    };
    let (p, site_id, mesh) = deploy_site(node, chain, &name)?;
    serve_deploy(node, p, &site_id, &name, &path, mesh)
}

/// The most JSON Arcade inscriptions, newest first, whose bodies the ARCADE shelf reads.
const LIB_SCAN: usize = 2_000;
type Shelves = Mutex<HashMap<u16, (Instant, u64, Value)>>;
static SHELVES: std::sync::OnceLock<Shelves> = std::sync::OnceLock::new();
static SHELF_ONE: Mutex<()> = Mutex::new(());

/// What a chain's shelf was read at: the ARCADE chain's tip, a coin chain's inscription count.
fn shelf_mark(node: &Node, p: &ChainParams) -> u64 {
    if arcade_ledger::inscnames::runs_on(p) {
        node.chain.tip(p.chain_no).ok().flatten().map_or(0, |t| t.height as u64)
    } else {
        ord::count(&node.chain, p.chain_no)
    }
}

/// The library shelf of a chain (`explorer.libraries`): deploys that call themselves a library (`"lib": {title,
/// version, license}`), most mounted first, each with how many deploys that count mount it, and where every arcade
/// serves it (/lib/<chain>/~<id>/, and /lib/<chain>/<name>/ when it is its name's site). On a coin chain from the newest
/// records and deploys (sites::SCAN); on ARCADE from its newest LIB_SCAN JSON Arcade inscriptions. Read once per chain
/// until its tip or index moves (at most KEEP seconds), one read at a time (review of PR 120, M4: it is public and
/// forwardable, and every call read every body).
pub fn libraries(node: &Node, p: &'static ChainParams) -> Result<Value, String> {
    if !arcade_ledger::inscnames::runs_on(p) {
        whole(node, p)?;
    }
    let kept = SHELVES.get_or_init(Default::default);
    let fresh = |mark: u64| kept.lock().unwrap().get(&p.chain_no).filter(|(at, m, _)| *m == mark && at.elapsed().as_secs() < KEEP).map(|x| x.2.clone());
    if let Some(v) = fresh(shelf_mark(node, p)) {
        return Ok(v);
    }
    let _one = SHELF_ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mark = shelf_mark(node, p);
    if let Some(v) = fresh(mark) {
        return Ok(v);
    }
    let v = read_shelf(node, p)?;
    kept.lock().unwrap().insert(p.chain_no, (Instant::now(), mark, v.clone()));
    Ok(v)
}

fn read_shelf(node: &Node, p: &'static ChainParams) -> Result<Value, String> {
    let norm = arcade_ledger::inscnames::norm;
    let mut deploys: Vec<(u64, String, Value)> = Vec::new();
    let scanning;
    if arcade_ledger::inscnames::runs_on(p) {
        let c = p.chain_no;
        let pre = arcade_store::KeyBuf::new().u16(c).done();
        let rows = node.chain.store(c).read(|r| r.scan_prefix(arcade_ledger::engine::INSCRIPTION, &pre)).map_err(|e| e.to_string())?;
        let mut json_rows: Vec<(u64, String)> = rows.into_iter().filter_map(|(_, v)| {
            let m = serde_json::from_slice::<Value>(&v).ok()?;
            if !m["content_type"].as_str().unwrap_or("").starts_with("application/json") {
                return None;
            }
            Some((m["number"].as_u64().unwrap_or(0), m["txid"].as_str()?.to_string()))
        }).collect();
        json_rows.sort_by_key(|d| std::cmp::Reverse(d.0));
        scanning = json_rows.len() > LIB_SCAN;
        for (n, txid) in json_rows.into_iter().take(LIB_SCAN) {
            if let Some(d) = deploy_json(node, p, &txid) {
                deploys.push((n, txid, d));
            }
        }
    } else {
        let (recs, more) = newest(node, p);
        scanning = more;
        for (n, id) in recs {
            if let Some(d) = deploy_json(node, p, &id) {
                deploys.push((n, id, d));
            }
        }
    }
    // Each name's site, resolved once for the whole shelf.
    let net = p.net;
    let mut site_of: HashMap<String, Option<String>> = HashMap::new();
    let mut counts = |name: Option<&str>, id: &str| -> bool {
        let Some(nm) = name else { return false };
        site_of.entry(nm.to_string()).or_insert_with(|| deploy_site(node, net, nm).map(|(_, sid, _)| norm(&sid))).as_deref() == Some(norm(id).as_str())
    };
    let named: Vec<bool> = deploys.iter().map(|(_, id, d)| counts(d["name"].as_str().filter(|n| !n.is_empty()), id)).collect();
    // Mounts counted only from deploys that are some name's site: anybody can inscribe deploys that mount their own
    // library, and the shelf is sorted by this.
    let mut mounts: HashMap<String, u64> = HashMap::new();
    for ((_, _, d), _) in deploys.iter().zip(&named).filter(|(_, n)| **n) {
        for v in d["mount"].as_object().into_iter().flat_map(|m| m.values()) {
            if let Some(id) = v.as_str() {
                *mounts.entry(norm(id)).or_default() += 1;
            }
        }
    }
    let mut shelf: Vec<Value> = deploys.iter().zip(&named).filter(|((_, _, d), _)| d["lib"].is_object()).map(|((n, id, d), named)| {
        let name = d["name"].as_str().filter(|n| !n.is_empty());
        json!({"id": id, "number": n, "title": d["lib"]["title"], "version": d["lib"]["version"], "license": d["lib"]["license"],
               "about": d["lib"]["about"], "name": name, "named": named, "files": d["map"].as_object().map(|m| m.len()).unwrap_or(0),
               "paths": d["map"].as_object().map(|m| m.keys().take(40).cloned().collect::<Vec<_>>()).unwrap_or_default(),
               "mounted_by": mounts.get(&norm(id)).copied().unwrap_or(0),
               "url": format!("/lib/{}/~{}/", quote(net), norm(id)),
               "name_url": named.then(|| format!("/lib/{}/{}/", quote(net), quote(name.unwrap_or(""))))})
    }).collect();
    shelf.sort_by_key(|v| std::cmp::Reverse(v["mounted_by"].as_u64().unwrap_or(0)));
    Ok(json!({"chain": p.key, "libraries": shelf, "deploys": deploys.len(), "scanning": scanning}))
}

/// The chain a /lib/ or /site/ address names: ARCADE (running here) or a coin chain.
fn chain_named(chain: &str) -> Option<&'static ChainParams> {
    if let Some(p) = crate::arcsvc::defined().filter(|p| arcade_ledger::inscnames::runs_on(p) && crate::arcsvc::runs(p) && (chain == p.key || chain == p.net)) {
        return Some(p);
    }
    crate::chains::find_net(chain).or_else(|| crate::chains::find(chain))
}

/// /lib/<chain>/<name>/<path>: a library by its name (the name's deploy, as /site/ serves it); /lib/<chain>/~<deploy
/// id>/<path>: a block set by its deploy's id, pinned, owner or no owner (2026-12-07: inscribe once, use by id). Files
/// only, as in place; nothing of the name's other kinds of site.
fn lib_reply(node: &Node, chain: &str, address: &str) -> Reply {
    let (first, path) = match address.split_once('/') {
        Some((n, rest)) => (n.to_ascii_lowercase(), format!("/{rest}")),
        None => (address.to_ascii_lowercase(), "/".to_string()),
    };
    let missing = |what: &str| reply_html(404, format!("<!doctype html><meta charset=utf-8><p>{}</p>", esc(what)));
    if let Some(id) = first.strip_prefix('~') {
        let Some(p) = chain_named(chain) else { return missing(&format!("{chain} isn't a chain read here")) };
        if !arcade_ledger::sites::is_inscription_id(&ord_id(id)) && !(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())) {
            return missing("~ takes a deploy's inscription id");
        }
        // A coin chain whose inscriptions aren't kept here: the deploy and its blocks from the mesh.
        let mesh = !arcade_ledger::inscnames::runs_on(p) && !keeps(node, "ord").iter().any(|k| k.chain_no == p.chain_no);
        return serve_deploy(node, p, id, &format!("deploy {}", &id[..id.len().min(12)]), &path, mesh).unwrap_or_else(|| missing("no such deploy here"));
    }
    deploy_reply(node, chain, address).unwrap_or_else(|| missing(&format!("{first} has no deploy on {chain} that counts")))
}

/// Serve `path` from deploy `site_id` on `p` (its map, then its mounts). `label`: what the messages call it.
fn serve_deploy(node: &Node, p: &'static ChainParams, site_id: &str, label: &str, path: &str, mesh: bool) -> Option<Reply> {
    let name = label.to_string();
    let path = path.to_string();
    let Some(d) = site_json_at(node, p, site_id, mesh) else {
        return Some(reply_html(503, format!("<!doctype html><meta charset=utf-8><p>{}'s deploy can't be read here yet.</p>", esc(&name))));
    };
    let mut seen = vec![arcade_ledger::inscnames::norm(site_id)];
    let Some(Found { id, entry, sha256 }) = deploy_lookup(&|did| deploy_json_at(node, p, did, mesh), &d, &path, &mut seen) else {
        return Some(reply_html(404, format!("<!doctype html><meta charset=utf-8><p>{} has no {} in its deploy.</p>", esc(&name), esc(&path))));
    };
    // The block: an inscription of this chain (by id), else on ARCADE a blob (by its id).
    let (ct, bytes) = match block_at(node, p, &id, mesh) {
        Some(c) => c,
        None if !arcade_ledger::inscnames::runs_on(p) => return Some(reply_html(502, format!("<!doctype html><meta charset=utf-8><p>{} ({}) isn't readable here yet.</p>", esc(&path), esc(&id)))),
        None => {
            let bid: Option<[u8; 32]> = hex::decode(id.trim()).ok().and_then(|b| b.try_into().ok());
            match bid.and_then(|bid| crate::arcblob::view(&bid).map(|b| (bid, b))) {
                Some((bid, b)) if crate::arcblob::gzipped(&bid) => (String::new(), gunzip_capped(&b, GUNZIP_MOST)?),
                Some((_, b)) => (String::new(), b),
                None => return Some(reply_html(502, format!("<!doctype html><meta charset=utf-8><p>{} ({}) isn't readable here yet.</p>", esc(&path), esc(&id)))),
            }
        }
    };
    // A checked hash, when a deploy gives one: the deploy that holds the file, for the entry it was found under, and
    // the name's own deploy for the path as it was asked (it may pin a mounted file too). Each one given must match.
    let asked = d["sha256"].get(path.as_str()).and_then(|v| v.as_str());
    if sha256.as_deref().into_iter().chain(asked).any(|want| !hash_matches(want, &bytes)) {
        return Some(reply_html(502, format!("<!doctype html><meta charset=utf-8><p>{} doesn't match the hash its deploy gives.</p>", esc(&path))));
    }
    // The type by the entry found ("/" is served as its index.html is).
    Some(Reply { code: 200, ctype: served_type(&ct, &entry), location: None, body: bytes, live: false })
}

/// The most a gzipped blob item may undo to (review of PR 98, 2026-12-06: a few kB of zeros gzipped undo to
/// gigabytes, all of them read into memory for one /content ask).
const GUNZIP_MOST: usize = 64 << 20;

/// `gz` undone, or None when it isn't gzip or undoes to more than `most` bytes.
pub(crate) fn gunzip_capped(gz: &[u8], most: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(flate2::read::GzDecoder::new(gz), most as u64 + 1), &mut out).ok()?;
    (out.len() <= most).then_some(out)
}

/// "explorer.sites" for the .arcade names (arcade_ledger::arcnames): every name with a site, kept KEEP seconds as a
/// coin chain's directory is (review of PR 98: it was made again on every ask, and the question is public and passed
/// on over the mesh).
pub fn arcade_directory(node: &Node, p: &'static ChainParams) -> Value {
    let key = format!("{}|arcnames", p.key);
    let kept = DIRS.get_or_init(Default::default);
    if let Some((at, v)) = kept.lock().unwrap().get(&key) {
        if at.elapsed().as_secs() < KEEP {
            return v.clone();
        }
    }
    let v = json!({"names": arcade_ledger::arcnames::directory(&node.chain, p), "scanning": false});
    kept.lock().unwrap().insert(key, (Instant::now(), v.clone()));
    v
}

fn ask_site(node: &Node, p: &'static ChainParams, name: &str) -> Result<Value, String> {
    crate::explorer::handle(node, "explorer.site", &json!({"chain": p.key, "name": name}))
}

/// A name's answers kept a short while (review of PR 102, 2026-12-06: explorer.browse is public, and each call
/// started a thread and a mesh question per chain): per (chain, name), SITE_KEEP_MOST at most.
const SITE_KEEP_MOST: usize = 2_000;
/// A chain that couldn't be asked is tried again sooner than an answer is asked for again.
const SITE_ERR_KEEP: u64 = 10;
type SiteKept = HashMap<(u16, String), (Instant, Result<Value, String>)>;
static SITE_KEPT: Mutex<Option<SiteKept>> = Mutex::new(None);

fn site_fresh(at: &Instant, said: &Result<Value, String>) -> bool {
    at.elapsed().as_secs() < if said.is_ok() { KEEP } else { SITE_ERR_KEEP }
}

/// [`ask_site`] of each chain of `nets`, in their order: from the answers kept, the rest asked at the same time.
fn ask_sites(node: &Node, nets: &[&'static ChainParams], name: &str) -> Vec<(&'static ChainParams, Result<Value, String>)> {
    ask_sites_with(nets, name, |p| ask_site(node, p, name))
}

fn ask_sites_with(nets: &[&'static ChainParams], name: &str, ask: impl Fn(&'static ChainParams) -> Result<Value, String> + Sync) -> Vec<(&'static ChainParams, Result<Value, String>)> {
    let mut have: HashMap<u16, Result<Value, String>> = HashMap::new();
    if let Some(m) = SITE_KEPT.lock().unwrap().as_ref() {
        for p in nets {
            if let Some((at, said)) = m.get(&(p.chain_no, name.to_string())) {
                if site_fresh(at, said) {
                    have.insert(p.chain_no, said.clone());
                }
            }
        }
    }
    let missing: Vec<&'static ChainParams> = nets.iter().copied().filter(|p| !have.contains_key(&p.chain_no)).collect();
    if !missing.is_empty() {
        let asked = each(&missing, ask);
        let mut g = SITE_KEPT.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        if m.len() + asked.len() > SITE_KEEP_MOST {
            m.retain(|_, (at, said)| site_fresh(at, said));
            if m.len() + asked.len() > SITE_KEEP_MOST {
                m.clear();
            }
        }
        for (p, said) in asked {
            m.insert((p.chain_no, name.to_string()), (Instant::now(), said.clone()));
            have.insert(p.chain_no, said);
        }
    }
    nets.iter().filter_map(|p| have.remove(&p.chain_no).map(|said| (*p, said))).collect()
}

/// Who answered when it wasn't this arcade's own index: the "_mesh" {node, tag} an Explorer answer from another
/// arcade carries (crate::explorer::handle). Its word, not checked here: the Browser says so beside it.
fn looked_up_by(said: &Value) -> Value {
    if said["_mesh"].is_object() { said["_mesh"].clone() } else { Value::Null }
}

fn ask_directory(node: &Node, p: &'static ChainParams, all: bool) -> Result<Value, String> {
    crate::explorer::handle(node, "explorer.sites", &json!({"chain": p.key, "all": all}))
}

/// One question per chain, asked at the same time.
fn each<T: Send>(list: &[&'static ChainParams], f: impl Fn(&'static ChainParams) -> T + Sync) -> Vec<(&'static ChainParams, T)> {
    std::thread::scope(|s| {
        let f = &f;
        let hands: Vec<_> = list.iter().map(|p| (*p, s.spawn(move || f(p)))).collect();
        hands.into_iter().filter_map(|(p, h)| h.join().ok().map(|v| (p, v))).collect()
    })
}

fn mesh_chain() -> Result<&'static ChainParams, String> {
    by_net(MESH_NET).ok_or_else(|| "this arcade does not know the .mesh chain".to_string())
}

/// The .mesh directory.
fn mesh_names(node: &Node) -> Result<Vec<Value>, String> {
    Ok(ask_directory(node, mesh_chain()?, false)?["names"].as_array().cloned().unwrap_or_default())
}

/// Every name with a site on every chain that can be read, newest first, each with its
/// "chain". Kept KEEP seconds.
fn all_sites(node: &Node) -> Result<Vec<Value>, String> {
    static ALL: Mutex<Option<(Instant, Vec<Value>)>> = Mutex::new(None);
    if let Some((at, names)) = ALL.lock().unwrap().as_ref() {
        if at.elapsed().as_secs() < KEEP {
            return Ok(names.clone());
        }
    }
    let list = chains(node);
    let mut names = Vec::new();
    let (mut answered, mut why) = (false, format!("no arcade on the mesh offers the names index of {} right now", mesh_chain()?.name));
    for (p, said) in each(&list, |p| ask_directory(node, p, true)) {
        match said {
            Ok(v) => {
                answered = true;
                // A chain's directory another arcade made is that arcade's word: each of its names says so.
                let by = looked_up_by(&v);
                for n in v["names"].as_array().into_iter().flatten() {
                    let mut n = n.clone();
                    n["chain"] = json!(p.net);
                    if !by.is_null() {
                        n["looked_up_by"] = by.clone();
                    }
                    names.push(n);
                }
            }
            Err(e) if p.net == MESH_NET => why = e,
            Err(_) => {} // a chain not read just now: the others
        }
    }
    if !answered {
        return Err(why);
    }
    names.sort_by_key(|n| std::cmp::Reverse(n["height"].as_u64().unwrap_or(0)));
    *ALL.lock().unwrap() = Some((Instant::now(), names.clone()));
    Ok(names)
}

// ---------------- the pages ----------------

fn page_fields(out: &mut Value, page: &Value) -> Map<String, Value> {
    let pages = page["pages"].as_object().cloned().unwrap_or_default();
    let mut paths: Vec<&String> = pages.keys().collect();
    paths.sort();
    out["page"] = page["id"].clone();
    out["number"] = page["number"].clone();
    out["size"] = page["size"].clone();
    out["sha256"] = page["sha256"].clone();
    out["paths"] = json!(paths);
    out["title"] = json!(sites::title_of(pages.get("/").and_then(sites::Page::from_json).as_ref()));
    pages
}

/// Where each inscription a page names was seen (its chain), for /content.
static SEEN: Mutex<Option<HashMap<String, &'static ChainParams>>> = Mutex::new(None);

fn note_seen(ids: &[String], p: &'static ChainParams) {
    let mut g = SEEN.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > 20_000 {
        m.clear();
    }
    for id in ids {
        m.insert(id.clone(), p);
    }
}

fn directory_page(node: &Node) -> Result<Value, String> {
    let names = mesh_names(node)?;
    let mut lines = vec!["# The .mesh web".to_string(), "Every .mesh site, newest first.".to_string(), String::new()];
    for n in names.iter().take(60) {
        let name = n["name"].as_str().unwrap_or("");
        let title = n["title"].as_str().filter(|t| !t.is_empty()).map(|t| format!(" - {t}")).unwrap_or_default();
        lines.push(format!("=> {name} {name}{title}"));
    }
    if names.is_empty() {
        lines.push("Nobody has published a page yet. Claim a .mesh name and publish a page on it.".to_string());
    }
    let body = lines.join("\n");
    let digest = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(body.as_bytes()));
    Ok(json!({"name": "directory", "path": "/", "page": format!("directory-{}", &digest[..16]), "title": "The .mesh web", "body": body,
              "paths": ["/"], "size": body.len(), "number": null, "holder": null, "claim": null}))
}

/// /r/mesh/<address>: (status, answer).
fn mesh_page(node: &Node, address: &str) -> Result<(u16, Value), String> {
    let bare = address.trim_matches(|c| c == '/' || c == ' ').to_lowercase();
    if matches!(bare.as_str(), "" | "directory" | "mesh://directory") {
        return Ok((200, directory_page(node)?));
    }
    let (name, path) = sites::split_address(address, false);
    let Some(name) = name else { return Ok((400, json!({"detail": "not a .mesh name", "address": address}))) };
    let p = mesh_chain()?;
    let said = ask_site(node, p, &name)?;
    let mut out = json!({"name": name, "path": path, "holder": said["holder"], "claim": said["claim"]});
    if said["claim"].is_null() {
        out["detail"] = json!(format!("Nobody has claimed {name}."));
        return Ok((404, out));
    }
    if said["page"].is_null() {
        out["detail"] = json!(format!("{name} has no page yet."));
        return Ok((404, out));
    }
    let pages = page_fields(&mut out, &said["page"]);
    let Some(Value::String(body)) = pages.get(&path) else {
        out["detail"] = json!(format!("{name} has no page {path}."));
        return Ok((404, out));
    };
    let pictures = sites::pictures_of(body);
    note_seen(&pictures, p);
    out["body"] = json!(body);
    out["pictures"] = json!(pictures);
    Ok((200, out))
}

/// /r/site/<address>?chain=: (status, answer, the page itself when there is one).
fn any_site(node: &Node, address: &str, chain: &str) -> (u16, Value, Option<sites::Page>) {
    let (name, path) = sites::split_address(address, true);
    let Some(name) = name else {
        return (400, json!({"detail": "not a name: label.ending, like yours.mesh or yours.pepe", "address": address}), None);
    };
    // No "." or ".." in a page's path, written out or percent-encoded once more (a browser folds them away, and a
    // live mirror's server would too).
    if sites::has_dot_segment(&path) || sites::has_dot_segment(&crate::http::pct_decode(&path.replace('+', "%2B"))) {
        return (400, json!({"detail": "a page's path can't go through . or ..", "address": address}), None);
    }
    let nets: Vec<&'static ChainParams> = if !chain.is_empty() {
        crate::chains::find_net(chain).or_else(|| crate::chains::find(chain)).into_iter().collect()
    } else if sites::is_mesh(&name) {
        by_net(MESH_NET).into_iter().collect()
    } else {
        chains(node)
    };
    let found: Vec<(&'static ChainParams, Value)> = ask_sites(node, &nets, &name).into_iter().filter_map(|(p, r)| r.ok().filter(|s| !s["claim"].is_null()).map(|s| (p, s))).collect();
    let with_page: Vec<&(&'static ChainParams, Value)> = found.iter().filter(|(_, s)| !s["page"].is_null()).collect();
    let mut out = json!({"name": name, "path": path});
    if with_page.len() > 1 {
        out["detail"] = json!(format!("{name} has a site on more than one chain"));
        out["choices"] = with_page.iter().map(|(p, s)| json!({"chain": p.net, "page": s["page"]["id"], "holder": s["holder"], "looked_up_by": looked_up_by(s)})).collect();
        return (300, out, None);
    }
    if found.is_empty() {
        // A mistyped name is offered the sites it is closest to.
        let mut known: Vec<String> = all_sites(node).unwrap_or_default().iter().filter_map(|n| n["name"].as_str().map(String::from)).collect();
        known.sort();
        known.dedup();
        let close = close_matches(&name, &known, 3, 0.75);
        let on = if chain.is_empty() { String::new() } else { format!(" on {chain}") };
        let meant = if close.is_empty() { String::new() } else { format!(" Did you mean {}?", close.join(" or ")) };
        out["detail"] = json!(format!("Nobody has claimed {name}{on}.{meant}"));
        out["suggest"] = json!(close);
        return (404, out, None);
    }
    let (p, said) = with_page.first().copied().unwrap_or(&found[0]);
    out["chain"] = json!(p.net);
    out["holder"] = said["holder"].clone();
    out["claim"] = said["claim"].clone();
    // Another arcade's word (holder, claim and record alike) is told as such.
    out["looked_up_by"] = looked_up_by(said);
    // A deploy (v2, over Arcade inscriptions): its files are served in place under /site/ (deploy_reply), by path.
    if said["site"]["kind"] == "deploy" {
        out["chain_key"] = json!(p.key);
        out["kind"] = json!("deploy");
        out["deploy"] = said["site"]["id"].clone();
        out["history"] = said["history"].clone();
        out["url"] = json!(format!("/site/{}/{}{path}", quote(p.net), quote(&name)));
        return (200, out, None);
    }
    if said["page"].is_null() {
        out["detail"] = json!(format!("{name} has no site yet."));
        return (404, out, None);
    }
    let pages = page_fields(&mut out, &said["page"]);
    out["chains_declared"] = said["page"]["chains"].clone();
    out["collections"] = said["page"]["collections"].clone();
    out["launch"] = said["page"]["launch"].clone();
    out["chain_key"] = json!(p.key);
    // A live mirror on "/" covers every path: live first, the record's own page of that path as the fallback.
    let mut page = pages.get(&path).and_then(sites::Page::from_json);
    if let Some(sites::Page::Mirror { url: base, .. }) = pages.get("/").and_then(sites::Page::from_json) {
        let fallback = match &page {
            Some(sites::Page::Id(i)) => Some(i.clone()),
            Some(sites::Page::Mirror { id, .. } | sites::Page::App { id, .. }) => id.clone(),
            _ => None,
        };
        page = Some(sites::Page::Mirror { url: base, id: fallback });
    }
    let Some(page) = page else {
        out["detail"] = json!(format!("{name} has no page {path}."));
        return (404, out, None);
    };
    describe(&mut out, &page, p, &name, &path);
    (200, out, Some(page))
}

/// What an answer says of the page itself: its kind, where the Browser loads it from (`url`: every kind but a door),
/// and what the kind adds (a text's body and pictures, a door's app, a mirror, the inscription).
fn describe(out: &mut Value, page: &sites::Page, p: &'static ChainParams, name: &str, path: &str) {
    out["kind"] = json!(page.kind());
    match page {
        sites::Page::Text(body) => {
            let pictures = sites::pictures_of(body);
            note_seen(&pictures, p);
            out["body"] = json!(body);
            out["pictures"] = json!(pictures);
            // Drawn by /site, as the Browser shows it (before 2026-12-06 no url was given, and every text page
            // opened blank there).
            out["url"] = json!(format!("/site/{}/{}{path}", quote(p.net), quote(name)));
        }
        // A door to an App Store app: the Browse tab opens it in its own app window (its saves, rooms and wallet go
        // through the arcade as from the Apps tab), never inside the tab's sandboxed frame.
        sites::Page::App { chain, txid, id } => {
            out["app"] = json!({"chain": chain, "txid": txid});
            out["detail"] = json!(format!("{name} opens an app: open it from the Browser tab or the Apps tab."));
            if let Some(id) = id {
                note_seen(std::slice::from_ref(id), p);
                out["fallback"] = json!(id);
            }
        }
        sites::Page::Mirror { url, id } => {
            out["url"] = json!(format!("/site/{}/{}{path}", quote(p.net), quote(name)));
            // `allowed`: the user said to load this host live (explorer.browse_live); until then /site serves the
            // inscribed copy and the Browser asks first.
            out["mirror"] = json!({"url": url, "live": mirror_up(url), "allowed": mirror_allowed(url)});
            if let Some(id) = id {
                note_seen(std::slice::from_ref(id), p);
                out["inscription"] = json!(id);
            }
        }
        other => {
            out["url"] = json!(format!("/site/{}/{}{path}", quote(p.net), quote(name)));
            if let sites::Page::Id(id) = other {
                note_seen(std::slice::from_ref(id), p);
                out["inscription"] = json!(id);
            }
        }
    }
}


/// The Browse tab (this computer's window, docs/API.md): "explorer.browse" {address, chain?} is /r/site/<address>'s
/// answer with its HTTP status as `status` (200 a page; 300 `choices`, the name has a site on several chains; 404
/// unclaimed, with `suggest`, or claimed with no site or no such page); "explorer.browse_sites" {offset?, limit?} is
/// /r/sites in pages (every name with a site, every chain this arcade reads, newest first).
pub fn browse(node: &Node, cmd: &str, req: &Value) -> Result<Value, String> {
    let num = |k: &str, d: u64| req[k].as_u64().or_else(|| req[k].as_str().and_then(|s| s.parse().ok())).unwrap_or(d);
    // The chains /content served from since the Browser opened a page (its chain notice).
    if cmd == "explorer.browse_live" {
        return browse_live(node, req);
    }
    if cmd == "explorer.browse_used" {
        return Ok(json!({"chains": used_since(num("since", 0)), "now": now_ms()}));
    }
    if cmd == "explorer.pieces" {
        let id = req["id"].as_str().and_then(piece_id).ok_or("id required (<txid>i<n>, or an ARCADE inscription's txid)")?;
        return Ok(pieces(node, &id));
    }
    if cmd == "browse.keep_site" {
        let root = req["id"].as_str().and_then(piece_id).ok_or("id required (the site's page, deploy or record)")?;
        let address: String = req["address"].as_str().unwrap_or("").trim().chars().take(200).collect();
        return keep_site(node, &root, &address, req["on"] != false);
    }
    if cmd == "browse.kept_sites" {
        return Ok(json!({"sites": kept_index(node)["sites"].clone(), "bytes": kept_bytes(node)}));
    }
    if cmd == "explorer.part_of" {
        let id = req["id"].as_str().and_then(piece_id).ok_or("id required (<txid>i<n>, or an ARCADE inscription's txid)")?;
        return part_of(node, &id);
    }
    if cmd == "explorer.mx_check" {
        let id = req["id"].as_str().ok_or("id required (a matrix collection's items table or manifest)")?;
        return Ok(mx_check(node, id));
    }
    if cmd == "explorer.browse_sites" && req["chains_only"] == true {
        // The Browser's chain drop-down at once, without waiting for every chain's directory.
        let on: Vec<Value> = chains(node).iter().map(|p| json!({"key": p.key, "net": p.net, "name": p.name})).collect();
        return Ok(json!({"chains": on}));
    }
    if cmd == "explorer.browse_sites" {
        let (offset, limit) = (num("offset", 0) as usize, num("limit", 50).clamp(1, 200) as usize);
        let mut names = all_sites(node)?;
        // A filter (name or title contains it), so the Browser never takes the whole directory to search it.
        let q = req["q"].as_str().map(|q| q.trim().to_lowercase()).unwrap_or_default();
        if !q.is_empty() {
            names.retain(|n| n["name"].as_str().is_some_and(|x| x.contains(&q)) || n["title"].as_str().is_some_and(|t| t.to_lowercase().contains(&q)));
        }
        let part: Vec<Value> = names.iter().skip(offset).take(limit).cloned().map(keyed).collect();
        let next = (offset + limit < names.len()).then_some(offset + limit);
        // The chains a name can be looked up on (the Browser's chain drop-down).
        let on: Vec<Value> = chains(node).iter().map(|p| json!({"key": p.key, "net": p.net, "name": p.name})).collect();
        return Ok(json!({"names": part, "total": names.len(), "offset": offset, "limit": limit, "next": next, "chains": on}));
    }
    if req["all"].as_bool() == Some(true) {
        return Ok(all_versions(node, req["address"].as_str().map(str::trim).unwrap_or("")));
    }
    let address = req["address"].as_str().map(str::trim).filter(|a| !a.is_empty()).ok_or("give an address: a name like yours.doge, with a page path after it if you like (yours.doge/about)")?;
    let since = now_ms();
    let (code, mut out, _) = any_site(node, address, req["chain"].as_str().unwrap_or(""));
    out["status"] = json!(code);
    // From when the chain notice counts what /content serves (explorer.browse_used).
    out["now"] = json!(since);
    if let Some(c) = out.get_mut("choices").and_then(Value::as_array_mut) {
        for x in c.iter_mut() {
            *x = keyed(x.take());
        }
    }
    Ok(keyed(out))
}

// ---------------- pieces: what a page is built from, and which sites an inscription is part of ----------------

/// Whether `s` is an inscription id, `<64 hex>i<n>`.
fn is_iid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() > 65 && b.len() <= 75 && b[..64].iter().all(u8::is_ascii_hexdigit) && b[64] == b'i' && b[65..].iter().all(u8::is_ascii_digit)
}

/// An id as pieces, Keep this site and part_of take it: `<txid>i<n>`, or a bare txid, which is how ARCADE names an
/// Arcade inscription (inscnames::norm strips "i0", and a deploy's map and mounts name its blocks so), read as
/// `<txid>i0` (review of #140: an ARCADE site's root was refused as "id required").
fn piece_id(s: &str) -> Option<String> {
    let s = s.trim().to_ascii_lowercase();
    if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(format!("{s}i0"));
    }
    is_iid(&s).then_some(s)
}

/// Every inscription id named in `bytes` (a record, a deploy, an HTML page's /content/<id>), once each, in order. Only
/// `<txid>i<n>` in free text: a bare 64-hex run there may be any hash (a deploy's sha256 values), so bare ids are read
/// only where a deploy names its blocks ([`deploy_ids`]).
fn ids_in(bytes: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i + 65 < bytes.len() {
        let hex = bytes[i..i + 64].iter().all(u8::is_ascii_hexdigit) && (i == 0 || !bytes[i - 1].is_ascii_hexdigit());
        if hex && bytes[i + 64] == b'i' {
            let mut j = i + 65;
            while j < bytes.len() && bytes[j].is_ascii_digit() && j - i < 75 {
                j += 1;
            }
            if j > i + 65 {
                let id = String::from_utf8_lossy(&bytes[i..j]).to_lowercase();
                if !out.contains(&id) {
                    out.push(id);
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// A deploy v2's blocks and mounted deploys (its `map` and `mount` values, bare txids or `<txid>i<n>`), as ids.
fn deploy_ids(bytes: &[u8]) -> Vec<String> {
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else { return Vec::new() };
    if v["p"] != "deploy" || v["v"] != 2 {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for k in ["map", "mount"] {
        for x in v[k].as_object().into_iter().flat_map(|m| m.values()) {
            if let Some(id) = x.as_str().and_then(piece_id) {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
    }
    out
}

/// The pieces one piece names: a deploy's blocks and mounts, then every `<txid>i<n>` in its text.
fn named_by(ct: &str, bytes: &[u8]) -> Vec<String> {
    if !names_pieces(ct) {
        return Vec::new();
    }
    let mut out = deploy_ids(bytes);
    for id in ids_in(bytes) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Kinds of content whose text may name other inscriptions (followed when building the tree of pieces).
fn names_pieces(ctype: &str) -> bool {
    let t = ctype.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    t.starts_with("text/") || t.ends_with("json") || t.ends_with("javascript") || t == "image/svg+xml"
}

/// One piece's (content type, bytes, how it is vouched for): an Arcade inscription from this arcade's own ARCADE ledger
/// first (a `<txid>i0`), else [`content`]. `ask`: whether the chains' lenders and the mesh may be asked when it isn't
/// here.
fn piece(node: &Node, id: &str, ask: bool) -> Option<(String, Vec<u8>, Vouched)> {
    if let (Some(p), Some(t)) = (insc_names_chain(), id.strip_suffix("i0").filter(|t| t.len() == 64)) {
        if let Ok(c) = arcade_ledger::content::content(&node.chain, p, t) {
            return Some((c.content_type, c.bytes, Vouched::Chain));
        }
    }
    content(node, id, ask)
}

/// Most pieces followed for one page; deeper than this, a piece's own pieces aren't read.
const PIECES_MAX: usize = 300;
const PIECES_DEPTH: usize = 4;
/// The most time one explorer.pieces (or one Keep this site) spends reading pieces; what isn't read by then is left.
const PIECES_BUDGET_MS: u128 = 4_000;

/// The tree of inscriptions `id` is built from (explorer.pieces): each piece once, with the piece that names it,
/// its depth, content type and size; `missing` where its bytes couldn't be had. Review of #140: this is a Public read
/// a page or a mesh peer can ask for, so only the root may be asked of the lenders and the mesh; every piece below is
/// read from what this arcade has (its own chains, its kept and cached copies), and the whole walk stops after
/// [`PIECES_BUDGET_MS`] (`timed_out`) or [`PIECES_MAX`] pieces (`capped`).
pub fn pieces(node: &Node, id: &str) -> Value {
    let started = Instant::now();
    let mut seen: Vec<String> = vec![id.to_string()];
    let mut out = Vec::new();
    let mut queue: std::collections::VecDeque<(String, Option<String>, usize)> = [(id.to_string(), None, 0)].into();
    let (mut capped, mut timed_out) = (false, false);
    while let Some((cur, from, depth)) = queue.pop_front() {
        if started.elapsed().as_millis() > PIECES_BUDGET_MS {
            timed_out = true;
            break;
        }
        let got = piece(node, &cur, depth == 0);
        let row = match &got {
            Some((ct, bytes, v)) => json!({"id": cur, "from": from, "depth": depth, "content_type": ct, "bytes": bytes.len(), "vouched": vouched_word(v)}),
            None => json!({"id": cur, "from": from, "depth": depth, "missing": true}),
        };
        out.push(row);
        let Some((ct, bytes, _)) = got else { continue };
        if depth >= PIECES_DEPTH {
            continue;
        }
        for next in named_by(&ct, &bytes) {
            if seen.contains(&next) {
                continue;
            }
            if seen.len() >= PIECES_MAX {
                capped = true;
                break;
            }
            seen.push(next.clone());
            queue.push_back((next, Some(cur.clone()), depth + 1));
        }
    }
    json!({"id": id, "pieces": out, "total": seen.len(), "capped": capped, "timed_out": timed_out})
}

fn vouched_word(v: &Vouched) -> &'static str {
    match v {
        Vouched::Chain => "chain",
        _ => "mesh",
    }
}

// ---------------- "Keep this site": its pieces held on this computer ----------------

/// Most bytes one kept site holds, and all kept sites together.
const KEEP_SITE_MAX: u64 = 50 << 20;
const KEEP_ALL_MAX: u64 = 500 << 20;
static KEEP_LOCK: Mutex<()> = Mutex::new(());

fn kept_dir(node: &Node) -> std::path::PathBuf {
    node.home.join("kept-sites")
}
fn kept_index(node: &Node) -> Value {
    std::fs::read(kept_dir(node).join("index.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({"sites": []}))
}
fn kept_bytes(node: &Node) -> u64 {
    kept_index(node)["sites"].as_array().into_iter().flatten().map(|s| s["bytes"].as_u64().unwrap_or(0)).sum()
}
/// A kept piece: (content type, bytes), read from this computer. Only pieces read from their chain (each checked
/// against its transaction) are kept, so a kept one is served as the chain's.
fn kept_piece(node: &Node, id: &str) -> Option<(String, Vec<u8>)> {
    if !is_iid(id) {
        return None;
    }
    let d = kept_dir(node).join("pieces");
    let ct = std::fs::read_to_string(d.join(format!("{id}.type"))).ok()?;
    let b = std::fs::read(d.join(format!("{id}.bin"))).ok()?;
    Some((ct, b))
}

/// Removes every kept piece file no site of `sites` names (a site let go, an earlier keep of the same site, a keep that
/// stopped half way), so what is on disk is always what the index counts.
fn kept_gc(pdir: &std::path::Path, sites: &[Value]) {
    let still: HashSet<String> = sites.iter().flat_map(|s| s["ids"].as_array().cloned().unwrap_or_default()).filter_map(|v| v.as_str().map(String::from)).collect();
    for e in std::fs::read_dir(pdir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let id = name.split('.').next().unwrap_or("").to_string();
        if is_iid(&id) && !still.contains(&id) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Keep a site (browse.keep_site {id, address, on}): its pieces (explorer.pieces) that were read from their chain
/// are written under <home>/kept-sites, and /content serves them from there first, so the site opens here even when
/// its chain or the mesh can't answer. Pieces only the mesh vouched for are left out (they'd be served as more than
/// they are). `on: false` lets the site go (a piece another kept site uses stays). The sizes are checked before
/// anything is written, and pieces no kept site names any more are removed (review of #141).
fn keep_site(node: &Node, root: &str, address: &str, on: bool) -> Result<Value, String> {
    let _one = KEEP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = kept_dir(node);
    let pdir = dir.join("pieces");
    std::fs::create_dir_all(&pdir).map_err(|e| e.to_string())?;
    let mut idx = kept_index(node);
    let mut sites: Vec<Value> = idx["sites"].as_array().cloned().unwrap_or_default();
    if !on {
        sites.retain(|s| s["root"] != root);
        idx["sites"] = json!(sites);
        std::fs::write(dir.join("index.json"), idx.to_string()).map_err(|e| e.to_string())?;
        kept_gc(&pdir, &sites);
        return Ok(json!({"kept": false, "root": root}));
    }
    let tree = pieces(node, root);
    // Read and sized first: nothing is written unless the whole site fits.
    let others: u64 = sites.iter().filter(|s| s["root"] != root).map(|s| s["bytes"].as_u64().unwrap_or(0)).sum();
    let (mut keep, mut bytes, mut left_out) = (Vec::new(), 0u64, Vec::new());
    for x in tree["pieces"].as_array().into_iter().flatten() {
        let Some(id) = x["id"].as_str() else { continue };
        if x["missing"] == true || x["vouched"] != "chain" {
            left_out.push(id.to_string());
            continue;
        }
        let Some((ct, b, Vouched::Chain)) = piece(node, id, false) else {
            left_out.push(id.to_string());
            continue;
        };
        bytes += b.len() as u64;
        if bytes > KEEP_SITE_MAX || others + bytes > KEEP_ALL_MAX {
            return Err(format!("too big to keep: a site keeps at most {} MB here, all sites {} MB", KEEP_SITE_MAX >> 20, KEEP_ALL_MAX >> 20));
        }
        keep.push((id.to_string(), ct, b));
    }
    let ids: Vec<String> = keep.iter().map(|k| k.0.clone()).collect();
    sites.retain(|s| s["root"] != root);
    sites.push(json!({"root": root, "address": address, "ids": ids, "bytes": bytes, "left_out": left_out, "at": now_ms()}));
    let wrote = (|| -> Result<(), String> {
        for (id, ct, b) in &keep {
            std::fs::write(pdir.join(format!("{id}.bin")), b).map_err(|e| e.to_string())?;
            std::fs::write(pdir.join(format!("{id}.type")), ct).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    if let Err(e) = wrote {
        // Half written: the site isn't kept, and what it wrote goes.
        sites.retain(|s| s["root"] != root);
        kept_gc(&pdir, &sites);
        return Err(e);
    }
    idx["sites"] = json!(sites);
    std::fs::write(dir.join("index.json"), idx.to_string()).map_err(|e| e.to_string())?;
    kept_gc(&pdir, &sites);
    Ok(json!({"kept": true, "root": root, "pieces": ids.len(), "bytes": bytes, "left_out": left_out, "capped": tree["capped"], "timed_out": tree["timed_out"]}))
}

/// Sites read for the reverse lookup at most, and how long one lookup table is kept.
const PART_SITES_MAX: usize = 200;
const PART_KEEP: u64 = 600;
type PartTable = HashMap<String, Vec<(String, String)>>;
/// The last table built: (when, the table, sites read, more sites than were read).
static PARTS: Mutex<Option<(Instant, PartTable, usize, bool)>> = Mutex::new(None);
static PART_BUILDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The reverse table: every piece of the newest [`PART_SITES_MAX`] sites (their page, and what it names two levels
/// down), each with the sites it is part of. Read only from what this arcade has (nothing asked of the mesh).
fn part_table(node: &Node) -> Result<(PartTable, usize, bool), String> {
    let sites = all_sites(node)?;
    let mut table: PartTable = HashMap::new();
    let partial = sites.len() > PART_SITES_MAX;
    for s in sites.iter().take(PART_SITES_MAX) {
        let (Some(name), Some(page)) = (s["name"].as_str(), s["page"].as_str().and_then(piece_id)) else { continue };
        let chain = s["chain"].as_str().unwrap_or("").to_string();
        let mut ids = vec![page.clone()];
        let mut level = vec![page];
        for _ in 0..2 {
            let mut next = Vec::new();
            for x in &level {
                let Some((ct, bytes, _)) = piece(node, x, false) else { continue };
                for y in named_by(&ct, &bytes) {
                    if !ids.contains(&y) && ids.len() < PIECES_MAX {
                        ids.push(y.clone());
                        next.push(y);
                    }
                }
            }
            level = next;
        }
        for x in ids {
            let e = table.entry(x).or_default();
            if !e.iter().any(|(n, c)| n == name && *c == chain) {
                e.push((name.to_string(), chain.clone()));
            }
        }
    }
    Ok((table, sites.len().min(PART_SITES_MAX), partial))
}

/// Which sites `id` is part of (explorer.part_of): every site of the Browse directory whose page (record or deploy)
/// names it, directly or through its pieces (two levels down), from the newest [`PART_SITES_MAX`] sites (`partial`
/// when there were more). Answered at once from the last table (review of #140: no caller waits for a build); a table
/// older than ten minutes, or none yet, is built again in the background, one build at a time (`building`).
fn part_of(node: &Node, id: &str) -> Result<Value, String> {
    let fresh = PARTS.lock().unwrap().as_ref().is_some_and(|(at, ..)| at.elapsed().as_secs() < PART_KEEP);
    let building = !fresh && !PART_BUILDING.swap(true, std::sync::atomic::Ordering::SeqCst);
    if building {
        let build = |node: &Node| {
            match part_table(node) {
                Ok((table, read, partial)) => *PARTS.lock().unwrap() = Some((Instant::now(), table, read, partial)),
                Err(e) => eprintln!("explorer.part_of: the table wasn't built: {e}"),
            }
            PART_BUILDING.store(false, std::sync::atomic::Ordering::SeqCst);
        };
        match node.me.get().and_then(|w| w.upgrade()) {
            Some(arc) => {
                if let Err(e) = std::thread::Builder::new().name("part_of".into()).spawn(move || build(&arc)) {
                    PART_BUILDING.store(false, std::sync::atomic::Ordering::SeqCst);
                    return Err(e.to_string());
                }
            }
            // (A node not started as the daemon starts it, as in tests: built here.)
            None => build(node),
        }
    }
    let g = PARTS.lock().unwrap();
    let Some((_, table, read, partial)) = g.as_ref() else {
        return Ok(json!({"id": id, "sites": [], "sites_read": 0, "partial": true, "building": true}));
    };
    let sites: Vec<Value> = table
        .get(id)
        .into_iter()
        .flatten()
        .map(|(name, chain)| keyed(json!({"name": name, "chain": chain})))
        .collect();
    Ok(json!({"id": id, "sites": sites, "sites_read": read, "partial": partial, "building": PART_BUILDING.load(std::sync::atomic::Ordering::SeqCst)}))
}

/// An answer naming its chain by network (`chain`, as /r/site says it) with the chain's key too (`chain_key`, as
/// the window's chain picker and Explorer name chains).
/// The Browser's "All chains": a name's version on every chain this arcade reads or asks on the mesh, where it is
/// claimed: holder, claim, and its site record if it has one. status 300 with `versions`, or 404 when no chain has it.
fn all_versions(node: &Node, address: &str) -> Value {
    let (name, _) = sites::split_address(address, true);
    let Some(name) = name else {
        return json!({"status": 400, "detail": "not a name: label.ending, like yours.dgb", "address": address});
    };
    let nets = chains(node);
    let mut versions = Vec::new();
    for (p, r) in ask_sites(node, &nets, &name) {
        let Ok(s) = r else { continue };
        if s["claim"].is_null() {
            continue;
        }
        let rec = &s["page"];
        let home = rec["pages"].as_object().and_then(|m| m.get("/")).and_then(sites::Page::from_json);
        versions.push(keyed(json!({"chain": p.net, "holder": s["holder"], "claim": s["claim"], "page": rec["id"], "number": rec["number"],
            "kind": home.as_ref().map(sites::Page::kind), "title": sites::title_of(home.as_ref()), "looked_up_by": looked_up_by(&s)})));
    }
    let asked: Vec<&str> = nets.iter().map(|p| p.key).collect();
    let none = versions.is_empty();
    json!({"name": name, "status": if none { 404 } else { 300 }, "versions": versions, "asked": asked,
        "detail": if none { format!("Nobody has claimed {name} on any chain this arcade can ask.") } else { String::new() }})
}

fn keyed(mut v: Value) -> Value {
    if let Some(k) = v["chain"].as_str().and_then(crate::chains::find_net).map(|p| p.key) {
        v["chain_key"] = json!(k);
    }
    v
}

// ---------------- close names (Python's difflib.get_close_matches) ----------------

/// Characters of `a` and `b` in matching blocks, longest block first and then each side of it
/// (difflib.SequenceMatcher without junk).
fn matching(a: &[char], b: &[char]) -> usize {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    // The longest block; of equals the one ending first in a, then first in b.
    let (mut best_i, mut best_j, mut best) = (0, 0, 0);
    let mut prev = vec![0usize; b.len() + 1];
    for i in 0..a.len() {
        let mut row = vec![0usize; b.len() + 1];
        for j in 0..b.len() {
            if a[i] == b[j] {
                let k = prev[j] + 1;
                row[j + 1] = k;
                if k > best {
                    (best_i, best_j, best) = (i + 1 - k, j + 1 - k, k);
                }
            }
        }
        prev = row;
    }
    if best == 0 {
        return 0;
    }
    best + matching(&a[..best_i], &b[..best_j]) + matching(&a[best_i + best..], &b[best_j + best..])
}

fn ratio(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    2.0 * matching(&a, &b) as f64 / (a.len() + b.len()) as f64
}

/// The `n` of `known` most like `word`, the closest first, each at least `cutoff` alike.
fn close_matches(word: &str, known: &[String], n: usize, cutoff: f64) -> Vec<String> {
    let mut scored: Vec<(f64, &String)> = known.iter().map(|x| (ratio(x, word), x)).filter(|(r, _)| *r >= cutoff).collect();
    scored.sort_by(|x, y| y.0.partial_cmp(&x.0).unwrap_or(std::cmp::Ordering::Equal).then_with(|| y.1.cmp(x.1)));
    scored.into_iter().take(n).map(|(_, x)| x.clone()).collect()
}

// ---------------- drawing ----------------

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

/// Percent-encoding of a URL path part (Python's urllib.parse.quote).
fn quote(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// MeshText as HTML, line by line. Links open under `base`; `here` is the site's own name.
fn draw(text: &str, here: &str, base: &str) -> String {
    let (mut out, mut pre) = (Vec::new(), false);
    for line in sites::py_lines(text) {
        if line.starts_with("```") {
            out.push(if pre { "</pre>".to_string() } else { "<pre>".to_string() });
            pre = !pre;
            continue;
        }
        if pre {
            out.push(esc(line));
            continue;
        }
        let s = line.trim_end();
        if let Some(rest) = s.strip_prefix("=>") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            if let Some(target) = parts.next().filter(|t| !t.is_empty()) {
                let to = if target.starts_with('/') { format!("{here}{target}") } else { target.strip_prefix("mesh://").unwrap_or(target).to_string() };
                let label = parts.next().map(str::trim_start).filter(|l| !l.is_empty()).unwrap_or(target);
                out.push(format!("<p class=\"l\"><a href=\"{}\">{}</a></p>", esc(&format!("{base}{to}")), esc(label)));
            }
        } else if let Some((alt, id)) = picture_line(s.trim()) {
            out.push(format!("<p class=\"pic\"><img src=\"/content/{}\" alt=\"{}\" style=\"max-width:100%;image-rendering:pixelated\"></p>", esc(&id), esc(alt)));
        } else if let Some(h) = s.strip_prefix("### ") {
            out.push(format!("<h3>{}</h3>", esc(h)));
        } else if let Some(h) = s.strip_prefix("## ") {
            out.push(format!("<h2>{}</h2>", esc(h)));
        } else if let Some(h) = s.strip_prefix("# ") {
            out.push(format!("<h1>{}</h1>", esc(h)));
        } else if let Some(li) = s.strip_prefix("* ") {
            out.push(format!("<p class=\"li\">&bull; {}</p>", esc(li)));
        } else if let Some(q) = s.strip_prefix('>') {
            out.push(format!("<blockquote>{}</blockquote>", esc(q.trim())));
        } else if !s.is_empty() {
            out.push(format!("<p>{}</p>", esc(s)));
        }
    }
    if pre {
        out.push("</pre>".to_string());
    }
    out.join("\n")
}

/// "![alt](inscription id)" -> (alt, id).
fn picture_line(s: &str) -> Option<(&str, String)> {
    let rest = s.strip_prefix("![")?;
    let (alt, rest) = rest.split_once("](")?;
    let id = rest.strip_suffix(')')?.trim().to_lowercase();
    (!alt.contains(']') && sites::is_inscription_id(&id)).then_some((alt, id))
}

// ---------------- the routes ----------------

pub struct Reply {
    pub code: u16,
    pub ctype: &'static str,
    pub location: Option<String>,
    pub body: Vec<u8>,
    /// A live mirror's page: the web's, fetched now, not the chain's (never given a site's saves, crate::sitesaves).
    pub live: bool,
}

fn reply_json(code: u16, v: &Value) -> Reply {
    Reply { code, ctype: "application/json", location: None, body: v.to_string().into_bytes(), live: false }
}

fn reply_html(code: u16, body: String) -> Reply {
    Reply { code, ctype: "text/html; charset=utf-8", location: None, body: body.into_bytes(), live: false }
}

fn unavailable(e: String) -> Reply {
    reply_json(503, &json!({"detail": e}))
}

/// A path's address part as typed ("+" stays a plus).
fn decode(s: &str) -> String {
    crate::http::pct_decode(&s.replace('+', "%2B"))
}

fn unchanged(code: u16, mut out: Value, have: &str) -> Value {
    if code == 200 && !have.is_empty() && out["page"] == have && !out["body"].is_null() {
        out.as_object_mut().unwrap().remove("body");
        out["unchanged"] = json!(true);
    }
    out
}

/// The page routes above, or None when `path` is not one of them. /r/mesh/picture and
/// /r/search are not served.
pub fn route(node: &Node, path: &str, q: &Map<String, Value>) -> Option<Reply> {
    let qs = |k: &str| q.get(k).map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).unwrap_or_default();
    let qn = |k: &str, d: u64| q.get(k).and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(d);
    if path == "/r/mesh" {
        return Some(match mesh_names(node) {
            Ok(names) => reply_json(200, &json!({"names": names})),
            Err(e) => unavailable(e),
        });
    }
    if path == "/r/sites" {
        let (page, per) = (qn("page", 0) as usize, qn("per", 50).clamp(1, 200) as usize);
        return Some(match all_sites(node) {
            Ok(names) => {
                let part: Vec<&Value> = names.iter().skip(page.saturating_mul(per)).take(per).collect();
                reply_json(200, &json!({"names": part, "total": names.len(), "page": page, "pages": names.len().div_ceil(per)}))
            }
            Err(e) => unavailable(e),
        });
    }
    if let Some(address) = path.strip_prefix("/r/mesh/") {
        if address.starts_with("picture/") {
            return None;
        }
        return Some(match mesh_page(node, &decode(address)) {
            Ok((code, out)) => reply_json(code, &unchanged(code, out, &qs("have"))),
            Err(e) => unavailable(e),
        });
    }
    if let Some(address) = path.strip_prefix("/r/site/") {
        let (code, out, _) = any_site(node, &decode(address), &qs("chain"));
        return Some(reply_json(code, &unchanged(code, out, &qs("have"))));
    }
    if let Some(rest) = path.strip_prefix("/lib/") {
        let (chain, address) = rest.split_once('/').unwrap_or((rest, ""));
        return Some(lib_reply(node, &decode(chain), &decode(address)));
    }
    if let Some(rest) = path.strip_prefix("/site/") {
        let (chain, address) = rest.split_once('/').unwrap_or((rest, ""));
        let chain = decode(chain);
        // A name whose site is a deploy (v2, over Arcade inscriptions): its files served in place, by path.
        if let Some(r) = deploy_reply(node, &chain, &decode(address)) {
            return Some(r);
        }
        let (code, out, page) = any_site(node, &decode(address), &chain);
        let head = "<!doctype html><meta charset=utf-8>";
        // The path as asked (a live site's paths can differ in case), for a mirror.
        let raw_path = decode(address).split_once('/').map(|(_, p)| format!("/{p}")).unwrap_or_else(|| "/".into());
        return Some(match page {
            Some(sites::Page::Mirror { url, id }) => {
                let base = format!("/site/{}/{}", quote(out["chain"].as_str().unwrap_or(&chain)), quote(out["name"].as_str().unwrap_or("")));
                // Live only once the user said so for this host (explorer.browse_live, a click in the Browser):
                // otherwise any page could make this arcade fetch a host of its choosing, which then sees the
                // viewer's address, by linking or redirecting here (review of PR 98).
                let allowed = mirror_allowed(&url);
                match allowed.then(|| mirror_fetch(&url, &raw_path, &base)).flatten() {
                    Some((ctype, body)) => Reply { code: 200, ctype, location: None, body, live: true },
                    None => match id {
                        Some(id) => Reply { code: 307, ctype: "text/plain", location: Some(format!("/content/{}", quote(&id))), body: Vec::new(), live: false },
                        None if !allowed => reply_html(200, format!("{head}<p>This page is a live mirror of {} (the web, not the chain) and has no inscribed copy. Open it in the Browser tab and choose to load it live.</p>", esc(&mirror_host(&url)))),
                        None => reply_html(502, format!("{head}<p>{} didn't answer, and this page has no inscribed copy.</p>", esc(&url))),
                    },
                }
            }
            Some(sites::Page::App { id: None, .. }) => reply_html(200, format!("{head}<p>{}</p>", esc(out["detail"].as_str().unwrap_or("")))),
            Some(sites::Page::Id(id) | sites::Page::App { id: Some(id), .. }) => Reply { code: 307, ctype: "text/plain", location: Some(format!("/content/{}", quote(&id))), body: Vec::new(), live: false },
            Some(sites::Page::Html(html)) => reply_html(200, html),
            Some(sites::Page::Text(body)) => {
                let name = out["name"].as_str().unwrap_or("");
                let title = out["title"].as_str().filter(|t| !t.is_empty()).unwrap_or(name);
                let base = format!("/site/{}/", quote(out["chain"].as_str().unwrap_or(&chain)));
                reply_html(200, format!("{head}<meta name=viewport content='width=device-width,initial-scale=1'><title>{}</title>{}", esc(title), draw(&body, name, &base)))
            }
            None => reply_html(code, format!("{head}<p>{}</p>", esc(out["detail"].as_str().unwrap_or("")))),
        });
    }
    None
}

// ---------------- which chains served content (the Browser's chain notice) ----------------

/// The chain each served inscription came from, and the latest served (ms, chain key), newest last.
static ID_CHAIN: Mutex<Option<HashMap<String, &'static str>>> = Mutex::new(None);
static USED: Mutex<std::collections::VecDeque<(u64, &'static str)>> = Mutex::new(std::collections::VecDeque::new());
const USED_KEEP: usize = 1024;

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn used(id: &str, from: Option<&'static ChainParams>) {
    let key = match from {
        Some(p) => {
            let mut m = ID_CHAIN.lock().unwrap();
            let m = m.get_or_insert_with(HashMap::new);
            if m.len() > 50_000 {
                m.clear();
            }
            m.insert(id.to_string(), p.key);
            Some(p.key)
        }
        None => ID_CHAIN.lock().unwrap().as_ref().and_then(|m| m.get(id).copied())
            .or_else(|| SEEN.lock().unwrap().as_ref().and_then(|m| m.get(id).map(|p| p.key))),
    };
    if let Some(k) = key {
        let mut u = USED.lock().unwrap();
        if u.len() >= USED_KEEP {
            u.pop_front();
        }
        u.push_back((now_ms(), k));
    }
}

/// The chains /content served from since `since` (ms), oldest first.
fn used_since(since: u64) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for (_, k) in USED.lock().unwrap().iter().filter(|(t, _)| *t >= since) {
        if !out.contains(k) {
            out.push(k);
        }
    }
    out
}

// ---------------- live mirrors (a record's {"mirror"} pages) ----------------

/// How long to wait for a mirror to connect, and for its answer; the most bytes taken; how long one that didn't answer
/// is left alone (its inscribed pages served meanwhile).
const MIRROR_CONNECT_MS: u64 = 1_500;
const MIRROR_READ_MS: u64 = 5_000;
const MIRROR_MAX: u64 = 8 << 20;
const MIRROR_DOWN_SECS: u64 = 30;
static MIRROR_DOWN: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);
/// Live answers kept a short while (a page's many parts, and the next viewer), up to MIRROR_KEEP bytes in all.
const MIRROR_KEEP_SECS: u64 = 120;
const MIRROR_KEEP: usize = 32 << 20;
type MirrorKept = HashMap<String, (Instant, &'static str, Vec<u8>)>;
static MIRROR_KEPT: Mutex<Option<(usize, MirrorKept)>> = Mutex::new(None);

/// The hosts the user said to load live, and when: each for MIRROR_OK_SECS (the page's parts and its next pages),
/// MIRROR_OK_MOST at most.
const MIRROR_OK_SECS: u64 = 600;
const MIRROR_OK_MOST: usize = 256;
static MIRROR_OK: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

/// Whether the user said to load this mirror's host live, lately.
pub fn mirror_allowed(url: &str) -> bool {
    MIRROR_OK.lock().unwrap().as_ref().and_then(|m| m.get(&mirror_host(url))).is_some_and(|t| t.elapsed().as_secs() < MIRROR_OK_SECS)
}

fn mirror_allow(url: &str) {
    let mut g = MIRROR_OK.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    m.retain(|_, t| t.elapsed().as_secs() < MIRROR_OK_SECS);
    if m.len() >= MIRROR_OK_MOST {
        m.clear();
    }
    m.insert(mirror_host(url), Instant::now());
}

/// "explorer.browse_live" {address, chain?} (Local: this computer's window only, after a click on the Browser's
/// button naming the host): the live mirror of that page may be fetched for the next MIRROR_OK_SECS.
fn browse_live(node: &Node, req: &Value) -> Result<Value, String> {
    let address = req["address"].as_str().map(str::trim).filter(|a| !a.is_empty()).ok_or("give the address of the page with a live mirror")?;
    match any_site(node, address, req["chain"].as_str().unwrap_or("")) {
        (200, _, Some(sites::Page::Mirror { url, .. })) => {
            mirror_allow(&url);
            Ok(json!({"host": mirror_host(&url), "allowed": true, "seconds": MIRROR_OK_SECS}))
        }
        (_, out, _) => Err(format!("{address} has no live mirror{}", out["detail"].as_str().map(|d| format!(": {d}")).unwrap_or_default())),
    }
}

/// The addresses of a mirror's host, public ones only (arcade_ledger::sites::public_ip): asked when the connection
/// is made, so what is checked is what is connected to. A name that resolves to this computer, the home network or
/// any other set-aside range (one address of several is enough) is refused: a record must not make arcades knock on
/// the networks they sit in (review of PR 98).
fn mirror_resolve(netloc: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
    let addrs: Vec<std::net::SocketAddr> = std::net::ToSocketAddrs::to_socket_addrs(netloc)?.collect();
    public_only(netloc, addrs)
}

fn public_only(netloc: &str, addrs: Vec<std::net::SocketAddr>) -> std::io::Result<Vec<std::net::SocketAddr>> {
    if addrs.is_empty() || addrs.iter().any(|a| !sites::public_ip(a.ip())) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("{netloc} is not an address on the public internet: a live mirror is never fetched from this computer or a private network")));
    }
    Ok(addrs)
}

/// One agent for every mirror, so a page's parts reuse its connections (no TLS handshake each) and no cookies are kept.
fn mirror_agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .resolver(mirror_resolve)
            .timeout_connect(std::time::Duration::from_millis(MIRROR_CONNECT_MS))
            .timeout(std::time::Duration::from_millis(MIRROR_READ_MS))
            .redirects(0)
            .max_idle_connections_per_host(8)
            .user_agent("ARCADE-mirror/1")
            .build()
    })
}

fn mirror_host(url: &str) -> String {
    url.trim_start_matches("https://").split('/').next().unwrap_or("").to_lowercase()
}

/// Whether a mirror is thought to answer now (not failed in the last minute).
pub fn mirror_up(url: &str) -> bool {
    let h = mirror_host(url);
    !MIRROR_DOWN.lock().unwrap().as_ref().and_then(|m| m.get(&h)).is_some_and(|t| t.elapsed().as_secs() < MIRROR_DOWN_SECS)
}

/// The content types a mirror is served with (anything else is refused: the inscribed page instead).
fn mirror_type(ct: &str, path: &str) -> Option<&'static str> {
    let t = ct.split(';').next().unwrap_or("").trim().to_lowercase();
    let ext = path.rsplit('/').next().unwrap_or("").rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    Some(match (t.as_str(), ext.as_str()) {
        ("text/html", _) => "text/html; charset=utf-8",
        ("text/css", _) => "text/css; charset=utf-8",
        ("application/javascript" | "text/javascript", _) => "text/javascript; charset=utf-8",
        ("application/json", _) => "application/json",
        ("text/plain", _) => "text/plain; charset=utf-8",
        ("image/png", _) => "image/png",
        ("image/jpeg", _) => "image/jpeg",
        ("image/webp", _) => "image/webp",
        ("image/gif", _) => "image/gif",
        ("image/svg+xml", _) => "image/svg+xml",
        ("image/x-icon" | "image/vnd.microsoft.icon", _) => "image/x-icon",
        ("font/woff2", _) | (_, "woff2") => "font/woff2",
        ("font/woff", _) | (_, "woff") => "font/woff",
        ("application/xml" | "text/xml", _) => "application/xml",
        _ => return None,
    })
}

/// A live page's links back into the mirror: root-relative ("/x") and the mirror's own absolute URLs ("https://host/x")
/// become `base` + path, so the page and its parts load through this arcade, never straight from the web.
fn mirror_rewrite(body: &str, origin: &str, base: &str) -> String {
    let mut s = body.replace(&format!("{origin}/"), "\u{1}/").replace(origin, "\u{1}");
    for (lead, q) in [("href=", '"'), ("src=", '"'), ("href=", '\''), ("src=", '\''), ("action=", '"'), ("url(", '"'), ("url(", '\'')] {
        s = s.replace(&format!("{lead}{q}/"), &format!("{lead}{q}\u{2}"));
    }
    s = s.replace("url(/", "url(\u{2}");
    // "//host" (protocol-relative) is left alone: \u{2} followed by "/" was one.
    s = s.replace("\u{2}/", "//").replace('\u{2}', &format!("{base}/")).replace('\u{1}', base);
    s
}

/// A mirror's page at `path`, fetched by this arcade (https only, no cookies, no redirects, no viewer headers), with
/// its links kept inside `base` (the site's /site/<chain>/<name>); None when it is down or answers anything else.
fn mirror_fetch(url: &str, path: &str, base: &str) -> Option<(&'static str, Vec<u8>)> {
    if !mirror_up(url) || path.contains("..") || !sites::public_host(&mirror_host(url)) {
        return None;
    }
    let origin = format!("https://{}", mirror_host(url));
    let full = if path == "/" { url.to_string() } else { format!("{}{path}", url.trim_end_matches('/')) };
    if let Some((at, ct, b)) = MIRROR_KEPT.lock().unwrap().as_ref().and_then(|k| k.1.get(&full).cloned()) {
        if at.elapsed().as_secs() < MIRROR_KEEP_SECS {
            return Some((ct, b));
        }
    }
    // A page (not one of its parts) that fails marks the site down, so the next pages are its inscribed copy at once;
    // a part that fails is only missing.
    let page = path == "/" || path.ends_with('/') || path.ends_with(".html") || !path.rsplit('/').next().unwrap_or("").contains('.');
    let down = |why: &str| {
        eprintln!("mirror {full}: {why}");
        if page {
            MIRROR_DOWN.lock().unwrap().get_or_insert_with(HashMap::new).insert(mirror_host(url), Instant::now());
        }
    };
    let r = match mirror_agent().get(&full).call() {
        Ok(r) if r.status() == 200 => r,
        Ok(_) | Err(ureq::Error::Status(..)) => return None, // answered, just not this path: still up
        Err(e) => {
            down(&e.to_string());
            return None;
        }
    };
    let ctype = mirror_type(r.content_type(), path)?;
    let mut body = Vec::new();
    if let Err(e) = std::io::Read::read_to_end(&mut std::io::Read::take(r.into_reader(), MIRROR_MAX + 1), &mut body) {
        down(&e.to_string());
        return None;
    }
    if body.len() as u64 > MIRROR_MAX {
        return None;
    }
    if ctype.starts_with("text/html") || ctype.starts_with("text/css") {
        body = mirror_rewrite(&String::from_utf8_lossy(&body), &origin, base).into_bytes();
    }
    let mut g = MIRROR_KEPT.lock().unwrap();
    let k = g.get_or_insert_with(|| (0, HashMap::new()));
    if k.0 + body.len() > MIRROR_KEEP {
        *k = (0, HashMap::new());
    }
    k.0 += body.len();
    k.1.insert(full, (Instant::now(), ctype, body.clone()));
    Some((ctype, body))
}

// ---------------- /content/<inscription id> ----------------

/// How far /content's bytes are vouched for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vouched {
    /// This arcade's own ord index, or read from the inscription's own transactions (each checked
    /// against its txid): the chain's bytes and type. Kept, and served as never changing.
    Chain,
    /// Only what arcades on the mesh sent (its transactions can't be read here): how many
    /// independent ones sent the same type and bytes. Served, but kept only a short while and
    /// never as the chain's.
    Holders(usize),
}

impl Vouched {
    pub fn level(self) -> crate::vouch::Level {
        match self {
            Vouched::Chain => crate::vouch::Level::Green,
            Vouched::Holders(n) => crate::vouch::Level::of_sources(n),
        }
    }
}

/// How long bytes only arcades vouch for are kept here.
const SAID_SECS: u64 = 300;

/// An ord inscription's (content type, bytes) for /content: from a chain this arcade keeps the
/// ord index of, else (`ask`: the request came from this computer) found through an arcade on the
/// mesh. Its record only names the transactions: the bytes and the type are read from those, each
/// checked against its txid. When no transaction can be read here (a chain neither kept nor
/// borrowed), the previews of up to three independent arcades are compared (pictures up to 4 MB,
/// text up to 64 KB): one arcade's is served with a yellow mark, arcades that disagree get nothing.
pub fn content(node: &Node, id: &str, ask: bool) -> Option<(String, Vec<u8>, Vouched)> {
    content_at(node, id, ask, 0)
}

/// A matrix collection checked as the site kit's docs/MATRIX.md §5 says (the Browser's mark beside a page that shows
/// one): the manifest's sha256 is its sheet's, the sheet is pictures only (no script, nothing loaded from elsewhere),
/// every item names cells the manifest has, no two items are the same, and there are `supply`. Green when all hold
/// and every piece was read from a chain here; yellow when a piece came only from the mesh; red with the problems.
pub fn mx_check(node: &Node, id: &str) -> Value {
    use sha2::Digest;
    let mut problems: Vec<String> = Vec::new();
    let mut only_mesh = false;
    let mut read = |id: &str, what: &str, problems: &mut Vec<String>| -> Option<(String, Vec<u8>)> {
        match content_at(node, id, true, 0) {
            Some((ct, b, v)) => {
                only_mesh |= !matches!(v, Vouched::Chain);
                Some((ct, b))
            }
            None => {
                problems.push(format!("its {what} ({id}) can't be read here"));
                None
            }
        }
    };
    let json_of = |b: &[u8]| serde_json::from_slice::<Value>(b).ok();
    let mut out = json!({"id": id});
    let first = read(id, "items table or manifest", &mut problems).and_then(|(_, b)| json_of(&b));
    let (table, manifest_id) = match first.as_ref().map(|v| (v["p"].as_str(), v)) {
        Some((Some("matrix-items"), v)) => (Some(v.clone()), v["c"].as_str().map(String::from)),
        Some((Some("matrix"), _)) => (None, Some(id.to_string())),
        _ => {
            problems.push("it isn't a matrix items table or manifest".into());
            (None, None)
        }
    };
    let man = manifest_id.as_deref().and_then(|m| read(m, "manifest", &mut problems)).and_then(|(_, b)| json_of(&b)).filter(|m| m["p"] == "matrix");
    if manifest_id.is_some() && man.is_none() && problems.is_empty() {
        problems.push("its manifest isn't a matrix manifest".into());
    }
    if let Some(m) = &man {
        out["manifest"] = json!(manifest_id);
        out["title"] = m["title"].clone();
        out["supply"] = m["supply"].clone();
        out["layers"] = json!(m["layers"].as_array().map(|l| l.len()).unwrap_or(0));
        out["license"] = m["license"].clone();
        if let Some(sheet_id) = m["sheet"].as_str() {
            out["sheet"] = json!(sheet_id);
            if let Some((ct, b)) = read(sheet_id, "sheet", &mut problems) {
                if m["sha256"].as_str() != Some(hex::encode(sha2::Sha256::digest(&b)).as_str()) {
                    problems.push("the sheet isn't the one the manifest's sha256 names".into());
                }
                let text = String::from_utf8_lossy(&b).to_lowercase();
                if ct.contains("svg") && (text.contains("<script") || text.contains("<foreignobject") || text.contains(" on") && text.contains("=\"javascript:")) {
                    problems.push("the sheet carries a script: a sheet is pictures only".into());
                }
                if ct.contains("svg") && text.match_indices("href=\"").any(|(i, _)| !text[i + 6..].starts_with("data:") && !text[i + 6..].starts_with('#')) {
                    problems.push("the sheet loads something from outside itself".into());
                }
            }
        } else {
            problems.push("the manifest names no sheet".into());
        }
        if let Some(t) = &table {
            out["items"] = json!(id);
            let sizes: Vec<usize> = m["layers"].as_array().map(|l| l.iter().map(|x| x["traits"].as_array().map(|t| t.len()).unwrap_or(0)).collect()).unwrap_or_default();
            let rows = t["t"].as_array().cloned().unwrap_or_default();
            let mut seen = std::collections::HashSet::new();
            let mut bad = 0usize;
            for r in &rows {
                let cells: Vec<i64> = r.as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default();
                if cells.len() != sizes.len() || cells.iter().zip(&sizes).any(|(c, s)| *c < -1 || *c >= *s as i64) || !seen.insert(cells) {
                    bad += 1;
                }
            }
            if bad > 0 {
                problems.push(format!("{bad} of {} items name cells the manifest hasn't, or repeat an item", rows.len()));
            }
            if m["supply"].as_u64().is_some_and(|s| s != rows.len() as u64) {
                problems.push(format!("{} items, but the manifest says {}", rows.len(), m["supply"]));
            }
            out["count"] = json!(rows.len());
        }
    }
    out["trust"] = json!(if !problems.is_empty() { "red" } else if only_mesh { "yellow" } else { "green" });
    out["problems"] = json!(problems);
    out
}

/// An inscription being looked up on the mesh here ([`content_at`]): while one is, another lookup of it waits (at most
/// MESH_RAW_SECS and a little more, then goes on anyway).
struct OneAtATime(String);

fn busy() -> &'static (Mutex<HashSet<String>>, std::sync::Condvar) {
    static B: std::sync::OnceLock<(Mutex<HashSet<String>>, std::sync::Condvar)> = std::sync::OnceLock::new();
    B.get_or_init(Default::default)
}

impl OneAtATime {
    fn take(id: &str) -> OneAtATime {
        let (m, cv) = busy();
        let until = Instant::now() + Duration::from_secs(MESH_RAW_SECS + 30);
        let mut g = m.lock().unwrap();
        while g.contains(id) {
            let Some(left) = until.checked_duration_since(Instant::now()) else { break };
            g = cv.wait_timeout(g, left).unwrap().0;
        }
        g.insert(id.to_string());
        OneAtATime(id.to_string())
    }
}

impl Drop for OneAtATime {
    fn drop(&mut self) {
        let (m, cv) = busy();
        m.lock().unwrap().remove(&self.0);
        cv.notify_all();
    }
}

fn content_at(node: &Node, id: &str, ask: bool, depth: u32) -> Option<(String, Vec<u8>, Vouched)> {
    let id = id.to_lowercase();
    if !sites::is_inscription_id(&id) {
        return None;
    }
    static KEPT: Mutex<Option<(usize, HashMap<String, (String, Vec<u8>)>)>> = Mutex::new(None);
    static SAID: Mutex<Option<(usize, HashMap<String, (Instant, String, Vec<u8>, usize)>)>> = Mutex::new(None);
    if let Some((ct, b)) = KEPT.lock().unwrap().as_ref().and_then(|k| k.1.get(&id).cloned()) {
        used(&id, None);
        return Some((ct, b, Vouched::Chain));
    }
    if let Some((at, ct, b, n)) = SAID.lock().unwrap().as_ref().and_then(|k| k.1.get(&id).cloned()) {
        if at.elapsed().as_secs() < SAID_SECS {
            used(&id, None);
            return Some((ct, b, Vouched::Holders(n)));
        }
    }
    if let Some((ct, b)) = kept_piece(node, &id) {
        used(&id, None);
        return Some((ct, b, Vouched::Chain));
    }
    // Asked of the mesh: one lookup per inscription at a time (a page's files, or several frames, asking for the same
    // big inscription at once would each rebuild it); the others wait for it and take what it kept.
    let _one = (ask && depth == 0).then(|| OneAtATime::take(&id));
    if _one.is_some() {
        if let Some((ct, b)) = KEPT.lock().unwrap().as_ref().and_then(|k| k.1.get(&id).cloned()) {
            used(&id, None);
            return Some((ct, b, Vouched::Chain));
        }
        if let Some((at, ct, b, n)) = SAID.lock().unwrap().as_ref().and_then(|k| k.1.get(&id).cloned()) {
            if at.elapsed().as_secs() < SAID_SECS {
                used(&id, None);
                return Some((ct, b, Vouched::Holders(n)));
            }
        }
    }
    let here = keeps(node, "ord");
    let mut from: Option<&'static ChainParams> = None;
    let mut got = match arcade_item(node, &id) {
        Some(x) => {
            from = arc_names_chain();
            Some(x)
        }
        None => here.iter().find_map(|p| ord::content(&node.chain, p, &id).ok().map(|x| (p, x))).map(|(p, x)| {
            from = Some(*p);
            x
        }),
    }
    .map(|(ct, b)| (ct, b, Vouched::Chain));
    // A chain whose ord reads a monOS arcade answers (crate::monosord): the bytes read from the inscription's own
    // transaction there, checked against its txid, are the chain's.
    if got.is_none() && ask {
        for p in ALL_CHAINS.iter().copied().filter(|p| crate::monosord::available(node, p)) {
            if let Ok((ct, b, true)) = crate::monosord::content(node, p, &id) {
                from = Some(p);
                got = Some((ct, b, Vouched::Chain));
                break;
            }
        }
    }
    if got.is_none() && ask {
        let seen = SEEN.lock().unwrap().as_ref().and_then(|m| m.get(&id).copied());
        let mut list: Vec<&'static ChainParams> = seen.into_iter().collect();
        if seen.is_none() {
            // Chains whose names can be read, and those an arcade on the mesh keeps (a borrowed chain's inscriptions
            // are asked of whoever keeps it, as the Explorer does; Dogecoin's come without its names).
            list = chains(node);
            let ords: Vec<&'static ChainParams> = ALL_CHAINS.iter().copied().filter(|p| !list.iter().any(|l| l.chain_no == p.chain_no) && !crate::shares::index_holders(node, p.net, "").is_empty()).collect();
            list.extend(ords);
        }
        // A chain said to keep the ord index here can still miss it (a borrowed chain's index, still being read):
        // its local lookup just failed, so it is asked of the mesh too, as the Explorer does.
        let answers: Vec<(&'static ChainParams, Value)> = each(&list, |p| crate::explorer::handle(node, "explorer.inscription", &json!({"chain": p.key, "id": id})))
            .into_iter()
            .filter_map(|(p, r)| Some((p, r.ok()?)))
            .collect();
        for (p, r) in &answers {
            if let Some(g) = checked(node, p, &id, r, depth) {
                from = Some(*p);
                got = Some(g);
                break;
            }
        }
        if got.is_none() {
            got = compared(node, &id, &answers, depth);
        }
    }
    if got.is_some() && depth == 0 {
        used(&id, from);
    }
    match &got {
        Some((ct, body, Vouched::Chain)) => {
            let mut g = KEPT.lock().unwrap();
            let k = g.get_or_insert_with(|| (0, HashMap::new()));
            if k.0 + body.len() > CONTENT_KEEP {
                *k = (0, HashMap::new());
            }
            if body.len() <= CONTENT_KEEP / 4 {
                k.0 += body.len();
                k.1.insert(id, (ct.clone(), body.clone()));
            }
        }
        Some((ct, body, Vouched::Holders(n))) => {
            let mut g = SAID.lock().unwrap();
            let k = g.get_or_insert_with(|| (0, HashMap::new()));
            if k.0 + body.len() > CONTENT_KEEP / 4 {
                *k = (0, HashMap::new());
            }
            if body.len() <= CONTENT_KEEP / 16 {
                k.0 += body.len();
                k.1.insert(id, (Instant::now(), ct.clone(), body.clone(), *n));
            }
        }
        None => {}
    }
    got
}

/// Largest inscription read from a borrowed chain's transactions for /content, and the most piece
/// transactions a record may name for it. On Dogecoin (and its testnet) at least what is inscribed there from an
/// arcade ([`rebuild_most`]: 5,000,000 bytes in about 3,500 transactions, issue #162).
const REBUILD_MOST: u64 = 4 << 20;
const REBUILD_PIECES: usize = 5_000;

/// [`REBUILD_MOST`] on `p`, or the most an arcade inscribes there (crate::doginals::max_bytes) when that is more.
fn rebuild_most(p: &ChainParams) -> u64 {
    REBUILD_MOST.max(crate::doginals::max_bytes(p) as u64)
}

/// Transactions of chain `p` by txid: this arcade's own copies, the rest from the chain's lenders, each
/// checked against its txid. None when a piece can't be had.
fn txs_of(node: &Node, p: &'static ChainParams, txids: &[arcade_chain::Hash256]) -> Option<HashMap<arcade_chain::Hash256, arcade_chain::Tx>> {
    let mut out = HashMap::new();
    let mut want = Vec::new();
    for h in txids {
        let own = node.chain.tx_raw(p, h).ok().flatten().and_then(|(raw, _)| arcade_chain::Tx::parse_with(&raw, &p.format).ok()).filter(|t| t.txid == *h);
        match own {
            Some(t) => {
                out.insert(*h, t);
            }
            None => want.push(*h),
        }
    }
    if !want.is_empty() {
        if crate::borrow::is_borrowed(p.key) {
            out.extend(crate::borrow::raw_txs(node, p, &want).ok()?);
        } else {
            // Not kept nor borrowed here: from an arcade keeping the chain (explorer.raw_txs), each checked against its
            // txid, so it doesn't matter which arcade sent it. An arcade without Dogecoin can then show a Dogecoin
            // inscription too big to come whole in an Explorer preview (a page of more than a few kB).
            out.extend(mesh_raw_txs(node, p, &want)?);
        }
    }
    Some(out)
}

/// A transaction another arcade sent as hex, when it is the one asked for (its txid is `want`).
fn raw_tx_checked(p: &ChainParams, want: &arcade_chain::Hash256, hex_tx: &Value) -> Option<arcade_chain::Tx> {
    let raw = hex::decode(hex_tx.as_str()?).ok()?;
    arcade_chain::Tx::parse_with(&raw, &p.format).ok().filter(|t| t.txid == *want)
}

/// explorer.raw_txs asks all mesh rebuilds here may make together per MESH_RAW_WINDOW (each at most RAW_TXS_MOST
/// transactions and about RAW_TXS_BYTES): a 5 MB Doginal is about 55 asks, a 256 kB page 3. A page, a light client's
/// question or a Browser frame can't make this arcade ask the mesh for more than this, however many it sends.
const MESH_RAW_ASKS: u32 = 240;
const MESH_RAW_WINDOW: Duration = Duration::from_secs(60);
/// One rebuild's transactions from the mesh: at most this long in all.
const MESH_RAW_SECS: u64 = 120;
/// A rebuild that failed isn't tried again for this long (content_at asks each record it gets, compared() three more).
const MESH_RAW_FAILED_SECS: u64 = 60;

/// `n` explorer.raw_txs asks from the shared allowance, all or none.
fn mesh_raw_turns(n: u32) -> bool {
    static W: Mutex<Option<(Instant, u32)>> = Mutex::new(None);
    let mut g = W.lock().unwrap();
    let w = g.get_or_insert_with(|| (Instant::now(), 0));
    if w.0.elapsed() >= MESH_RAW_WINDOW {
        *w = (Instant::now(), 0);
    }
    if w.1 + n > MESH_RAW_ASKS {
        return false;
    }
    w.1 += n;
    true
}

/// `txids` of chain `p` from an arcade on the mesh keeping it, RAW_TXS_MOST at a time, each checked against its txid.
/// None when any can't be had or doesn't match, when the shared allowance can't cover it, or past MESH_RAW_SECS.
/// Answers aren't kept by mesh_ask's cache (they are big); the rebuilt inscription is kept by content_at.
fn mesh_raw_txs(node: &Node, p: &'static ChainParams, txids: &[arcade_chain::Hash256]) -> Option<HashMap<arcade_chain::Hash256, arcade_chain::Tx>> {
    use sha2::Digest;
    static FAILED: Mutex<Option<HashMap<[u8; 32], Instant>>> = Mutex::new(None);
    let mut k = sha2::Sha256::new();
    k.update(p.key.as_bytes());
    for t in txids {
        k.update(t.to_hex().as_bytes());
    }
    let key: [u8; 32] = k.finalize().into();
    {
        let mut g = FAILED.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        m.retain(|_, at| at.elapsed().as_secs() < MESH_RAW_FAILED_SECS);
        if m.contains_key(&key) {
            return None;
        }
    }
    let failed = || {
        let mut g = FAILED.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        if m.len() < 10_000 {
            m.insert(key, Instant::now());
        }
        None
    };
    // The asks it needs when every answer is whole; an answer cut by size takes another turn as it goes.
    if !mesh_raw_turns(txids.len().div_ceil(crate::explorer::RAW_TXS_MOST) as u32) {
        return None;
    }
    let until = Instant::now() + Duration::from_secs(MESH_RAW_SECS);
    let got = raw_txs_by(p, txids, until, |ids| crate::shares::ask_explorer(node, p, "", "explorer.raw_txs", &json!({"chain": p.key, "txids": ids, "local": true})).map(|(v, _)| v));
    match got {
        Ok(m) => Some(m),
        Err(true) => failed(),
        Err(false) => None,
    }
}

/// [`mesh_raw_txs`]'s asks (`ask`: one explorer.raw_txs, by txids): all of `txids` each checked, else Err(true) (a
/// failure worth remembering) or Err(false) (the shared allowance ran out).
fn raw_txs_by(p: &ChainParams, txids: &[arcade_chain::Hash256], until: Instant, mut ask: impl FnMut(Vec<String>) -> Result<Value, String>) -> Result<HashMap<arcade_chain::Hash256, arcade_chain::Tx>, bool> {
    let mut out = HashMap::new();
    let mut rest = txids;
    while !rest.is_empty() {
        if Instant::now() > until {
            return Err(true);
        }
        let part = &rest[..rest.len().min(crate::explorer::RAW_TXS_MOST)];
        let v = ask(part.iter().map(|t| t.to_hex()).collect()).map_err(|_| true)?;
        let txs = v["txs"].as_array().ok_or(true)?;
        // In the order asked: all of them, or (`more`, cut by size) at least one; never more than asked.
        if txs.is_empty() || txs.len() > part.len() || (txs.len() < part.len() && v["more"] != true) {
            return Err(true);
        }
        for (want, got) in part.iter().zip(txs) {
            out.insert(*want, raw_tx_checked(p, want, &got["hex"]).ok_or(true)?);
        }
        rest = &rest[txs.len()..];
        // A cut answer: the next ask of this part wasn't counted up front.
        if txs.len() < part.len() && !mesh_raw_turns(1) {
            return Err(false);
        }
    }
    Ok(out)
}

/// An inscription's (content type, bytes) read from its own transactions, which another arcade's
/// record `rec` names (ord::read_from_txs: the first must be the id's own, each piece must spend the
/// one before). A delegate's content when it has no body of its own. None when its transactions
/// can't be read here or aren't the inscription's.
fn checked(node: &Node, p: &'static ChainParams, id: &str, rec: &Value, depth: u32) -> Option<(String, Vec<u8>, Vouched)> {
    let txids: Vec<arcade_chain::Hash256> = rec["txs"].as_array()?.iter().filter_map(|t| arcade_chain::Hash256::from_hex(t.as_str()?).ok()).collect();
    let most = rebuild_most(p);
    if txids.is_empty() || txids.len() > REBUILD_PIECES || rec["size"].as_u64().is_some_and(|s| s > most) {
        return None;
    }
    let txs = txs_of(node, p, &txids)?;
    let got = ord::read_from_txs(p, id, &txids, &|h| txs.get(h).cloned()).ok()?;
    if got.body.len() as u64 > most {
        return None;
    }
    if got.body.is_empty() && depth < 4 {
        if let Some(dl) = got.delegate {
            return content_at(node, &dl, true, depth + 1);
        }
    }
    Some((got.ctype, got.body, Vouched::Chain))
}

/// What an Explorer preview carries whole: (content type, bytes). A cut text is not the inscription.
fn preview(r: &Value) -> Option<(String, Vec<u8>)> {
    let c = &r["content"];
    let ct = c["type"].as_str().unwrap_or("").to_string();
    match c["kind"].as_str()? {
        "image" => {
            let b64 = c["data"].as_str()?.split_once(";base64,")?.1;
            Some((ct, base64::engine::general_purpose::STANDARD.decode(b64).ok()?))
        }
        "text" | "html" => c["text"].as_str().filter(|t| Some(t.len() as u64) == c["size"].as_u64()).map(|t| (ct, t.as_bytes().to_vec())),
        _ => None,
    }
}

/// No transaction could be read here: the inscription as up to three independent arcades keeping its
/// chain describe it. A record one of them sends may still be checkable (another arcade's names the
/// right transactions); else their previews must agree: the bytes then carry how many sent them.
/// Arcades that disagree: nothing is served (an event says so, once).
fn compared(node: &Node, id: &str, answers: &[(&'static ChainParams, Value)], depth: u32) -> Option<(String, Vec<u8>, Vouched)> {
    for (p, first) in answers {
        let each = crate::vouch::ask_each(node, p, "ord", "explorer.inscription", &json!({"chain": p.key, "id": id}), 3, 6_000);
        if let Some(hit) = each.iter().find_map(|(r, _)| checked(node, p, id, r, depth)) {
            return Some(hit);
        }
        let said: Vec<(Option<(String, Vec<u8>)>, String)> = if each.is_empty() {
            // Nobody answered this round: the first answer alone (who sent it is all that is known of it).
            vec![(preview(first), first["_mesh"]["node"].as_str().unwrap_or("").to_string())]
        } else {
            each.iter().map(|(r, who)| (preview(r), who.clone())).collect()
        };
        let groups = crate::vouch::tally(&said);
        match groups.len() {
            0 => continue,
            1 => {
                let ((ct, body), who) = groups.into_iter().next()?;
                return Some((ct, body, Vouched::Holders(who.len())));
            }
            _ => {
                let names: Vec<String> = groups.iter().map(|g| g.1.iter().map(|w| crate::vouch::who(w)).collect::<Vec<_>>().join(", ")).collect();
                crate::vouch::alert_once(node, &format!("content:{id}"), "mesh", &format!(
                    "Arcades keeping {} sent different content for inscription {id} ({}): not shown until they agree or its transactions can be read here",
                    p.name, names.join(" / ")));
                return None;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A chain neither kept nor borrowed here has an inscription's transactions from another arcade (explorer.raw_txs):
    /// each is taken only when its bytes are the txid asked for, so which arcade sent it doesn't matter.
    #[test]
    fn a_transaction_from_another_arcade_is_taken_only_as_the_one_asked_for() {
        use crate::sitesvc::tests::setup;
        let t = setup();
        let raw = json!(hex::encode(&t.spend.raw));
        assert_eq!(raw_tx_checked(t.p, &t.spend.txid, &raw).map(|x| x.txid), Some(t.spend.txid));
        // Another transaction's bytes under this txid, or not a transaction at all: refused.
        assert!(raw_tx_checked(t.p, &t.cb1.txid, &raw).is_none());
        assert!(raw_tx_checked(t.p, &t.spend.txid, &json!("00ff")).is_none());
        assert!(raw_tx_checked(t.p, &t.spend.txid, &json!("not hex")).is_none());
        assert!(raw_tx_checked(t.p, &t.spend.txid, &Value::Null).is_none());
    }

    /// Rebuilds from the mesh share one allowance of asks, taken all or none (a 5 MB Doginal's ~55 asks fit; more than
    /// the whole allowance never does), and one inscription is looked up on the mesh by one caller at a time.
    #[test]
    fn mesh_rebuilds_are_bounded() {
        assert!(!mesh_raw_turns(MESH_RAW_ASKS + 1), "more than the whole allowance");
        assert!(5_000_000usize.div_ceil(1_430).div_ceil(crate::explorer::RAW_TXS_MOST) as u32 <= MESH_RAW_ASKS / 4);
        let id = format!("{}i9", "cd".repeat(32));
        let first = OneAtATime::take(&id);
        let (tx, rx) = std::sync::mpsc::channel();
        let id2 = id.clone();
        let h = std::thread::spawn(move || {
            let _second = OneAtATime::take(&id2);
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "waits while the first looks it up");
        drop(first);
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "goes on once it is done");
        h.join().unwrap();
    }

    /// Transactions from the mesh by explorer.raw_txs: an answer cut by size (`more`) is asked on from where it stopped;
    /// a short answer that doesn't say so, an empty one, one with more than asked, or another transaction's bytes fail.
    #[test]
    fn raw_txs_from_the_mesh_follow_cut_answers() {
        use crate::sitesvc::tests::setup;
        let t = setup();
        let ids = [t.spend.txid, t.cb1.txid];
        let hex_of = |h: &str| if h == t.spend.txid.to_hex() { hex::encode(&t.spend.raw) } else { hex::encode(&t.cb1.raw) };
        let later = Instant::now() + Duration::from_secs(5);
        let mut asked: Vec<usize> = Vec::new();
        let got = raw_txs_by(t.p, &ids, later, |ids| {
            asked.push(ids.len());
            Ok(json!({"txs": [{"txid": ids[0], "hex": hex_of(&ids[0])}], "more": ids.len() > 1}))
        })
        .unwrap();
        assert_eq!((got.len(), asked), (2, vec![2, 1]));
        let one = |v: Value| raw_txs_by(t.p, &ids, later, move |_| Ok(v.clone())).err();
        assert_eq!(one(json!({"txs": [{"hex": hex::encode(&t.spend.raw)}]})), Some(true), "short, without more");
        assert_eq!(one(json!({"txs": [], "more": true})), Some(true), "empty");
        assert_eq!(one(json!({"txs": [{"hex": hex::encode(&t.cb1.raw)}, {"hex": hex::encode(&t.spend.raw)}]})), Some(true), "swapped");
        let all = json!({"txs": [{"hex": hex::encode(&t.spend.raw)}, {"hex": hex::encode(&t.cb1.raw)}, {"hex": "00"}]});
        assert_eq!(one(all), Some(true), "more than asked");
        assert!(raw_txs_by(t.p, &ids, Instant::now() - Duration::from_secs(1), |_| unreachable!()).is_err(), "past its time");
    }

    /// A chain's own copy only, unless asked to read over the mesh (a coin chain not kept here): the library shelf and
    /// an arcade keeping the chain never ask the mesh for a deploy's blocks.
    #[test]
    fn deploy_blocks_come_from_the_mesh_only_when_asked() {
        use crate::sitesvc::tests::setup;
        let t = setup();
        let id = format!("{}i0", "ab".repeat(32));
        assert!(block_at(&t.node, t.p, &id, false).is_none());
        assert!(deploy_json_at(&t.node, t.p, &id, false).is_none());
    }

    /// A borrowed chain's inscription is read from its transactions for /content up to 4 MB, and on Dogecoin (and its
    /// testnet) up to the 5 MB an arcade inscribes there in about 3,500 transactions (issue #162).
    #[test]
    fn content_rebuilt_up_to_what_is_inscribed() {
        let by = |k| arcade_chain::params::by_key(k).unwrap();
        for k in ["doge", "dogetest"] {
            assert_eq!(rebuild_most(by(k)), crate::doginals::DOGE_MAX_BYTES as u64, "{k}");
        }
        for k in ["pep", "peptest", "dgb", "ltc"] {
            assert_eq!(rebuild_most(by(k)), REBUILD_MOST, "{k}");
        }
        // 5 MB in 240-byte pieces, six to a reveal: well within the pieces a record may name.
        let reveals = crate::doginals::DOGE_MAX_BYTES.div_ceil(arcade_wallet::ordwrite::PIECE).div_ceil(6);
        assert!(reveals < REBUILD_PIECES, "{reveals}");
    }

    /// Keep this site: a kept piece is what /content serves first; letting the site go (or keeping it again with other
    /// pieces) removes the files no kept site names.
    #[test]
    fn a_kept_site_serves_its_pieces_from_this_computer_and_lets_them_go() {
        let t = crate::sitesvc::tests::setup();
        let id = format!("{}i0", "ab".repeat(32));
        // A page none of whose pieces can be had: kept with nothing, the page left out (never served as the chain's).
        let r = keep_site(&t.node, &id, "x.doge", true).unwrap();
        assert_eq!((r["kept"].as_bool(), r["pieces"].as_u64()), (Some(true), Some(0)));
        assert_eq!(r["left_out"], json!([id.clone()]));
        // A piece kept on this computer is what /content serves first.
        let d = kept_dir(&t.node).join("pieces");
        std::fs::write(d.join(format!("{id}.bin")), b"<p>kept</p>").unwrap();
        std::fs::write(d.join(format!("{id}.type")), "text/html").unwrap();
        let (ct, b, v) = content(&t.node, &id, false).expect("served from the kept copy");
        assert_eq!((ct.as_str(), b.as_slice(), matches!(v, Vouched::Chain)), ("text/html", &b"<p>kept</p>"[..], true));
        assert_eq!(kept_index(&t.node)["sites"].as_array().unwrap().len(), 1);
        // Let go: the site leaves the list and its pieces go (none is another kept site's).
        let r = keep_site(&t.node, &id, "x.doge", false).unwrap();
        assert_eq!(r["kept"], false);
        assert!(kept_piece(&t.node, &id).is_none() && kept_index(&t.node)["sites"].as_array().unwrap().is_empty());
        assert!(kept_piece(&t.node, "../../etc/passwd").is_none(), "only inscription ids name a kept file");
        // A file no kept site names (an earlier keep's piece, a keep stopped half way) goes at the next keep.
        let stray = format!("{}i0", "cd".repeat(32));
        std::fs::write(d.join(format!("{stray}.bin")), b"old").unwrap();
        std::fs::write(d.join(format!("{stray}.type")), "text/plain").unwrap();
        keep_site(&t.node, &id, "x.doge", true).unwrap();
        assert!(kept_piece(&t.node, &stray).is_none(), "a piece no kept site names is removed");
        keep_site(&t.node, &id, "x.doge", false).unwrap();
    }

    /// Pieces: inscription ids found in any text (a deploy's JSON, an HTML page's /content/<id>), each once, in order;
    /// a longer hex run or a txid without `i<n>` is no id. A deploy v2 names its blocks and mounts by bare txids (as
    /// ARCADE does): those are read from its map and mount only, never from any hex run (its sha256 values).
    #[test]
    fn ids_are_found_in_records_and_pages() {
        let a = format!("{}i0", "ab".repeat(32));
        let b = format!("{}i12", "0c".repeat(32));
        let page = format!(r#"<img src="/content/{a}"><script src="/content/{b}"></script>{{"id":"{a}"}} {} f{}i3"#, "ee".repeat(32), "dd".repeat(32));
        assert_eq!(ids_in(page.as_bytes()), [a.clone(), b.clone()]);
        assert!(is_iid(&a) && is_iid(&b) && !is_iid(&"ab".repeat(32)) && !is_iid(&format!("{}i", "ab".repeat(32))));
        assert!(names_pieces("text/html;charset=utf-8") && names_pieces("application/json") && names_pieces("image/svg+xml"));
        assert!(!names_pieces("image/png") && !names_pieces("application/octet-stream"));
        // Bare txids are ARCADE's ids: read as <txid>i0; anything else isn't an id.
        let bare = "ab".repeat(32);
        assert_eq!(piece_id(&bare.to_uppercase()), Some(a.clone()));
        assert_eq!(piece_id(&b), Some(b.clone()));
        assert_eq!(piece_id("frog.arcade"), None);
        let deploy = format!(r#"{{"p":"deploy","v":2,"name":"x.arcade","map":{{"/index.html":"{bare}","/a.png":"{b}"}},"mount":{{"/lib":"{}"}},"sha256":{{"/index.html":"{}"}}}}"#, "0d".repeat(32), "ee".repeat(32));
        // (A map's paths in order: /a.png, then /index.html.)
        assert_eq!(named_by("application/json", deploy.as_bytes()), [b.clone(), a.clone(), format!("{}i0", "0d".repeat(32))]);
        assert!(deploy_ids(br#"{"p":"mesh","map":{"/":"abab"}}"#).is_empty(), "only a deploy v2 names bare ids");
    }

    /// explorer.pieces on an id nobody has: the root alone, missing; nothing below it is asked of anyone. part_of with
    /// no sites: an empty answer (its table built, here at once since the test node isn't the daemon's).
    #[test]
    fn pieces_and_part_of_stay_small() {
        let t = crate::sitesvc::tests::setup();
        let id = format!("{}i0", "9a".repeat(32));
        let p = pieces(&t.node, &id);
        assert_eq!(p["pieces"].as_array().unwrap().len(), 1);
        assert_eq!(p["pieces"][0]["missing"], true);
        assert_eq!((p["capped"].as_bool(), p["timed_out"].as_bool()), (Some(false), Some(false)));
        let r = browse(&t.node, "explorer.part_of", &json!({"id": "9a".repeat(32)})).unwrap();
        assert_eq!(r["id"], json!(id));
        assert!(r["sites"].as_array().is_some_and(|s| s.is_empty()), "{r}");
    }

    /// A dns site map is looked up by its own order: "/" itself first, and no hash or mount of a deploy's.
    #[test]
    fn a_dns_map_has_its_own_order() {
        let (a, b) = (format!("{}i0", "aa".repeat(32)), format!("{}i0", "bb".repeat(32)));
        let d = arcade_ledger::dnssites::map_of(&json!({"p": "dns", "op": "config", "name": "x.doge", "map": {"/": a, "/index.html": b, "/about.html": b}, "sha256": {"/": "00"}})).unwrap();
        let get = |path: &str| lookup(&[], &d, path).0;
        assert_eq!(get("/"), Some(Found { id: a.clone(), entry: "/".into(), sha256: None }));
        assert_eq!(get(""), Some(Found { id: a, entry: "/".into(), sha256: None }));
        assert_eq!(get("/about/"), Some(Found { id: b, entry: "/about.html".into(), sha256: None }));
        assert_eq!(get("/nope"), None);
    }

    /// Deploys by id, as deploy_lookup fetches a mounted one. Ids are 64 hex, as inscnames::norm keeps them.
    fn did(n: u8) -> String {
        hex::encode([n; 32])
    }

    fn lookup(deploys: &[(String, Value)], top: &Value, path: &str) -> (Option<Found>, Vec<String>) {
        let mut seen = vec![did(0)];
        let found = deploy_lookup(&|id| deploys.iter().find(|(d, _)| d == id).map(|(_, v)| v.clone()), top, path, &mut seen);
        (found, seen)
    }

    #[test]
    fn a_mount_holds_a_path_only_at_a_slash() {
        assert_eq!(under_mount("/a", "/a"), Some(""));
        assert_eq!(under_mount("/a/x.js", "/a"), Some("/x.js"));
        assert_eq!(under_mount("/a/x.js", "/a/"), Some("/x.js"));
        assert_eq!(under_mount("/abc", "/a"), None);
        assert_eq!(under_mount("/abc/x.js", "/a"), None);
        assert_eq!(under_mount("/x", "/"), Some("/x"));
        assert_eq!(under_mount("/b", "/a"), None);
        // Through a deploy: /a is another deploy; /abc is not under it.
        let sub = json!({"p": "deploy", "v": 2, "map": {"/index.html": "s-index", "/bc": "s-bc", "/x.js": "s-x"}});
        let top = json!({"p": "deploy", "v": 2, "map": {"/index.html": "t-index"}, "mount": {"/a": did(1)}});
        let deploys = [(did(1), sub)];
        assert_eq!(lookup(&deploys, &top, "/a/x.js").0.unwrap().id, "s-x");
        assert_eq!(lookup(&deploys, &top, "/a").0.unwrap().id, "s-index");
        assert_eq!(lookup(&deploys, &top, "/a/").0.unwrap().id, "s-index");
        assert_eq!(lookup(&deploys, &top, "/abc").0, None, "/abc was served as /a's /bc");
        assert_eq!(lookup(&deploys, &top, "/abc").1, [did(0)], "and /a's deploy isn't even read for it");
    }

    #[test]
    fn one_request_reads_four_deploys_at_most_and_none_twice() {
        // A chain of mounts 0 -> 1 -> 2 -> 3 -> 4, the file in the last: the fifth deploy is never read.
        let link = |n: u8| json!({"p": "deploy", "v": 2, "map": {}, "mount": {"/m": did(n)}});
        let last = json!({"p": "deploy", "v": 2, "map": {"/f": "deep"}});
        let deploys = [(did(1), link(2)), (did(2), link(3)), (did(3), link(4)), (did(4), last.clone())];
        let (found, seen) = lookup(&deploys, &link(1), "/m/m/m/m/f");
        assert_eq!(found, None);
        assert_eq!(seen, [did(0), did(1), did(2), did(3)]);
        // One mount shorter, it is found.
        let deploys = [(did(1), link(2)), (did(2), link(3)), (did(3), last)];
        assert_eq!(lookup(&deploys, &link(1), "/m/m/m/f").0.unwrap().id, "deep");
        // A deploy mounting itself, or its parent: no loop.
        let me = json!({"p": "deploy", "v": 2, "map": {}, "mount": {"/m": did(0)}});
        assert_eq!(lookup(&[(did(0), me.clone())], &me, "/m/m/x").0, None);
        let back = [(did(1), json!({"p": "deploy", "v": 2, "map": {}, "mount": {"/m": did(0), "/": did(1)}}))];
        assert_eq!(lookup(&back, &link(1), "/m/m/x"), (None, vec![did(0), did(1)]));
    }

    #[test]
    fn a_deploys_hash_is_checked_for_the_entry_found_whatever_path_was_asked() {
        let body = b"<h1>hi</h1>";
        let good = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(body));
        assert!(hash_matches(&good, body) && hash_matches(&good.to_uppercase(), body));
        assert!(!hash_matches(&good, b"<h1>changed</h1>") && !hash_matches("", body));
        let sub = json!({"p": "deploy", "v": 2, "map": {"/index.html": "s-index", "/lib.js": "s-lib"}, "sha256": {"/index.html": "aa", "/lib.js": "bb"}});
        let top = json!({"p": "deploy", "v": 2, "entry": "/home.html",
            "map": {"/home.html": "t-home", "/about.html": "t-about", "/docs/index.html": "t-docs", "/plain.txt": "t-plain"},
            "sha256": {"/home.html": "11", "/about.html": "22", "/docs/index.html": "33"},
            "mount": {"/kit": did(1)}});
        let deploys = [(did(1), sub)];
        let f = |path: &str| lookup(&deploys, &top, path).0.unwrap();
        // "/" and "" are the entry; an extensionless path and a folder are their .html and index.html: each with its
        // hash (all of these were served unchecked, the hash being looked up under the path asked).
        for (path, id, entry, sha) in [("/", "t-home", "/home.html", "11"), ("", "t-home", "/home.html", "11"), ("/home.html", "t-home", "/home.html", "11"),
            ("/about", "t-about", "/about.html", "22"), ("/docs", "t-docs", "/docs/index.html", "33"), ("/docs/", "t-docs", "/docs/index.html", "33")] {
            assert_eq!(f(path), Found { id: id.into(), entry: entry.into(), sha256: Some(sha.into()) }, "{path}");
        }
        // A mounted path: the hash its own deploy gives, under its own entry.
        assert_eq!(f("/kit/lib.js"), Found { id: "s-lib".into(), entry: "/lib.js".into(), sha256: Some("bb".into()) });
        assert_eq!(f("/kit"), Found { id: "s-index".into(), entry: "/index.html".into(), sha256: Some("aa".into()) });
        assert_eq!(f("/kit/"), Found { id: "s-index".into(), entry: "/index.html".into(), sha256: Some("aa".into()) });
        // No hash given: none checked.
        assert_eq!(f("/plain.txt").sha256, None);
        // The type follows the entry too: "/" is its HTML file, not unknown bytes.
        assert_eq!(served_type("", &f("/").entry), "text/html; charset=utf-8");
        assert_eq!(served_type("", &f("/kit/lib.js").entry), "text/javascript; charset=utf-8");
    }

    #[test]
    fn a_mirror_stays_inside_the_arcade() {
        let base = "/site/arctest/arcade.arcade";
        let page = r#"<a href="/docs/">d</a><img src='/img/a.png'><link href="https://arcade-nodes.com/s.css"><script src="//cdn.x/y.js"></script><a href="https://other.org/">o</a><style>b{background:url(/img/b.png)}</style><a href="rel.html">r</a>"#;
        let out = mirror_rewrite(page, "https://arcade-nodes.com", base);
        assert_eq!(out, r#"<a href="/site/arctest/arcade.arcade/docs/">d</a><img src='/site/arctest/arcade.arcade/img/a.png'><link href="/site/arctest/arcade.arcade/s.css"><script src="//cdn.x/y.js"></script><a href="https://other.org/">o</a><style>b{background:url(/site/arctest/arcade.arcade/img/b.png)}</style><a href="rel.html">r</a>"#);
        assert_eq!(mirror_type("text/html; charset=UTF-8", "/"), Some("text/html; charset=utf-8"));
        assert_eq!(mirror_type("application/octet-stream", "/f.woff2"), Some("font/woff2"));
        assert_eq!(mirror_type("application/x-msdownload", "/x.exe"), None);
        assert_eq!(sites::mirror_url("https://arcade-nodes.com/"), Some("https://arcade-nodes.com/".into()));
        for bad in ["http://arcade-nodes.com/", "https://u@h.com/", "https://h.com/?a=1", "https:///x", "javascript:alert(1)"] {
            assert_eq!(sites::mirror_url(bad), None, "{bad}");
        }
    }

    /// explorer.browse is public: a name's answer per chain is kept a minute, so asking again starts no thread and
    /// no mesh question; a chain that failed is asked again sooner; who answered stays told.
    #[test]
    fn a_names_answers_are_kept_a_minute() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let nets: Vec<&'static ChainParams> = ALL_CHAINS.iter().copied().take(3).collect();
        let asked = AtomicUsize::new(0);
        let from = json!({"node": "ab12", "tag": "lender"});
        let ask = |p: &'static ChainParams| {
            asked.fetch_add(1, Ordering::SeqCst);
            if p.chain_no == nets[2].chain_no {
                return Err("nobody answers".to_string());
            }
            Ok(json!({"name": "kept-test.pepe", "claim": "c", "holder": p.key, "page": null, "_mesh": if p.chain_no == nets[1].chain_no { from.clone() } else { Value::Null }}))
        };
        let first = ask_sites_with(&nets, "kept-test.pepe", ask);
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        assert_eq!(first.iter().map(|(p, _)| p.chain_no).collect::<Vec<_>>(), nets.iter().map(|p| p.chain_no).collect::<Vec<_>>(), "in the order asked");
        let again = ask_sites_with(&nets, "kept-test.pepe", ask);
        assert_eq!(asked.load(Ordering::SeqCst), 3, "all three from the answers kept (the failure too, a few seconds)");
        assert_eq!(again[0].1, first[0].1);
        assert!(again[2].1.is_err());
        assert_eq!(looked_up_by(again[0].1.as_ref().unwrap()), Value::Null);
        assert_eq!(looked_up_by(again[1].1.as_ref().unwrap()), from, "another arcade's word stays marked from the kept answer");
        // Another name is another question; a failure past its few seconds is asked again, the answers not.
        ask_sites_with(&nets[..1], "kept-test2.pepe", ask);
        assert_eq!(asked.load(Ordering::SeqCst), 4);
        let old = Instant::now().checked_sub(std::time::Duration::from_secs(SITE_ERR_KEEP + 1)).unwrap();
        for (_, v) in SITE_KEPT.lock().unwrap().as_mut().unwrap().iter_mut().filter(|(k, _)| k.1 == "kept-test.pepe") {
            v.0 = old;
        }
        ask_sites_with(&nets, "kept-test.pepe", ask);
        assert_eq!(asked.load(Ordering::SeqCst), 5);
        // Never more than SITE_KEEP_MOST kept.
        for i in 0..SITE_KEEP_MOST + 50 {
            ask_sites_with(&nets[..1], &format!("kept-many-{i}.pepe"), ask);
        }
        assert!(SITE_KEPT.lock().unwrap().as_ref().unwrap().len() <= SITE_KEEP_MOST);
    }

    /// Every kind of page the Browser frames says where to load it from: a text page too (review of PR 102: it had no
    /// url, and the tab loaded ".../undefined"). A door has none: it opens an app window, never the frame.
    #[test]
    fn every_framed_page_has_a_url() {
        let p = ALL_CHAINS[0];
        let id = format!("{}i0", "ab".repeat(32));
        let t = "1d2b7c4ed3a0ec423aef184706ce9ec05214e7c37db6eb9368a75c9cba47efaa";
        let said = |page: sites::Page, path: &str| {
            let mut out = json!({});
            describe(&mut out, &page, p, "yours.pepe", path);
            out
        };
        let at = |path: &str| json!(format!("/site/{}/yours.pepe{path}", p.net));
        let text = said(sites::Page::Text("# Hi".into()), "/about");
        assert_eq!((text["kind"].as_str(), &text["url"], text["body"].as_str()), (Some("text"), &at("/about"), Some("# Hi")));
        assert_eq!(said(sites::Page::Text("x".into()), "/")["url"], at("/"));
        assert_eq!(said(sites::Page::Html("<p>".into()), "/")["url"], at("/"));
        assert_eq!(said(sites::Page::Id(id.clone()), "/a")["url"], at("/a"));
        assert_eq!(said(sites::Page::Mirror { url: "https://example.org/".into(), id: None }, "/")["url"], at("/"));
        let door = said(sites::Page::App { chain: "peptest".into(), txid: t.into(), id: Some(id) }, "/");
        assert!(door["url"].is_null() && door["app"]["txid"] == t);
    }

    /// A page path through "." or ".." is refused before anything is looked up, written out or percent-encoded again.
    #[test]
    fn a_path_through_dots_is_refused() {
        let t = crate::sitesvc::tests::setup();
        for bad in ["yours.pepe/..", "yours.pepe/a/../b", "yours.pepe/./a", "yours.pepe/%2e%2e/x", "yours.pepe/a/%2E%2e", "yours.pepe/%2e"] {
            let (code, out, page) = any_site(&t.node, bad, "");
            assert_eq!(code, 400, "{bad}: {out}");
            assert!(page.is_none() && out["detail"].as_str().unwrap().contains(". or .."), "{bad}: {out}");
        }
    }

    /// A live mirror is fetched from public addresses only, and only once the user said so for its host.
    #[test]
    fn a_mirror_is_public_and_asked_for() {
        let at = |s: &str| -> std::net::SocketAddr { s.parse().unwrap() };
        assert!(public_only("example.org:443", vec![at("93.184.216.34:443"), at("[2606:2800:220:1::1]:443")]).is_ok());
        for private in ["127.0.0.1:443", "192.168.1.1:443", "10.1.2.3:8443", "169.254.169.254:443", "100.64.0.9:443", "[::1]:443", "[fd00::1]:443", "[fe80::1]:443", "[::ffff:10.0.0.1]:443"] {
            let e = public_only("rebind.example:443", vec![at(private)]).unwrap_err();
            assert!(e.to_string().contains("not an address on the public internet"), "{private}: {e}");
            // One private address among public ones is enough to refuse (a name answering both ways).
            assert!(public_only("rebind.example:443", vec![at("93.184.216.34:443"), at(private)]).is_err(), "{private}");
        }
        assert!(public_only("nothing.example:443", vec![]).is_err());
        // Names of this computer resolve, and are refused once resolved.
        assert!(mirror_resolve("localhost:443").is_err());
        assert!(mirror_resolve("127.0.0.1:8420").is_err());
        // A URL that got past the record's own check some other way is still never fetched.
        assert!(mirror_fetch("https://127.0.0.1:1/", "/", "/site/x/y").is_none());
        assert!(mirror_up("https://127.0.0.1:1/"), "refused, not marked down: nothing was asked of it");

        // Not live until the user says so for that host; then for a while, its other pages too; other hosts not.
        let url = "https://asked-for.example/site/";
        assert!(!mirror_allowed(url));
        mirror_allow(url);
        assert!(mirror_allowed(url) && mirror_allowed("https://ASKED-FOR.example/other/page"));
        assert!(!mirror_allowed("https://not-asked-for.example/"));
        let mut out = json!({});
        describe(&mut out, &sites::Page::Mirror { url: "https://not-asked-for.example/".into(), id: None }, ALL_CHAINS[0], "yours.pepe", "/");
        assert_eq!(out["mirror"]["allowed"], false);
        MIRROR_OK.lock().unwrap().as_mut().unwrap().insert(mirror_host(url), Instant::now().checked_sub(std::time::Duration::from_secs(MIRROR_OK_SECS + 1)).unwrap());
        assert!(!mirror_allowed(url), "the say-so runs out");
    }

    /// A gzipped blob item undoes to at most its cap: more is an error, never read whole.
    #[test]
    fn a_gzipped_item_undoes_to_at_most_its_cap() {
        use std::io::Write;
        let gz = |bytes: &[u8]| {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(bytes).unwrap();
            e.finish().unwrap()
        };
        let small = gz(&[7u8; 1000]);
        assert_eq!(gunzip_capped(&small, 1000), Some(vec![7u8; 1000]));
        assert_eq!(gunzip_capped(&small, 999), None, "one byte over");
        assert_eq!(gunzip_capped(b"not gzip", 1000), None);
        // 80 MiB of zeros is well under 1 MiB gzipped: refused at the 64 MiB every item is held to.
        let bomb = gz(&vec![0u8; 80 << 20]);
        assert!(bomb.len() < 1 << 20, "{}", bomb.len());
        assert_eq!(gunzip_capped(&bomb, GUNZIP_MOST), None);
    }

    #[test]
    fn an_app_page_is_a_door() {
        let t = "1d2b7c4ed3a0ec423aef184706ce9ec05214e7c37db6eb9368a75c9cba47efaa";
        let p = sites::Page::from_json(&json!({"app": {"chain": "peptest", "txid": t}})).unwrap();
        assert_eq!(p.kind(), "app");
        assert!(matches!(sites::Page::from_json(&json!({"app": {"chain": "peptest", "txid": t}, "id": format!("{t}i0")})), Some(sites::Page::App { id: Some(_), .. })));
    }

    #[test]
    fn close_names() {
        // Values from Python: difflib.SequenceMatcher(None, a, b).ratio().
        assert!((ratio("me-seeks.mesh", "mee-seeks.mesh") - 0.9629629629629629).abs() < 1e-12);
        assert!((ratio("ribbit.pepe", "rabbit.pepe") - 0.9090909090909091).abs() < 1e-12);
        assert!((ratio("abcd", "bcde") - 0.75).abs() < 1e-12);
        assert_eq!(ratio("abc", "xyz"), 0.0);
        let known: Vec<String> = ["apple.mesh", "ape.mesh", "apply.mesh", "maple.mesh", "zebra.pepe"].iter().map(|s| s.to_string()).collect();
        assert_eq!(close_matches("appel.mesh", &known, 3, 0.75), vec!["apply.mesh", "apple.mesh", "ape.mesh"]);
        assert!(close_matches("nothing.like", &known, 3, 0.75).is_empty());
    }

    #[test]
    fn mesh_content_is_marked_by_who_vouches() {
        use crate::vouch::Level;
        assert_eq!(Vouched::Chain.level(), Level::Green);
        assert_eq!(Vouched::Holders(2).level(), Level::Green);
        assert_eq!(Vouched::Holders(1).level(), Level::Yellow);
        // A preview is taken only whole; its type is the sender's, so it never counts as the chain's.
        let whole = json!({"content": {"kind": "text", "type": "text/plain", "text": "hi", "size": 2}});
        assert_eq!(preview(&whole), Some(("text/plain".to_string(), b"hi".to_vec())));
        assert_eq!(preview(&json!({"content": {"kind": "text", "type": "text/plain", "text": "hi", "size": 900}})), None);
        let pic = json!({"content": {"kind": "image", "type": "image/png", "data": "data:image/png;base64,UE5HIQ=="}});
        assert_eq!(preview(&pic), Some(("image/png".to_string(), b"PNG!".to_vec())));
        assert_eq!(preview(&json!({"content": {"kind": "other"}})), None);
        // Two arcades sending different bytes for one id are two groups: nothing is served.
        let said = vec![(preview(&whole), "n1".to_string()), (preview(&pic), "n2".to_string()), (preview(&whole), "n3".to_string())];
        let g = crate::vouch::tally(&said);
        assert_eq!((g.len(), g[0].1.len()), (2, 2));
    }

    #[test]
    fn drawn() {
        let id = format!("{}i0", "ab".repeat(32));
        let text = format!("# Hi <you>\n=> /about About us\n=> mesh://other.mesh\n![A \"cat\"]({id})\n* one\n> said\n```\n<b>\n```\nplain  ");
        let html = draw(&text, "yours.mesh", "/site/main/");
        assert_eq!(html, format!("<h1>Hi &lt;you&gt;</h1>\n<p class=\"l\"><a href=\"/site/main/yours.mesh/about\">About us</a></p>\n<p class=\"l\"><a href=\"/site/main/other.mesh\">mesh://other.mesh</a></p>\n<p class=\"pic\"><img src=\"/content/{id}\" alt=\"A &quot;cat&quot;\" style=\"max-width:100%;image-rendering:pixelated\"></p>\n<p class=\"li\">&bull; one</p>\n<blockquote>said</blockquote>\n<pre>\n&lt;b&gt;\n</pre>\n<p>plain</p>"));
        assert_eq!(quote("yours.mesh/a b"), "yours.mesh/a%20b");
    }
}
