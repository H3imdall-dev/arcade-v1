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
//! - not `only` (after a one-time read of a stopped Core's folder): the Core comes first whenever it answers, and
//!   the usual peers and arcades come after it.
//!
//! Read in place on every peer search (a small META read), so `chains.local_core` takes effect at the next one.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

const KEY: &[u8] = b"chains_local_core";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Local {
    /// host:port of the Core's P2P listener.
    pub addr: String,
    /// Its blocks only: no other coin peer, no arcade on the mesh.
    #[serde(default)]
    pub only: bool,
    /// The Core's data folder, when it was given (shown; its conf gave the port).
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

/// Sets (Some) or clears (None) the chain's local Core.
pub fn set(node: &Node, p: &ChainParams, l: Option<Local>) {
    let mut m = all(node);
    match l {
        Some(l) => m.insert(p.net.to_string(), l),
        None => m.remove(p.net),
    };
    let _ = node.app.store.write(|w| w.put(arcade_app::META, KEY, &serde_json::to_vec(&m).unwrap()));
}

/// Coin peers with the local Core in its place: alone when `only`, else first (whatever its rests in the address
/// book: it is this computer's own node, and a refused dial costs nothing).
pub fn order(local: Option<&Local>, mut rest: Vec<String>) -> Vec<String> {
    match local {
        Some(l) if l.only => vec![l.addr.clone()],
        Some(l) => {
            rest.retain(|a| a != &l.addr);
            rest.insert(0, l.addr.clone());
            rest
        }
        None => rest,
    }
}

/// Where the Core in `dir` takes P2P connections: its conf file's `bind=` and `port=`, else 127.0.0.1 and the chain's
/// P2P port. A test network's folder (testnet3 …) is inside the Core's own folder, where its conf file is, and takes
/// that conf's `[test]` section too. A conf with `listen=0` takes none: an error saying so.
pub fn addr_from_dir(p: &ChainParams, dir: &Path) -> Result<String, String> {
    let mut host = "127.0.0.1".to_string();
    let mut port = p.p2p_port;
    let name = dir.file_name().and_then(|n| n.to_str()).map(|n| n.to_ascii_lowercase()).unwrap_or_default();
    let section = match name.as_str() {
        n if n.starts_with("testnet") => Some("test"),
        "regtest" => Some("regtest"),
        "signet" => Some("signet"),
        _ => None,
    };
    let mut folders = vec![dir.to_path_buf()];
    if section.is_some() {
        folders.extend(dir.parent().map(Path::to_path_buf));
    }
    let confs: Vec<std::path::PathBuf> = folders
        .iter()
        .flat_map(|d| std::fs::read_dir(d).map(|rd| rd.flatten().map(|e| e.path()).collect::<Vec<_>>()).unwrap_or_default())
        .filter(|f| f.is_file() && f.extension().is_some_and(|x| x == "conf"))
        .collect();
    for f in confs {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        let c = conf_addr(&text, section);
        if c.listen == Some(false) {
            return Err(format!(
                "your Core takes no connections ({}: listen=0): set listen=1 and restart it, or give its address with chains.local_core addr",
                f.display()
            ));
        }
        if let Some(b) = c.bind {
            host = b;
        }
        if let Some(n) = c.port {
            port = n;
        }
    }
    Ok(format!("{host}:{port}"))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ConfAddr {
    listen: Option<bool>,
    bind: Option<String>,
    port: Option<u16>,
}

/// `listen`, `bind` (a wildcard means this computer) and `port` from a Core conf file: its top part (before any
/// `[section]`), then the named section's, which is for that network only and comes on top, as in Core.
/// Comments and blank lines skipped; the last value wins.
fn conf_addr(text: &str, section: Option<&str>) -> ConfAddr {
    let mut c = ConfAddr::default();
    let mut in_part = true;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_part = section == Some(name.trim());
            continue;
        }
        if !in_part {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "listen" => c.listen = Some(v != "0"),
            "port" => c.port = v.parse().ok(),
            "bind" => {
                // bind=ip[:port][=onion]: the host part; 0.0.0.0 / :: / empty = every interface, so 127.0.0.1.
                let v = v.split('=').next().unwrap_or("");
                let (h, port) = match v.rsplit_once(':') {
                    Some((h, p)) if !h.contains(':') || h.ends_with(']') => (h.trim_matches(|c| c == '[' || c == ']'), p.parse().ok()),
                    _ => (v.trim_matches(|c| c == '[' || c == ']'), None),
                };
                if port.is_some() {
                    c.port = port;
                }
                c.bind = match h {
                    "" | "0.0.0.0" | "::" => None,
                    h if h.contains(':') => Some(format!("[{h}]")),
                    h => Some(h.to_string()),
                };
            }
            _ => {}
        }
    }
    c
}

/// Says hello to the Core at `addr` (a P2P handshake: it must be a node of this chain, its magic) and gives what it
/// says of itself: {addr, agent, height}.
pub fn probe(p: &'static ChainParams, addr: &str) -> Result<Value, String> {
    let peer = arcade_chain::p2p::Peer::connect_with(p, addr, Duration::from_secs(8), false)
        .map_err(|e| format!("no {} node answers at {addr} ({e}): is your Core running, and does it take connections there?", p.name))?;
    Ok(json!({"addr": addr, "agent": peer.version.user_agent, "height": peer.version.start_height.max(0)}))
}

/// What chains.status shows: the Core set for the chain, or null.
pub fn status(node: &Node, p: &ChainParams) -> Value {
    match get(node, p.net) {
        Some(l) => json!({"addr": l.addr, "only": l.only, "dir": l.dir, "since": l.since,
            "about": if l.only { format!("blocks from your {} Core at {} only: nothing downloaded from the internet", p.name, l.addr) }
                     else { format!("your {} Core at {} first, then the usual peers", p.name, l.addr) }}),
        None => Value::Null,
    }
}

/// chains.local_core: set the chain's local Core (addr, or dir to read its conf; checked by a handshake first), or
/// clear it (off). `only` defaults to true: the reason to set one is not to download the chain again.
pub fn command(node: &Node, req: &Value) -> Result<Value, String> {
    let key = req["key"].as_str().ok_or("key: the chain")?;
    let p = arcade_chain::params::by_key(key).ok_or_else(|| format!("unknown chain {key}"))?;
    if req["off"] == true {
        set(node, p, None);
        let _ = node.app.event("chains", &format!("{}: no longer taken from a Core on this computer", p.name));
        return Ok(json!({"chain": p.key, "local_core": null}));
    }
    let dir = req["dir"].as_str().filter(|d| !d.trim().is_empty()).map(|d| crate::localcopy::normalize(d));
    let addr = match (req["addr"].as_str().filter(|a| !a.trim().is_empty()), &dir) {
        (Some(a), _) => a.trim().to_string(),
        (None, Some(d)) => addr_from_dir(p, d)?,
        (None, None) => format!("127.0.0.1:{}", p.p2p_port),
    };
    let seen = probe(p, &addr)?;
    let only = req["only"].as_bool().unwrap_or(true);
    let l = Local { addr: addr.clone(), only, dir: dir.map(|d| d.display().to_string()), since: arcade_app::now() };
    set(node, p, Some(l));
    let _ = node.app.event("chains", &format!("{}: {}", p.name, status(node, p)["about"].as_str().unwrap_or("")));
    Ok(json!({"chain": p.key, "local_core": status(node, p), "core": seen}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(addr: &str, only: bool) -> Local {
        Local { addr: addr.into(), only, dir: None, since: 0 }
    }

    #[test]
    fn the_local_core_goes_alone_or_first() {
        let rest = vec!["1.2.3.4:22556".to_string(), "127.0.0.1:22556".to_string(), "5.6.7.8:22556".to_string()];
        assert_eq!(order(None, rest.clone()), rest);
        assert_eq!(order(Some(&l("127.0.0.1:22556", true)), rest.clone()), vec!["127.0.0.1:22556"]);
        assert_eq!(order(Some(&l("127.0.0.1:22556", false)), rest.clone()), vec!["127.0.0.1:22556", "1.2.3.4:22556", "5.6.7.8:22556"]);
        assert_eq!(order(Some(&l("127.0.0.1:9", true)), vec![]), vec!["127.0.0.1:9"]);
    }

    #[test]
    fn a_core_conf_gives_its_p2p_address() {
        assert_eq!(conf_addr("", None), ConfAddr::default());
        assert_eq!(conf_addr("server=1\nport=12345 # mine\n", None), ConfAddr { port: Some(12345), ..Default::default() });
        assert_eq!(conf_addr("listen=0\n", None), ConfAddr { listen: Some(false), ..Default::default() });
        assert_eq!(conf_addr("listen=1\nbind=0.0.0.0\n", None), ConfAddr { listen: Some(true), ..Default::default() });
        assert_eq!(conf_addr("bind=192.168.1.5:4000\n", None), ConfAddr { bind: Some("192.168.1.5".into()), port: Some(4000), ..Default::default() });
        assert_eq!(conf_addr("bind=::1\n", None), ConfAddr { bind: Some("[::1]".into()), ..Default::default() });
        assert_eq!(conf_addr("bind=[::1]:7000\n", None), ConfAddr { bind: Some("[::1]".into()), port: Some(7000), ..Default::default() });
        // A section's values are for that network only: the top part is what counts here.
        assert_eq!(conf_addr("port=1\n[test]\nport=2\n", None), ConfAddr { port: Some(1), ..Default::default() });
        // On a test network, its section comes on top; another network's is skipped.
        assert_eq!(conf_addr("port=1\n[main]\nport=3\n[test]\nport=2\n", Some("test")), ConfAddr { port: Some(2), ..Default::default() });
        assert_eq!(conf_addr("[main]\nport=3\n", Some("test")), ConfAddr::default());
        // The last value wins, as in Core.
        assert_eq!(conf_addr("port=1\nport=2\n", None), ConfAddr { port: Some(2), ..Default::default() });
    }

    #[test]
    fn a_conf_file_in_the_folder_sets_the_address() {
        let p = arcade_chain::params::by_key("doge").unwrap();
        let d = std::env::temp_dir().join(format!("localcore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(addr_from_dir(p, &d).unwrap(), format!("127.0.0.1:{}", p.p2p_port));
        std::fs::write(d.join("dogecoin.conf"), "port=23000\n").unwrap();
        assert_eq!(addr_from_dir(p, &d).unwrap(), "127.0.0.1:23000");
        std::fs::write(d.join("dogecoin.conf"), "listen=0\n").unwrap();
        assert!(addr_from_dir(p, &d).unwrap_err().contains("listen=0"));
        // A test network's folder: the conf one folder up, and its [test] section.
        let t = d.join("testnet3");
        std::fs::create_dir_all(&t).unwrap();
        std::fs::write(d.join("dogecoin.conf"), "port=23000\n[test]\nport=44600\n").unwrap();
        assert_eq!(addr_from_dir(p, &t).unwrap(), "127.0.0.1:44600");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_chain_set_to_its_local_core_asks_nobody_else() {
        use arcade_chain::p2p::{encode_message, version_payload};
        use std::io::Write;
        let t = crate::sitesvc::tests::setup();
        let p = t.p;
        // A Core of this chain on this computer: it answers the handshake with the chain's magic.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let mut s = s;
                let _ = s.write_all(&encode_message(p.magic, "version", &version_payload(p, None, 1234, false)));
                let _ = s.write_all(&encode_message(p.magic, "verack", &[]));
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        let seen = probe(p, &addr).unwrap();
        assert_eq!(seen["height"], 1234);
        // Nothing there, or another chain's node: refused with a reason.
        assert!(probe(p, "127.0.0.1:1").unwrap_err().contains("is your Core running"));

        let others = t.node.coin_candidates(p);
        assert!(get(&t.node, p.net).is_none() && status(&t.node, p).is_null());

        // Only: the chain's one coin peer, and no arcade is asked for its blocks.
        set(&t.node, p, Some(Local { addr: addr.clone(), only: true, dir: None, since: 1 }));
        assert_eq!(t.node.coin_candidates(p), vec![addr.clone()]);
        assert!(t.node.block_offers(p.key).is_empty());
        assert!(only(&t.node, p.key) && only(&t.node, p.net));
        assert_eq!(status(&t.node, p)["only"], true);
        assert!(status(&t.node, p)["about"].as_str().unwrap().contains("nothing downloaded from the internet"));

        // Not only: first, then the peers it had before.
        set(&t.node, p, Some(Local { addr: addr.clone(), only: false, dir: None, since: 1 }));
        let v = t.node.coin_candidates(p);
        assert_eq!(v[0], addr);
        assert!(others.iter().all(|a| v.contains(a)), "{v:?} lost some of {others:?}");

        // Forgotten: as before.
        set(&t.node, p, None);
        // (DNS seeds may answer in another order: compared as sets.)
        let (mut a, mut b) = (t.node.coin_candidates(p), others.clone());
        a.sort();
        b.sort();
        assert_eq!(a, b);
        assert!(!only(&t.node, p.net));
    }
}
