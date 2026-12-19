//! Minimal DNS A-record lookup over UDP to public resolvers, for coin DNS seeds when the
//! system resolver returns nothing (seen on this PC for seed.multidoge.org).

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const RESOLVERS: &[&str] = &["1.1.1.1:53", "8.8.8.8:53", "9.9.9.9:53"];

fn query(name: &str, id: u16) -> Vec<u8> {
    let mut q = Vec::with_capacity(32 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // RD, 1 question
    for label in name.trim_end_matches('.').split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]); // root, type A, class IN
    q
}

fn skip_name(b: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let l = *b.get(i)? as usize;
        if l == 0 {
            return Some(i + 1);
        }
        if l & 0xc0 == 0xc0 {
            return Some(i + 2);
        }
        i += 1 + l;
    }
}

fn parse(b: &[u8], id: u16) -> Option<Vec<Ipv4Addr>> {
    if b.len() < 12 || u16::from_be_bytes([b[0], b[1]]) != id {
        return None;
    }
    let qd = u16::from_be_bytes([b[4], b[5]]) as usize;
    let an = u16::from_be_bytes([b[6], b[7]]) as usize;
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(b, i)? + 4;
    }
    let mut out = Vec::new();
    for _ in 0..an {
        i = skip_name(b, i)?;
        let t = u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]);
        let len = u16::from_be_bytes([*b.get(i + 8)?, *b.get(i + 9)?]) as usize;
        i += 10;
        if t == 1 && len == 4 {
            out.push(Ipv4Addr::new(b[i], b[i + 1], b[i + 2], b[i + 3]));
        }
        i += len;
    }
    Some(out)
}

/// A records for `name` from the first public resolver that answers.
pub fn resolve_a(name: &str) -> Vec<Ipv4Addr> {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return vec![] };
    let _ = sock.set_read_timeout(Some(Duration::from_secs(3)));
    let id = (std::process::id() as u16) ^ 0x5a5a;
    for r in RESOLVERS {
        if sock.send_to(&query(name, id), r).is_err() {
            continue;
        }
        let mut buf = [0u8; 1500];
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            if let Some(v) = parse(&buf[..n], id) {
                if !v.is_empty() {
                    return v;
                }
            }
        }
    }
    vec![]
}

/// How long a coin DNS seed's answer is kept before the seed is asked again.
pub const SEED_KEEP: Duration = Duration::from_secs(600);
/// How long an empty answer is kept. A resolver that refuses is then not asked again on every
/// call: node 9's peer search asked its Pi-hole ~20 times a second, Pi-hole rate-limited the
/// whole PC, and every other program there lost its DNS too (2026-12-18).
pub const SEED_EMPTY_KEEP: Duration = Duration::from_secs(60);

/// Answers per (seed, port), with when they were looked up.
#[derive(Default)]
pub struct SeedCache {
    map: Mutex<HashMap<(String, u16), (Instant, Vec<SocketAddr>)>>,
}

impl SeedCache {
    /// The kept answer for `name`:`port` while it is fresh, else `look()`'s answer, kept from `now`.
    pub fn get_or(&self, name: &str, port: u16, now: Instant, look: impl FnOnce() -> Vec<SocketAddr>) -> Vec<SocketAddr> {
        let key = (name.to_ascii_lowercase(), port);
        if let Some((at, addrs)) = self.map.lock().unwrap().get(&key) {
            let keep = if addrs.is_empty() { SEED_EMPTY_KEEP } else { SEED_KEEP };
            if now.saturating_duration_since(*at) < keep {
                return addrs.clone();
            }
        }
        // Looked up outside the lock: a slow seed doesn't hold up the others.
        let addrs = look();
        self.map.lock().unwrap().insert(key, (now, addrs.clone()));
        addrs
    }
}

/// The peers a coin DNS seed names, on `port`: the system resolver first, then public resolvers
/// ([`resolve_a`]) when it gives nothing. Answers are kept ([`SEED_KEEP`], empty ones
/// [`SEED_EMPTY_KEEP`]), so callers can ask as often as they like.
pub fn seed_addrs(name: &str, port: u16) -> Vec<SocketAddr> {
    static CACHE: OnceLock<SeedCache> = OnceLock::new();
    CACHE.get_or_init(SeedCache::default).get_or(name, port, Instant::now(), || {
        let found: Vec<SocketAddr> = (name, port).to_socket_addrs().into_iter().flatten().collect();
        if !found.is_empty() {
            return found;
        }
        resolve_a(name).into_iter().map(|ip| SocketAddr::from((ip, port))).collect()
    })
}

#[cfg(test)]
mod seed_cache_tests {
    use super::*;
    use std::cell::Cell;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn answers_are_kept_ten_minutes() {
        let c = SeedCache::default();
        let asked = Cell::new(0);
        let look = || {
            asked.set(asked.get() + 1);
            vec![addr("1.2.3.4:9771")]
        };
        let t0 = Instant::now();
        assert_eq!(c.get_or("Seed.Example", 9771, t0, look), vec![addr("1.2.3.4:9771")]);
        for s in [1, 60, 599] {
            assert_eq!(c.get_or("seed.example", 9771, t0 + Duration::from_secs(s), look), vec![addr("1.2.3.4:9771")]);
        }
        assert_eq!(asked.get(), 1, "asked once in the first 10 minutes, whatever the case of the name");
        c.get_or("seed.example", 9771, t0 + SEED_KEEP, look);
        assert_eq!(asked.get(), 2, "asked again once the answer is 10 minutes old");
    }

    #[test]
    fn empty_answers_are_kept_a_minute() {
        let c = SeedCache::default();
        let asked = Cell::new(0);
        let look = || {
            asked.set(asked.get() + 1);
            Vec::new()
        };
        let t0 = Instant::now();
        for s in [0, 1, 30, 59] {
            assert!(c.get_or("dead.example", 9771, t0 + Duration::from_secs(s), look).is_empty());
        }
        assert_eq!(asked.get(), 1, "a refusing resolver is not asked again on every call");
        c.get_or("dead.example", 9771, t0 + SEED_EMPTY_KEEP, look);
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn ports_are_kept_apart() {
        let c = SeedCache::default();
        let t0 = Instant::now();
        c.get_or("seed.example", 1, t0, || vec![addr("1.2.3.4:1")]);
        assert_eq!(c.get_or("seed.example", 2, t0, || vec![addr("1.2.3.4:2")]), vec![addr("1.2.3.4:2")]);
    }

    #[test]
    fn ip_literals_need_no_resolver() {
        assert_eq!(seed_addrs("127.0.0.1", 9771), vec![addr("127.0.0.1:9771")]);
    }
}
