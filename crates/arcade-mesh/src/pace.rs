//! The upload cap and the traffic counters (2026-12-09: a home arcade, fully synced, sent 2.4-2.9 MiB/s without end
//! and the other machines on its router lost their pings until its cable was pulled).
//!
//! One token bucket, [`Up`], for everything the mesh sends to the internet: every UDP path's datagrams and every
//! TCP/WebSocket link's frames (lending and serving go over those too). Two kinds of sending:
//!
//! * control (acks, hellos, keepalives, small frames: pings, ARCADE tips and proofs) is never held: it is only
//!   counted, so the bucket can go into debt (at most one second of the cap) and what is bulk waits the longer;
//! * bulk (data chunks of large frames, resends, large frames on TCP) goes only while the bucket has tokens.
//!
//! The bucket is shallow ([`DEPTH_SECS`] of the cap, at least [`DEPTH_MIN`]): sends come paced through the second, not
//! in one burst that fills the router's queue. Traffic to this computer or the home network (loopback, private and
//! link-local addresses) doesn't cross the uplink and is not held to the cap. A cap of 0 means none.
//!
//! [`Traffic`] counts bytes and frames per linked arcade and per frame kind, both ways (mesh.traffic shows them).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The bucket holds this much of a second's cap at most (so sends are spread, not bunched).
pub const DEPTH_SECS: f64 = 0.025;
/// ...and at least this many bytes (a few datagrams).
pub const DEPTH_MIN: f64 = 6.0 * 1200.0;
/// Control traffic may put the bucket this many seconds of the cap in debt, no further (bulk then waits that long).
pub const DEBT_SECS: f64 = 1.0;
/// Bulk's own share: while control alone keeps the bucket empty (acks of a fast download at a low cap), bulk still
/// goes at this part of the cap, so a path's queue (and the pings behind its bulk) never stops for good.
pub const BULK_FLOOR: f64 = 0.1;
/// A frame of at most this many bytes is control: never held (pings, tips, proofs, acks of asks, small notices).
pub const CONTROL_MAX: usize = 4 * 1120;
/// What a datagram costs beyond its payload (IPv4 + UDP headers).
pub const UDP_OVERHEAD: usize = 28;

/// A token bucket in bytes. `rate` 0: no cap (everything passes, nothing is held).
#[derive(Debug, Clone)]
pub struct Bucket {
    rate: f64,
    tokens: f64,
    /// Bulk's floor (BULK_FLOOR of the cap), spent only when `tokens` are gone.
    floor: f64,
    last: Instant,
}

impl Bucket {
    pub fn new(rate_bytes_per_sec: f64, now: Instant) -> Bucket {
        let mut b = Bucket { rate: 0.0, tokens: 0.0, floor: 0.0, last: now };
        b.set_rate(rate_bytes_per_sec, now);
        b
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn depth(&self) -> f64 {
        (self.rate * DEPTH_SECS).max(DEPTH_MIN)
    }

    pub fn set_rate(&mut self, rate: f64, now: Instant) {
        self.refill(now);
        self.rate = rate.max(0.0);
        self.tokens = self.depth();
        self.floor = 0.0;
    }

    fn refill(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = self.last.max(now);
        if self.rate > 0.0 {
            self.tokens = (self.tokens + dt * self.rate).min(self.depth());
            self.floor = (self.floor + dt * self.rate * BULK_FLOOR).min(self.depth());
        }
    }

    /// Control: counted, never held (the debt stops at DEBT_SECS of the cap).
    pub fn charge(&mut self, n: usize, now: Instant) {
        if self.rate <= 0.0 {
            return;
        }
        self.refill(now);
        self.tokens = (self.tokens - n as f64).max(-self.rate * DEBT_SECS);
    }

    /// Bulk: true (and counted) when the bucket has tokens. A send larger than what is left still goes when there is
    /// any: it puts the bucket in debt, so the next ones wait for it.
    pub fn try_take(&mut self, n: usize, now: Instant) -> bool {
        if self.rate <= 0.0 {
            return true;
        }
        self.refill(now);
        if self.tokens > 0.0 {
            self.tokens -= n as f64;
            return true;
        }
        if self.floor > 0.0 {
            // (Out of the cap as well, so with no control to speak of the total stays at the cap.)
            self.floor -= n as f64;
            self.tokens = (self.tokens - n as f64).max(-self.rate * DEBT_SECS);
            return true;
        }
        false
    }

    /// How long until bulk may go again (zero when it may now).
    pub fn wait(&mut self, now: Instant) -> Duration {
        if self.rate <= 0.0 {
            return Duration::ZERO;
        }
        self.refill(now);
        if self.tokens > 0.0 || self.floor > 0.0 {
            Duration::ZERO
        } else {
            let main = (-self.tokens + 1.0) / self.rate;
            let floor = (-self.floor + 1.0) / (self.rate * BULK_FLOOR);
            Duration::from_secs_f64(main.min(floor))
        }
    }
}

/// The arcade's upload: the cap and what went out, counted.
pub struct Up {
    b: Mutex<Bucket>,
    /// Bytes sent over the uplink (held to the cap), and to this computer or the home network (not held).
    pub sent_wan: std::sync::atomic::AtomicU64,
    pub sent_lan: std::sync::atomic::AtomicU64,
    /// Bulk sends that had to wait for the cap (UDP chunks put off, TCP frames that waited).
    pub held: std::sync::atomic::AtomicU64,
}

impl Up {
    pub fn new(bits_per_sec: u64) -> Up {
        Up {
            b: Mutex::new(Bucket::new(bits_per_sec as f64 / 8.0, Instant::now())),
            sent_wan: Default::default(),
            sent_lan: Default::default(),
            held: Default::default(),
        }
    }

    /// The cap in bits a second (0: none).
    pub fn cap_bits(&self) -> u64 {
        (self.b.lock().unwrap().rate() * 8.0).round() as u64
    }

    pub fn set_cap_bits(&self, bits_per_sec: u64) {
        self.b.lock().unwrap().set_rate(bits_per_sec as f64 / 8.0, Instant::now());
    }

    pub fn capped(&self) -> bool {
        self.b.lock().unwrap().rate() > 0.0
    }

    fn add(&self, lan: bool, n: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        if lan { &self.sent_lan } else { &self.sent_wan }.fetch_add(n as u64, Relaxed);
    }

    /// Control traffic (`lan`: to the home network): counted, never held.
    pub fn control(&self, lan: bool, n: usize, now: Instant) {
        self.add(lan, n);
        if !lan {
            self.b.lock().unwrap().charge(n, now);
        }
    }

    /// Bulk traffic: true when it may go now (and it is counted); false: try again later.
    pub fn bulk(&self, lan: bool, n: usize, now: Instant) -> bool {
        if !lan && !self.b.lock().unwrap().try_take(n, now) {
            self.held.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return false;
        }
        self.add(lan, n);
        true
    }

    /// Bulk that can wait in place (a TCP frame, on its link's own thread): sleep until the cap lets it go, at most
    /// `most` (then it goes anyway, counted, so a link is never stalled for good).
    pub fn bulk_wait(&self, lan: bool, n: usize, most: Duration) {
        if lan {
            self.add(true, n);
            return;
        }
        let end = Instant::now() + most;
        let mut waited = false;
        loop {
            let now = Instant::now();
            let w = {
                let mut b = self.b.lock().unwrap();
                if b.try_take(n, now) {
                    break;
                }
                b.wait(now)
            };
            if now >= end {
                self.b.lock().unwrap().charge(n, now);
                break;
            }
            waited = true;
            std::thread::sleep(w.clamp(Duration::from_millis(1), Duration::from_millis(50)).min(end - now));
        }
        if waited {
            self.held.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.add(false, n);
    }

    /// How long bulk would wait now.
    pub fn wait(&self) -> Duration {
        self.b.lock().unwrap().wait(Instant::now())
    }
}

/// The one upload of this process (no cap until the arcade sets one: tests and tools run uncapped).
pub fn up() -> &'static Arc<Up> {
    static U: OnceLock<Arc<Up>> = OnceLock::new();
    U.get_or_init(|| Arc::new(Up::new(0)))
}

/// Whether sending to `ip` stays on this computer or the home network (so it doesn't use the uplink): loopback,
/// private (10/8, 172.16/12, 192.168/16), link-local, IPv6 unique-local and link-local. Not CGNAT (100.64/10), which
/// leaves the house.
pub fn on_lan(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local() || v.is_unspecified(),
        IpAddr::V6(v) => {
            if let Some(m) = v.to_ipv4_mapped() {
                return on_lan(&IpAddr::V4(m));
            }
            v.is_loopback() || v.is_unspecified() || (v.segments()[0] & 0xfe00) == 0xfc00 || (v.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Whether a transport's description ("1.2.3.4:8421", "udp:[::1]:5", "wss://host/mesh") names a home-network address.
/// A host name is taken as outside.
pub fn describe_on_lan(d: &str) -> bool {
    let d = d.strip_prefix("udp:").unwrap_or(d);
    d.parse::<std::net::SocketAddr>().map(|a| on_lan(&a.ip())).unwrap_or(false)
}

// ---------------- counters per arcade and kind ----------------

/// Kinds counted per arcade at most (a peer's own kinds are its choice): past it, new ones count as "other".
const KINDS_MAX: usize = 4096;

#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct Count {
    pub out_bytes: u64,
    pub out_frames: u64,
    pub in_bytes: u64,
    pub in_frames: u64,
}

/// Bytes and frames per (arcade, kind), as sent and read on links (the sealed frame's size: what the transport carries
/// before UDP chunking and acks; mesh.udp has a path's packets).
#[derive(Default)]
pub struct Traffic {
    m: Mutex<HashMap<(String, String), Count>>,
}

/// A frame's kind as counted: its "t", and its "op" when it has one ("sh hold", "ac tip"), cut short and printable.
pub fn kind_of(head: &serde_json::Value) -> String {
    let clip = |s: &str| -> String { s.chars().filter(|c| c.is_ascii_graphic()).take(12).collect() };
    let t = clip(head["t"].as_str().unwrap_or("?"));
    match head["op"].as_str() {
        Some(op) => format!("{t} {}", clip(op)),
        None => t,
    }
}

impl Traffic {
    pub fn add(&self, peer: &str, kind: &str, out: bool, bytes: usize) {
        let peer: String = peer.chars().take(16).collect();
        let mut m = self.m.lock().unwrap();
        let key = if m.len() >= KINDS_MAX && !m.contains_key(&(peer.clone(), kind.to_string())) { (peer, "other".to_string()) } else { (peer, kind.to_string()) };
        let c = m.entry(key).or_default();
        if out {
            c.out_bytes += bytes as u64;
            c.out_frames += 1;
        } else {
            c.in_bytes += bytes as u64;
            c.in_frames += 1;
        }
    }

    pub fn snapshot(&self) -> HashMap<(String, String), Count> {
        self.m.lock().unwrap().clone()
    }
}

/// The counters of this process.
pub fn traffic() -> &'static Traffic {
    static T: OnceLock<Traffic> = OnceLock::new();
    T.get_or_init(Traffic::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_holds_bulk_to_the_rate() {
        let t0 = Instant::now();
        // 1 MB/s; bulk of 1000-byte sends offered every millisecond for 2 s: about 2 MB goes (plus the depth).
        let mut b = Bucket::new(1_000_000.0, t0);
        let mut sent = 0usize;
        for ms in 0..2000u64 {
            let now = t0 + Duration::from_millis(ms);
            for _ in 0..10 {
                if b.try_take(1000, now) {
                    sent += 1000;
                }
            }
        }
        let want = 2_000_000.0 + b.depth();
        assert!((sent as f64) <= want + 1000.0 && (sent as f64) >= 0.95 * 2_000_000.0, "sent {sent}");
    }

    #[test]
    fn control_is_never_held_but_bulk_yields_to_it() {
        let t0 = Instant::now();
        let mut b = Bucket::new(100_000.0, t0);
        // Control far over the cap: always "goes" (charge has no answer), the debt stops at DEBT_SECS.
        for _ in 0..1000 {
            b.charge(1000, t0);
        }
        assert!(b.tokens >= -100_000.0 * DEBT_SECS - 1.0);
        assert!(!b.try_take(1, t0), "bulk waits behind the control debt");
        let w = b.wait(t0);
        assert!(w > Duration::ZERO && w <= Duration::from_millis(1100), "{w:?}");
        assert!(b.try_take(1, t0 + w), "and goes once it is paid, or on its floor (BULK_FLOOR)");
    }

    #[test]
    fn bulk_keeps_its_floor_when_control_fills_the_cap() {
        let t0 = Instant::now();
        let mut b = Bucket::new(100_000.0, t0);
        let mut sent = 0usize;
        // Ten seconds of control at twice the cap, bulk trying every millisecond.
        for ms in 1..=10_000u64 {
            let now = t0 + Duration::from_millis(ms);
            b.charge(200, now);
            if b.try_take(1200, now) {
                sent += 1200;
            }
        }
        let rate = sent as f64 / 10.0;
        assert!(rate > 100_000.0 * BULK_FLOOR * 0.8 && rate < 100_000.0 * BULK_FLOOR * 1.5, "bulk went at {rate} B/s");
    }

    #[test]
    fn the_bucket_is_shallow_so_sends_are_spread() {
        let t0 = Instant::now();
        // 8 Mbit/s: at most ~25 ms of the cap at once, so a 2 MB window can't go out in one burst.
        let mut b = Bucket::new(1_000_000.0, t0);
        let mut burst = 0;
        while b.try_take(1167, t0) {
            burst += 1;
        }
        assert!(burst <= 23, "{burst} datagrams at once");
        // No cap: everything passes, nothing waits.
        let mut n = Bucket::new(0.0, t0);
        assert!((0..100_000).all(|_| n.try_take(60_000, t0)));
        assert_eq!(n.wait(t0), Duration::ZERO);
    }

    #[test]
    fn up_exempts_the_home_network_and_waits_bulk() {
        let u = Up::new(800_000); // 100 KB/s
        assert_eq!(u.cap_bits(), 800_000);
        // LAN: never held, counted apart.
        assert!((0..1000).all(|_| u.bulk(true, 60_000, Instant::now())));
        assert_eq!(u.sent_lan.load(std::sync::atomic::Ordering::Relaxed), 60_000_000);
        // WAN: once the bucket is spent, two 50 KB frames take about half a second (the second waits for the first).
        while u.bulk(false, 10_000, Instant::now()) {}
        let t = Instant::now();
        u.bulk_wait(false, 50_000, Duration::from_secs(5));
        u.bulk_wait(false, 50_000, Duration::from_secs(5));
        let e = t.elapsed();
        assert!(e >= Duration::from_millis(400) && e < Duration::from_secs(2), "{e:?}");
        assert!(u.held.load(std::sync::atomic::Ordering::Relaxed) >= 1);
        // `most` bounds the wait: the frame goes anyway.
        let t = Instant::now();
        u.bulk_wait(false, 50_000, Duration::from_millis(20));
        u.bulk_wait(false, 50_000, Duration::from_millis(20));
        assert!(t.elapsed() < Duration::from_millis(500));
        u.set_cap_bits(0);
        assert!(!u.capped() && u.wait() == Duration::ZERO);
    }

    #[test]
    fn home_addresses() {
        for a in ["127.0.0.1", "192.168.1.31", "10.8.0.3", "172.16.4.4", "169.254.1.1", "::1", "fd00::1", "fe80::2", "::ffff:192.168.1.2"] {
            assert!(on_lan(&a.parse().unwrap()), "{a}");
        }
        for a in ["156.67.28.112", "100.64.1.1", "8.8.8.8", "2001:db8::1", "::ffff:1.2.3.4"] {
            assert!(!on_lan(&a.parse().unwrap()), "{a}");
        }
        assert!(describe_on_lan("udp:192.168.1.24:5000") && describe_on_lan("127.0.0.1:8421") && describe_on_lan("[::1]:9"));
        assert!(!describe_on_lan("wss://x.example/mesh") && !describe_on_lan("1.2.3.4:8421") && !describe_on_lan("relay:abc"));
    }

    #[test]
    fn traffic_counts_per_arcade_and_kind() {
        let t = Traffic::default();
        assert_eq!(kind_of(&serde_json::json!({"t": "sh", "op": "hold"})), "sh hold");
        assert_eq!(kind_of(&serde_json::json!({"t": "mp"})), "mp");
        assert_eq!(kind_of(&serde_json::json!({"t": "a\nb c very long kind name"})), "abcverylongk");
        t.add("0123456789abcdef0011", "mp", true, 500);
        t.add("0123456789abcdef0022", "mp", true, 300);
        t.add("0123456789abcdef", "mp", false, 7);
        let s = t.snapshot();
        let c = s[&("0123456789abcdef".to_string(), "mp".to_string())];
        assert_eq!(c, Count { out_bytes: 800, out_frames: 2, in_bytes: 7, in_frames: 1 });
        // Kinds can't grow without end.
        for i in 0..(KINDS_MAX + 50) {
            t.add("p", &format!("k{i}"), false, 1);
        }
        assert!(t.snapshot().len() <= KINDS_MAX + 1);
    }
}
