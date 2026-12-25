//! Browser relays (lc relay / lc relays): Arcade Browsers that pass other browsers' mesh links on to arcades.
//!
//! A relay browser listens on a TCP port and says so with `lc q {do: "relay", port}`. This arcade dials it back from
//! outside, with a throwaway key, and keeps it only when the link handshake works and the key at the other end is the
//! browser's own (the one that asked): so a browser can't name somebody else's address. `lc q {do: "relays"}` lists the
//! relays checked here in the last RELAY_FOR, newest first, for browsers that can't reach an arcade themselves.
//!
//! A relay's address, its browser's own IP address, is given to every browser that asks for relays: say so before somebody
//! turns relaying on.
//!
//! The relay never sees what passes: the browser behind it runs its own link handshake with the arcade inside the pipe
//! (arcade-mesh Link::handshake_over), and the relay passes only to arcades whose operator has a registered @name.

use crate::node::Node;
use arcade_mesh::link::Link;
use ed25519_dalek::SigningKey;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A relay is listed this long after its last check; it asks again before then.
pub const RELAY_FOR: Duration = Duration::from_secs(30 * 60);
/// One browser's checks: at most one per this long.
const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
/// Relays kept here, and listed in one answer.
const MOST: usize = 256;
const LISTED: usize = 32;

struct Relay {
    addr: SocketAddr,
    checked: Instant,
    ok: bool,
}

impl Relay {
    /// One that answered is kept while it is listed; one that didn't only until it may ask again.
    fn kept(&self) -> bool {
        self.checked.elapsed() < if self.ok { RELAY_FOR } else { CHECK_EVERY }
    }
}

/// Whether there is no place for another relay than those kept. One that couldn't be reached takes no relay's place
/// (they have their own bound, for memory).
fn full(r: &HashMap<String, Relay>, peer: &str) -> bool {
    let ok = r.iter().filter(|(k, x)| x.ok && *k != peer).count();
    ok >= MOST || (!r.contains_key(peer) && r.len() - ok >= 16 * MOST)
}

fn relays() -> std::sync::MutexGuard<'static, HashMap<String, Relay>> {
    static R: OnceLock<Mutex<HashMap<String, Relay>>> = OnceLock::new();
    R.get_or_init(Default::default).lock().unwrap()
}

/// Whether `ip` may be listed: a public address (or any, in tests on one machine).
fn listable(ip: &IpAddr) -> bool {
    std::env::var("ARCADE_MESH_UDP_LOCAL").is_ok_and(|v| v == "1") || arcade_mesh::udp::is_public(ip)
}

/// `lc relay {port}` from the light client `peer` at `ip`: dial it back and keep it if it is that browser.
pub fn offer(_node: &Node, peer: &str, ip: Option<IpAddr>, port: u64) -> Result<Value, String> {
    let ip = ip.ok_or("a relay links in to an arcade")?;
    let port = u16::try_from(port).ok().filter(|p| *p >= 1024).ok_or("port: 1024 to 65535")?;
    if !listable(&ip) {
        return Ok(json!({"reachable": false, "why": "your address isn't a public one, so other browsers can't reach it"}));
    }
    {
        let mut r = relays();
        r.retain(|_, x| x.kept());
        if let Some(x) = r.get(peer) {
            if x.checked.elapsed() < CHECK_EVERY {
                return Ok(json!({"reachable": x.ok, "addr": x.addr.to_string(), "again_in_s": (CHECK_EVERY - x.checked.elapsed()).as_secs()}));
            }
        }
        if full(&r, peer) {
            return Err("this arcade keeps as many relays as it can right now".into());
        }
    }
    let addr = SocketAddr::new(ip, port);
    let ok = check(&addr, peer);
    let mut r = relays();
    r.retain(|_, x| x.kept());
    r.insert(peer.to_string(), Relay { addr, checked: Instant::now(), ok });
    Ok(if ok {
        json!({"reachable": true, "addr": addr.to_string(), "listed_for_s": RELAY_FOR.as_secs()})
    } else {
        json!({"reachable": false, "addr": addr.to_string(), "why": "this arcade couldn't reach that port from outside: a router or firewall blocks incoming links"})
    })
}

/// Dial `addr` and see that the browser `peer` answers there.
fn check(addr: &SocketAddr, peer: &str) -> bool {
    let key = SigningKey::generate(&mut rand_core::OsRng);
    match Link::dial_asking(&addr.to_string(), crate::meshsvc::NET, &key, None, Duration::from_secs(8)) {
        Ok(link) => link.peer_id == peer,
        Err(_) => false,
    }
}

/// `lc relays`: the relays checked here lately and found reachable, newest first, never the asker itself.
pub fn list(peer: &str) -> Value {
    let r = relays();
    let mut v: Vec<(&String, &Relay)> = r.iter().filter(|(k, x)| x.ok && *k != peer && x.checked.elapsed() < RELAY_FOR).collect();
    v.sort_by_key(|(_, x)| x.checked.elapsed());
    json!({"relays": v.into_iter().take(LISTED).map(|(k, x)| json!({"key": k, "addr": x.addr.to_string(), "age_s": x.checked.elapsed().as_secs()})).collect::<Vec<_>>()})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reachable_relays_are_listed_and_never_to_themselves() {
        let now = Instant::now();
        relays().insert("aa".into(), Relay { addr: "203.0.113.5:8471".parse().unwrap(), checked: now, ok: true });
        relays().insert("bb".into(), Relay { addr: "203.0.113.6:8471".parse().unwrap(), checked: now, ok: false });
        let l = list("cc");
        let keys: Vec<&str> = l["relays"].as_array().unwrap().iter().filter_map(|x| x["key"].as_str()).collect();
        assert!(keys.contains(&"aa") && !keys.contains(&"bb"));
        let mine = list("aa");
        assert!(!mine["relays"].as_array().unwrap().iter().any(|x| x["key"] == "aa"));
        relays().clear();
    }

    #[test]
    fn failed_and_old_checks_take_no_relays_place() {
        let now = Instant::now();
        let r = |ok: bool, ago: Duration| Relay { addr: "203.0.113.5:8471".parse().unwrap(), checked: now.checked_sub(ago).unwrap_or(now), ok };
        let mut m: HashMap<String, Relay> = (0..MOST * 2).map(|i| (format!("f{i}"), r(false, Duration::ZERO))).collect();
        assert!(!full(&m, "new"));
        m.extend((0..MOST).map(|i| (format!("k{i}"), r(true, Duration::ZERO))));
        assert!(full(&m, "new") && !full(&m, "k1"), "one kept here may be checked again");
        assert!(r(true, CHECK_EVERY * 2).kept() && !r(false, CHECK_EVERY * 2).kept() && !r(true, RELAY_FOR * 2).kept());
    }

    #[test]
    fn a_relay_that_doesnt_answer_isnt_reachable() {
        // Nothing listens on this port: the check fails at once.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        assert!(!check(&addr, "aa"));
    }
}
