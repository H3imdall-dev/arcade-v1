//! The operator's own Core on this computer as the chain's block source (docs/CORE-BACKED.md, part 1).
//!
//! Someone who already runs a coin's Core needn't download the chain again: the arcade connects to that Core as a P2P
//! peer on this computer (127.0.0.1 and its P2P port, the conf file's `port=` if it has one) and takes its headers
//! and blocks from it, with the Core still running. No RPC password and no Core upgrade: every Core speaks P2P.
//! Everything that comes from it is checked exactly as from any peer (proof of work incl. AuxPoW, merkle roots,
//! the chain's rules), so a Core that is wrong can't make this arcade take a bad block.
//!
//! Kept per chain in arcade.mdbx META `chains_local_core`: {net: {addr, only, dir?, since}}.
//! - `only` (the default when the Core is running at install): the Core is the chain's ONLY coin peer and no arcade
//!   on the mesh is asked for its blocks, so nothing is downloaded from the internet. Transactions this arcade
//!   sends go through that Core too (it relays them on). If the Core stops, the chain waits for it and says so.
//!   (One exception: a block body lost here that the Core can't send either is asked from arcades, crate::shares.)
//! - not `only` (after a one-time read of a stopped Core's folder): the Core comes first while it keeps up, and
//!   the usual peers and arcades come after it. One that stalls, or is far behind, rests as any peer does.
//!
//! A Core is taken only once it has shown that it can serve the chain ([`probe`]): it keeps every block, it sends this
//! chain's first block, and it answers with headers. Forgotten when the chain is removed or added again.
//!
//! Read in place on every peer search (a small META read). A change also makes the chain thread let its source go and
//! search again ([`changed`]).

use crate::node::Node;
use arcade_chain::params::ChainParams;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

const KEY: &[u8] = b"chains_local_core";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Local {
    /// ip:port of the Core's P2P listener.
    pub addr: String,
    /// Its blocks only: no other coin peer, no arcade on the mesh.
    #[serde(default)]
    pub only: bool,
    /// The Core's data folder, when it was given (its conf gave the port). Shown to the operator only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default)]
    pub since: u64,
}

fn all(node: &Node) -> BTreeMap<String, Local> {
    node.app.store.read(|r| r.get(arcade_app::META, KEY)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

/// The Core set for a chain, by its mesh name (`net`) or key.
pub fn get(node: &Node, net: &str) -> Option<Local> {
    let net = arcade_chain::params::by_key(net).map(|p| p.net).unwrap_or(net);
    all(node).remove(net)
}

/// Whether the chain takes blocks from its local Core only.
pub fn only(node: &Node, net: &str) -> bool {
    get(node, net).is_some_and(|l| l.only)
}

/// Sets (Some) or clears (None) the chain's local Core; the chain thread then searches its sources again.
pub fn set(node: &Node, p: &ChainParams, l: Option<Local>) {
    let mut m = all(node);
    if m.get(p.net) == l.as_ref() {
        return;
    }
    match l {
        Some(l) => m.insert(p.net.to_string(), l),
        None => m.remove(p.net),
    };
    let _ = node.app.store.write(|w| w.put(arcade_app::META, KEY, &serde_json::to_vec(&m).unwrap()));
    node.core_turns.lock().unwrap().entry(p.net.to_string()).or_default().set += 1;
}

/// How often a chain's local Core was set or cleared since the start, and which of those its sources were chosen with.
#[derive(Default)]
pub struct Turns {
    set: u64,
    taken: Option<u64>,
}

/// The chain is choosing its sources now: call it before reading the setting, then ask [`changed`] with what it gives.
pub fn taken(node: &Node, net: &str) -> u64 {
    let mut all = node.core_turns.lock().unwrap();
    let t = all.entry(net.to_string()).or_default();
    t.taken = Some(t.set);
    t.set
}

/// Whether the setting changed since the chain chose its sources ([`taken`]): it lets them go and chooses again.
pub fn changed(node: &Node, net: &str, seen: u64) -> bool {
    node.core_turns.lock().unwrap().get(net).is_some_and(|t| t.set != seen)
}

/// Whether the chain's sources now are those the setting asks for.
fn in_force(node: &Node, net: &str) -> bool {
    node.core_turns.lock().unwrap().get(net).is_some_and(|t| t.taken == Some(t.set)) && crate::peerbook::forced(net).is_empty()
}

/// Waits `secs`, less when the setting changes or `stop` says so.
pub fn wait(node: &Node, net: &str, seen: u64, secs: u64, stop: &dyn Fn() -> bool) {
    let t = std::time::Instant::now();
    while t.elapsed() < Duration::from_secs(secs) && !changed(node, net, seen) && !stop() {
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The chain's local Core, when `peer` is it.
pub fn is_peer(node: &Node, net: &str, peer: &SocketAddr) -> Option<Local> {
    get(node, net).filter(|l| l.addr == peer.to_string())
}

/// The chain's state while its only source, the local Core, doesn't answer.
pub fn no_answer(p: &ChainParams, l: &Local) -> String {
    format!(
        "waiting for your {} Core at {}: it doesn't answer. Start it, or use the network too: arcade chains.local_core key={} only=false (off=true forgets this Core)",
        p.name, l.addr, p.key
    )
}

/// The chain's state while its only source, the local Core, is far behind this arcade.
pub fn catching_up(p: &ChainParams, l: &Local, theirs: u64, ours: u64) -> String {
    format!("waiting for your {} Core at {} to catch up: it is at {theirs}, {} blocks behind this arcade", p.name, l.addr, ours.saturating_sub(theirs))
}

/// Seconds before a local Core that is the only source and far behind is asked again.
pub const CATCH_UP_WAIT: u64 = 25;

/// Coin peers with the local Core in its place: alone when `only` (whatever its rests in the address book: there is
/// nobody else to ask), else first while it is `fit` (not resting, no stall since it last sent blocks), else where the
/// address book has it.
pub fn order(local: Option<&Local>, fit: bool, mut rest: Vec<String>) -> Vec<String> {
    match local {
        Some(l) if l.only => vec![l.addr.clone()],
        Some(l) if fit => {
            rest.retain(|a| a != &l.addr);
            rest.insert(0, l.addr.clone());
            rest
        }
        _ => rest,
    }
}

/// `addr` (host:port) as ip:port when it is this computer or its private network, else an error: a local Core is one
/// of the operator's own.
pub fn near(addr: &str) -> Result<String, String> {
    use std::net::ToSocketAddrs;
    let all: Vec<SocketAddr> = addr.to_socket_addrs().map_err(|e| format!("{addr}: {e} (host:port of your Core's P2P listener)"))?.collect();
    let sa = all.iter().find(|a| a.is_ipv4()).or(all.first()).ok_or_else(|| format!("{addr}: no such host"))?;
    let v4 = |a: &std::net::Ipv4Addr| a.is_loopback() || a.is_private();
    let own = match sa.ip() {
        IpAddr::V4(a) => v4(&a),
        IpAddr::V6(a) => a.is_loopback() || (a.segments()[0] & 0xfe00) == 0xfc00 || a.to_ipv4_mapped().is_some_and(|m| v4(&m)),
    };
    if !own {
        return Err(format!("{addr} is not on this computer or its private network: a local Core is one you run yourself (127.0.0.1, or an address like 192.168.1.5)"));
    }
    Ok(sa.to_string())
}

/// The conf files read for the Core in `dir`: the coin's own (dogecoin.conf; or named as the folder is, ~/.bells and
/// bells.conf) when there is one, else every .conf there in name order.
fn conf_files(p: &ChainParams, dir: &Path) -> Vec<PathBuf> {
    let coin = p.name.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or("").trim_start_matches('.').to_ascii_lowercase();
    if let Some(own) = [coin, folder].iter().map(|n| dir.join(format!("{n}.conf"))).find(|f| f.is_file()) {
        return vec![own];
    }
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|f| f.is_file() && f.extension().is_some_and(|x| x == "conf")).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Where the Core in `dir` takes P2P connections: its conf file's `bind=` and `port=`, else 127.0.0.1 and the chain's
/// P2P port. A test network's folder (testnet3 …) is inside the Core's own folder, where its conf file is, and takes
/// that conf's section for it too. A conf with `listen=0` takes none: an error saying so.
pub fn addr_from_dir(p: &ChainParams, dir: &Path) -> Result<String, String> {
    let name = dir.file_name().and_then(|n| n.to_str()).map(|n| n.to_ascii_lowercase()).unwrap_or_default();
    // (Litecoin's testnet4 folder is its `[test]` network; Bitcoin's has a section of its own.)
    let (sections, inside): (&[&str], bool) = match name.as_str() {
        "testnet4" => (&["testnet4", "test"], true),
        n if n.starts_with("testnet") => (&["test"], true),
        "regtest" => (&["regtest"], true),
        "signet" => (&["signet"], true),
        _ => (&["main"], false),
    };
    let mut files = conf_files(p, dir);
    if let Some(up) = dir.parent().filter(|_| inside) {
        files.extend(conf_files(p, up));
    }
    let mut c = ConfAddr::default();
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        c = c.or(conf_addr(&text, sections));
        if c.listen == Some(false) {
            return Err(format!(
                "your Core takes no connections ({}: listen=0): set listen=1 and restart it, or give its address with chains.local_core addr",
                f.display()
            ));
        }
    }
    let (host, port) = c.bind.unwrap_or_default();
    Ok(format!("{}:{}", host.as_deref().unwrap_or("127.0.0.1"), port.or(c.port).unwrap_or(p.p2p_port)))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ConfAddr {
    listen: Option<bool>,
    /// The address (None: every interface, so this computer's own) and its port, when it names one.
    bind: Option<(Option<String>, Option<u16>)>,
    port: Option<u16>,
}

impl ConfAddr {
    /// These values, and `other`'s where there is none.
    fn or(self, other: ConfAddr) -> ConfAddr {
        ConfAddr { listen: self.listen.or(other.listen), bind: self.bind.or(other.bind), port: self.port.or(other.port) }
    }
}

/// `listen`, `bind` (a wildcard means this computer) and `port` from a Core conf file: the values of the network's own
/// `sections` (`[main]`, `[test]` …) before those of its top part (before any section). Within a part the first value
/// counts, as in Core. Comments and blank lines skipped; a `bind` for Tor's connections (`=onion`) is another listener.
fn conf_addr(text: &str, sections: &[&str]) -> ConfAddr {
    let mut top = ConfAddr::default();
    let mut own: Vec<ConfAddr> = sections.iter().map(|_| ConfAddr::default()).collect();
    // The part being read: the top one, one of `sections`, or another network's (skipped).
    let mut part = Some(None);
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            part = sections.iter().position(|s| *s == name.trim()).map(Some);
            continue;
        }
        let c = match part {
            None => continue,
            Some(None) => &mut top,
            Some(Some(i)) => &mut own[i],
        };
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "listen" if c.listen.is_none() => c.listen = Some(v != "0"),
            "port" if c.port.is_none() => c.port = v.parse().ok(),
            "bind" if c.bind.is_none() && !v.ends_with("=onion") => {
                // bind=ip[:port]; 0.0.0.0 / :: / empty = every interface, so 127.0.0.1.
                let (h, port) = match v.rsplit_once(':') {
                    Some((h, p)) if !h.contains(':') || h.ends_with(']') => (h, p.parse().ok()),
                    _ => (v, None),
                };
                let host = match h.trim_matches(|c| c == '[' || c == ']') {
                    "" | "0.0.0.0" | "::" => None,
                    h if h.contains(':') => Some(format!("[{h}]")),
                    h => Some(h.to_string()),
                };
                c.bind = Some((host, port));
            }
            _ => {}
        }
    }
    own.into_iter().chain([top]).fold(ConfAddr::default(), ConfAddr::or)
}

/// Core's service bit for a node that keeps every block (a pruned one doesn't set it).
const NODE_NETWORK: u64 = 1;

/// Has the Core at `addr` show that the chain can be taken from it: a handshake, every block kept, this chain's first
/// block (several coins share one network magic, so the handshake alone doesn't tell them apart) and the headers after
/// it (a Core still in its first sync gives none). What it says of itself: {addr, agent, height}, else why it can't serve.
pub fn probe(p: &ChainParams, addr: &str) -> Result<Value, String> {
    let addr = near(addr)?;
    let mut peer = arcade_chain::p2p::Peer::connect_with(p, &addr, Duration::from_secs(8), false)
        .map_err(|e| format!("no {} node answers at {addr} ({e}): is your Core running, and does it take connections there?", p.name))?;
    if peer.version.services & NODE_NETWORK == 0 {
        return Err(format!("the Core at {addr} doesn't keep every block (it is pruned), so {} can't be taken from it", p.name));
    }
    let _ = peer.set_read_timeout(Duration::from_secs(if cfg!(test) { 2 } else { 12 }));
    let first = p.genesis_hash();
    peer.get_blocks(&[first])
        .map_err(|e| format!("the Core at {addr} doesn't send {}'s first block ({e}): is it another coin's, or pruned?", p.name))?;
    let wait = |why: String| format!("the Core at {addr} gives no {} headers yet ({why}): it is probably still in its first sync; try again once it has caught up", p.name);
    let headers = peer.get_headers(&[first]).map_err(|e| wait(e.to_string()))?;
    match headers.first() {
        None => return Err(wait("it answered with none".into())),
        Some(h) if h.header.prev != first => return Err(format!("the Core at {addr} answers with the headers of another chain, not {}'s", p.name)),
        _ => {}
    }
    // A network with this one's genesis and magic too (Bitcoin Cash chipnet and testnet4): past their split the Core
    // must have this chain's block there.
    if let Some((at, pin)) = p.fork_pin().filter(|(at, _)| peer.version.start_height > *at as i32) {
        let after = peer.get_headers(&[pin]).map_err(|e| wait(e.to_string()))?;
        if after.first().is_some_and(|h| h.header.prev != pin) {
            return Err(format!("the Core at {addr} is on another network with {}'s genesis: it doesn't have its block {at}", p.name));
        }
    }
    Ok(json!({"addr": addr, "agent": peer.version.user_agent, "height": peer.version.start_height.max(0)}))
}

/// [`probe`] for the running Core whose data folder is `dir`: at the address its conf gives, else on this computer at
/// the chain's usual port.
pub fn find(p: &ChainParams, dir: &Path) -> Result<Value, String> {
    if crate::localcopy::pruned_flag(dir) {
        return Err(format!("it is pruned: it no longer has every block, so {} can't be taken from it", p.name));
    }
    let (told, usual) = (addr_from_dir(p, dir)?, format!("127.0.0.1:{}", p.p2p_port));
    probe(p, &told).or_else(|e| if told == usual { Err(e) } else { probe(p, &usual).map_err(|_| e) })
}

/// What chains.status shows: the Core set for the chain, or null. Anyone may read it, so its folder isn't in it.
pub fn status(node: &Node, p: &ChainParams) -> Value {
    let Some(l) = get(node, p.net) else { return Value::Null };
    let now = in_force(node, p.net);
    let about = match (l.only, now) {
        (true, true) => format!("blocks from your {} Core at {} only: nothing downloaded from the internet", p.name, l.addr),
        (true, false) => format!("your {} Core at {} only, from the next connection", p.name, l.addr),
        (false, _) => format!("your {} Core at {} first while it keeps up, then the usual peers", p.name, l.addr),
    };
    json!({"addr": l.addr, "only": l.only, "since": l.since, "in_force": now, "about": about})
}

/// chains.local_core: set the chain's local Core (addr, or dir to read its conf; it must show it can serve first), or
/// clear it (off). `only` defaults to true: the reason to set one is not to download the chain again. `only: false`
/// alone on a Core already set changes just that, and works while the Core is off.
pub fn command(node: &Node, req: &Value) -> Result<Value, String> {
    let key = req["key"].as_str().ok_or("key: the chain")?;
    let p = arcade_chain::params::by_key(key).ok_or_else(|| format!("unknown chain {key}"))?;
    if req["off"] == true {
        set(node, p, None);
        let _ = node.app.event("chains", &format!("{}: no longer taken from a Core on this computer", p.name));
        return Ok(json!({"chain": p.key, "local_core": null}));
    }
    let p = node.chain_params(p.key).ok_or_else(|| format!("{} isn't installed here; give your Core's folder when you add it (chains.add core_dir)", p.name))?;
    let text = |k: &str| req[k].as_str().map(str::trim).filter(|v| !v.is_empty());
    let only = req["only"].as_bool().unwrap_or(true);
    let dir = text("dir").map(crate::localcopy::normalize);
    let stored = get(node, p.net).filter(|_| text("addr").is_none() && dir.is_none());
    let (l, seen) = match stored {
        Some(l) if !only => (Local { only, ..l }, Value::Null),
        Some(l) => {
            let seen = probe(p, &l.addr)?;
            (Local { only, ..l }, seen)
        }
        None => {
            let seen = match (text("addr"), &dir) {
                (Some(a), _) => probe(p, a)?,
                (None, Some(d)) => find(p, d)?,
                (None, None) => probe(p, &format!("127.0.0.1:{}", p.p2p_port))?,
            };
            let addr = seen["addr"].as_str().unwrap_or("").to_string();
            (Local { addr, only, dir: dir.map(|d| d.display().to_string()), since: arcade_app::now() }, seen)
        }
    };
    let folder = l.dir.clone();
    set(node, p, Some(l));
    let st = status(node, p);
    let _ = node.app.event("chains", &format!("{}: {}", p.name, st["about"].as_str().unwrap_or("")));
    Ok(json!({"chain": p.key, "local_core": st, "dir": folder, "core": seen}))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use arcade_chain::p2p::{encode_message, read_message, version_payload};
    use arcade_chain::{Hash256, Header};
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn l(addr: &str, only: bool) -> Local {
        Local { addr: addr.into(), only, dir: None, since: 0 }
    }

    /// A Core of chain `p` on this computer for a test: what it says and holds.
    pub(crate) struct FakeCore {
        pub(crate) services: u64,
        pub(crate) height: i32,
        /// Block bytes it sends when asked; others get no answer.
        pub(crate) blocks: Vec<(Hash256, Vec<u8>)>,
        /// Its answer to getheaders; None: no answer (its first sync).
        pub(crate) headers: Option<Vec<Header>>,
    }

    impl FakeCore {
        /// Runs it: its address, and how often it was dialed.
        pub(crate) fn run(self, p: &'static ChainParams) -> (String, Arc<AtomicUsize>) {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap().to_string();
            let (core, dials) = (Arc::new(self), Arc::new(AtomicUsize::new(0)));
            let n = dials.clone();
            std::thread::spawn(move || {
                for s in l.incoming().flatten() {
                    n.fetch_add(1, Ordering::SeqCst);
                    let core = core.clone();
                    std::thread::spawn(move || core.talk(p, s));
                }
            });
            (addr, dials)
        }

        fn talk(&self, p: &ChainParams, mut s: std::net::TcpStream) {
            while let Ok(m) = read_message(&mut s, p.magic) {
                match m.command.as_str() {
                    "version" => {
                        let mut v = version_payload(p, None, self.height, false);
                        v[4..12].copy_from_slice(&self.services.to_le_bytes());
                        let _ = s.write_all(&encode_message(p.magic, "version", &v));
                        let _ = s.write_all(&encode_message(p.magic, "verack", &[]));
                    }
                    "getdata" => {
                        for item in m.payload[1..].chunks(36) {
                            if let Some((_, raw)) = self.blocks.iter().find(|(h, _)| h.0[..] == item[4..]) {
                                let _ = s.write_all(&encode_message(p.magic, "block", raw));
                            }
                        }
                    }
                    "getheaders" => {
                        if let Some(hs) = &self.headers {
                            let mut v = vec![hs.len() as u8];
                            for h in hs {
                                v.extend_from_slice(&h.encode());
                                v.push(0);
                            }
                            let _ = s.write_all(&encode_message(p.magic, "headers", &v));
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// A header right after `prev`.
    pub(crate) fn header_after(prev: Hash256) -> Header {
        Header { version: 1, prev, merkle_root: Hash256([7; 32]), time: 1_700_000_000, bits: 0x207fffff, nonce: 0 }
    }

    /// A Core that holds the test arcade's own chain (sitesvc's: three blocks), and can serve it.
    pub(crate) fn core_of(node: &Node, p: &ChainParams) -> FakeCore {
        let c = p.chain_no;
        let ids: Vec<Hash256> = (0..3).map(|h| node.chain.hash_at(c, h).unwrap().unwrap()).collect();
        FakeCore {
            services: NODE_NETWORK,
            height: 2,
            blocks: ids.iter().map(|h| (*h, node.chain.block_raw(c, h).unwrap().unwrap())).collect(),
            headers: Some(ids[1..].iter().map(|h| node.chain.header(c, h).unwrap().unwrap().header).collect()),
        }
    }

    #[test]
    fn the_local_core_goes_alone_or_first() {
        let rest = vec!["1.2.3.4:22556".to_string(), "127.0.0.1:22556".to_string(), "5.6.7.8:22556".to_string()];
        assert_eq!(order(None, true, rest.clone()), rest);
        for fit in [true, false] {
            assert_eq!(order(Some(&l("127.0.0.1:22556", true)), fit, rest.clone()), vec!["127.0.0.1:22556"]);
        }
        assert_eq!(order(Some(&l("127.0.0.1:22556", false)), true, rest.clone()), vec!["127.0.0.1:22556", "1.2.3.4:22556", "5.6.7.8:22556"]);
        assert_eq!(order(Some(&l("127.0.0.1:22556", false)), false, rest.clone()), rest, "resting or stalled: no place of its own");
        assert_eq!(order(Some(&l("127.0.0.1:9", true)), true, vec![]), vec!["127.0.0.1:9"]);
    }

    #[test]
    fn a_core_conf_gives_its_p2p_address() {
        let main = |t: &str| conf_addr(t, &["main"]);
        let bind = |h: Option<&str>, p: Option<u16>| ConfAddr { bind: Some((h.map(String::from), p)), ..Default::default() };
        assert_eq!(main(""), ConfAddr::default());
        assert_eq!(main("server=1\nport=12345 # mine\n"), ConfAddr { port: Some(12345), ..Default::default() });
        assert_eq!(main("listen=0\n"), ConfAddr { listen: Some(false), ..Default::default() });
        assert_eq!(main("bind=0.0.0.0\n"), bind(None, None));
        assert_eq!(main("bind=192.168.1.5:4000\n"), bind(Some("192.168.1.5"), Some(4000)));
        assert_eq!(main("bind=::1\n"), bind(Some("[::1]"), None));
        assert_eq!(main("bind=[::1]:7000\n"), bind(Some("[::1]"), Some(7000)));
        assert_eq!(main("bind=127.0.0.1:8334=onion\n"), ConfAddr::default(), "Tor's listener, not this one");
        // The network's own section before the top part; another network's is skipped.
        assert_eq!(main("port=1\n[test]\nport=2\n"), ConfAddr { port: Some(1), ..Default::default() });
        assert_eq!(main("port=1\n[main]\nport=3\n"), ConfAddr { port: Some(3), ..Default::default() });
        assert_eq!(conf_addr("port=1\n[main]\nport=3\n[test]\nport=2\n", &["test"]), ConfAddr { port: Some(2), ..Default::default() });
        assert_eq!(conf_addr("[test]\nport=2\n[testnet4]\nport=4\n", &["testnet4", "test"]), ConfAddr { port: Some(4), ..Default::default() });
        assert_eq!(conf_addr("[main]\nport=3\n", &["test"]), ConfAddr::default());
        // The first value counts, as in Core.
        assert_eq!(main("port=1\nport=2\n"), ConfAddr { port: Some(1), ..Default::default() });
    }

    #[test]
    fn a_conf_file_in_the_folder_sets_the_address() {
        let p = arcade_chain::params::by_key("doge").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        assert_eq!(addr_from_dir(p, d).unwrap(), format!("127.0.0.1:{}", p.p2p_port));
        std::fs::write(d.join("node.conf"), "port=23001\n").unwrap();
        assert_eq!(addr_from_dir(p, d).unwrap(), "127.0.0.1:23001", "no conf by the coin's name: the one there is");
        std::fs::write(d.join("dogecoin.conf"), "port=23000\n").unwrap();
        std::fs::write(d.join("a-backup.conf"), "listen=0\nport=1\n").unwrap();
        assert_eq!(addr_from_dir(p, d).unwrap(), "127.0.0.1:23000", "the coin's own conf only");
        std::fs::write(d.join("dogecoin.conf"), "bind=0.0.0.0:23005\nport=23000\n").unwrap();
        assert_eq!(addr_from_dir(p, d).unwrap(), "127.0.0.1:23005", "a bind's own port");
        std::fs::write(d.join("dogecoin.conf"), "listen=0\n").unwrap();
        assert!(addr_from_dir(p, d).unwrap_err().contains("listen=0"));
        // A test network's folder: the conf one folder up, and its section.
        let t = d.join("testnet3");
        std::fs::create_dir_all(&t).unwrap();
        std::fs::write(d.join("dogecoin.conf"), "port=23000\n[test]\nport=44600\n").unwrap();
        assert_eq!(addr_from_dir(p, &t).unwrap(), "127.0.0.1:44600");
        // Bitcoin's testnet4 has its own; Litecoin's folder of that name is its [test] network.
        let t = d.join("testnet4");
        std::fs::create_dir_all(&t).unwrap();
        std::fs::write(d.join("bitcoin.conf"), "[testnet4]\nport=48400\n[test]\nport=18400\n").unwrap();
        std::fs::write(d.join("litecoin.conf"), "[test]\nport=19400\n").unwrap();
        assert_eq!(addr_from_dir(arcade_chain::params::by_key("btctest").unwrap(), &t).unwrap(), "127.0.0.1:48400");
        assert_eq!(addr_from_dir(arcade_chain::params::by_key("ltctest").unwrap(), &t).unwrap(), "127.0.0.1:19400");
    }

    #[test]
    fn a_local_core_is_on_this_computer_or_its_private_network() {
        for ok in ["127.0.0.1:22556", "192.168.1.5:22556", "10.0.0.2:1", "[::1]:22556", "[fd00::1]:5"] {
            assert_eq!(near(ok).as_deref(), Ok(ok));
        }
        for no in ["8.8.8.8:22556", "[2001:4860::1]:22556", "0.0.0.0:22556", "[::ffff:8.8.8.8]:1"] {
            assert!(near(no).unwrap_err().contains("not on this computer"), "{no}");
        }
        assert!(near("127.0.0.1").is_err(), "no port");
    }

    #[test]
    fn a_core_that_cannot_serve_the_chain_is_refused() {
        let t = crate::sitesvc::tests::setup();
        let p = t.p;
        let core = || core_of(&t.node, p);
        let seen = probe(p, &core().run(p).0).unwrap();
        assert_eq!(seen["height"], 2);
        assert!(probe(p, "127.0.0.1:1").unwrap_err().contains("is your Core running"));
        let refused = |c: FakeCore| probe(p, &c.run(p).0).unwrap_err();
        assert!(refused(FakeCore { services: 1024, ..core() }).contains("pruned"));
        assert!(refused(FakeCore { blocks: vec![], ..core() }).contains("first block"), "another coin's Core");
        assert!(refused(FakeCore { headers: None, ..core() }).contains("first sync"));
        assert!(refused(FakeCore { headers: Some(vec![]), ..core() }).contains("first sync"));
        assert!(refused(FakeCore { headers: Some(vec![header_after(Hash256([9; 32]))]), ..core() }).contains("another chain"));
    }

    #[test]
    fn a_chain_set_to_its_local_core_asks_nobody_else() {
        let t = crate::sitesvc::tests::setup();
        let p = t.p;
        let addr = core_of(&t.node, p).run(p).0;
        let others = t.node.coin_candidates(p);
        assert!(get(&t.node, p.net).is_none() && status(&t.node, p).is_null());

        // Only: the chain's one coin peer, and no arcade is asked for its blocks.
        let turn = taken(&t.node, p.net);
        assert!(!changed(&t.node, p.net, turn));
        set(&t.node, p, Some(l(&addr, true)));
        assert_eq!(t.node.coin_candidates(p), vec![addr.clone()]);
        assert!(t.node.block_offers(p.key).is_empty());
        assert!(only(&t.node, p.key) && only(&t.node, p.net));
        // The chain thread lets its source go, and only then is it said that nothing else is used.
        assert!(changed(&t.node, p.net, turn));
        let about = |n: &Node| status(n, p)["about"].as_str().unwrap().to_string();
        assert!(about(&t.node).contains("from the next connection"));
        let turn = taken(&t.node, p.net);
        assert!(!changed(&t.node, p.net, turn));
        assert!(about(&t.node).contains("nothing downloaded from the internet"));
        // Its stalls don't matter: there is nobody else.
        crate::peerbook::stalled(&t.node, p.net, &addr, true);
        assert_eq!(t.node.coin_candidates(p), vec![addr.clone()]);

        // Not only: first while it is fit, then the peers it had before.
        let addr = core_of(&t.node, p).run(p).0;
        set(&t.node, p, Some(l(&addr, false)));
        let v = t.node.coin_candidates(p);
        assert_eq!(v[0], addr);
        assert!(others.iter().all(|a| v.contains(a)), "{v:?} lost some of {others:?}");
        // Stalled (no new blocks, or far behind): it rests as any peer, and the others are dialed.
        crate::peerbook::learn(&t.node, p.net, &[("203.0.113.9:44874".into(), arcade_app::now())], "test");
        crate::peerbook::stalled(&t.node, p.net, &addr, true);
        let v = t.node.coin_candidates(p);
        assert!(!v.is_empty() && !v.contains(&addr), "{v:?}");
        // A handshake doesn't bring it back to the front; blocks do.
        crate::peerbook::ok(&t.node, p.net, &addr);
        assert_ne!(t.node.coin_candidates(p)[0], addr);
        crate::peerbook::delivered(&t.node, p.net, &addr);
        assert_eq!(t.node.coin_candidates(p)[0], addr);

        // Forgotten: no longer asked for.
        set(&t.node, p, None);
        assert!(!only(&t.node, p.net) && status(&t.node, p).is_null());
    }

    #[test]
    fn the_command_sets_changes_and_forgets_it() {
        let t = crate::sitesvc::tests::setup();
        let (n, p) = (&t.node, t.p);
        let cmd = |v: Value| command(n, &v);
        assert!(cmd(json!({"key": "ltc", "addr": "127.0.0.1:1"})).unwrap_err().contains("isn't installed here"));
        assert!(cmd(json!({"key": p.key, "addr": "8.8.8.8:1"})).unwrap_err().contains("not on this computer"));
        assert!(cmd(json!({"key": p.key, "addr": "127.0.0.1:1"})).unwrap_err().contains("is your Core running"));
        let pruned = FakeCore { services: 0, ..core_of(n, p) }.run(p).0;
        assert!(cmd(json!({"key": p.key, "addr": pruned})).unwrap_err().contains("pruned"));
        assert!(get(n, p.net).is_none(), "refused: nothing is set");

        // From its folder. Everyone may read the chain's status: the folder isn't in it.
        let (addr, dials) = core_of(n, p).run(p);
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("pepecoin.conf"), format!("port={}\n", addr.rsplit_once(':').unwrap().1)).unwrap();
        let v = cmd(json!({"key": p.key, "dir": d.path().display().to_string()})).unwrap();
        assert_eq!((v["core"]["height"].as_i64(), v["local_core"]["only"].as_bool()), (Some(2), Some(true)));
        let dir = get(n, p.net).unwrap().dir.expect("kept");
        assert!(!status(n, p).to_string().contains(&dir));

        // The Core is off (an address nothing answers at): `only: false` alone changes just that, without asking it.
        set(n, p, Some(Local { addr: "127.0.0.1:1".into(), only: true, dir: Some(dir.clone()), since: 5 }));
        let said = no_answer(p, &get(n, p.net).unwrap());
        assert!(said.contains(&format!("arcade chains.local_core key={} only=false", p.key)), "{said}");
        cmd(json!({"key": p.key, "only": false})).unwrap();
        assert_eq!(get(n, p.net), Some(Local { addr: "127.0.0.1:1".into(), only: false, dir: Some(dir), since: 5 }));
        // Back to only: it must show it can serve.
        assert!(cmd(json!({"key": p.key, "only": true})).is_err());
        assert!(!only(n, p.net));
        assert_eq!(dials.load(Ordering::SeqCst), 1);

        cmd(json!({"key": p.key, "off": true})).unwrap();
        assert!(get(n, p.net).is_none());
    }
}
