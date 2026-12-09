//! The upload cap and who takes the bandwidth (2026-12-09: a fully synced home arcade sent 2.4-2.9 MiB/s without end,
//! and the other machines on its router lost their pings until its cable was pulled). The cap itself is
//! arcade_mesh::pace: one token bucket over every UDP path and TCP/WebSocket link (lending, serving and relaying go
//! over those too); small control frames and acks are never held, bulk waits, and traffic to this computer or the
//! home network isn't held to it.
//!
//! One setting, kept in `<home>/upload` (megabits a second; 0 = no cap), read at start and changed from Options
//! (`mesh.upload_set`). ARCADE_UPLOAD_MBIT, when set, decides it instead (servers, test networks).
//!
//! `mesh.traffic`: bytes and frames per linked arcade and per frame kind, both ways, over the last minute and since
//! the start, so an operator can see what goes where.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The cap a home arcade starts with: 8 Mbit/s (1 MB/s), well under the upload of most home connections that run an
/// arcade at all, and a lender's blocks still go at ~1 MB/s. Servers set it higher or off.
pub const DEFAULT_MBIT: f64 = 8.0;
/// The highest cap that can be set (more is "no cap").
pub const MAX_MBIT: f64 = 100_000.0;
/// How often the counters are sampled, and how many samples make "the last minute".
const SAMPLE_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
const SAMPLES: usize = 7;

static HOME: OnceLock<PathBuf> = OnceLock::new();

fn file(home: &Path) -> PathBuf {
    home.join("upload")
}

fn from_env() -> Option<f64> {
    std::env::var("ARCADE_UPLOAD_MBIT").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|m| m.is_finite() && *m >= 0.0)
}

/// The cap kept in `home` (the default when none is kept).
pub fn kept(home: &Path) -> f64 {
    kept_file(home).unwrap_or(DEFAULT_MBIT)
}

/// The cap written in `home/upload`, if any (below 0.25 counts as 0.25, as mesh.upload_set allows no less).
fn kept_file(home: &Path) -> Option<f64> {
    std::fs::read_to_string(file(home)).ok().and_then(|s| s.trim().parse::<f64>().ok()).filter(|m| m.is_finite() && *m >= 0.0).map(|m| if m > 0.0 { m.max(0.25) } else { 0.0 })
}

/// A relay forwards other arcades' links (16 KB pieces, bulk): under the home default its relayed links would stall.
/// So an arcade that relays has no cap unless one was set (Options, or ARCADE_UPLOAD_MBIT). Called as the relay
/// setting is read (crate::relaysvc::round).
pub fn relay_default(relaying: bool) {
    let Some(home) = HOME.get() else { return };
    if from_env().is_some() || kept_file(home).is_some() {
        return;
    }
    let want = if relaying { 0.0 } else { DEFAULT_MBIT };
    if (cap_mbit() - want).abs() > 1e-9 {
        apply(want);
    }
}

fn apply(mbit: f64) {
    arcade_mesh::pace::up().set_cap_bits((mbit.min(MAX_MBIT) * 1_000_000.0).round() as u64);
}

/// At start: the kept cap (or ARCADE_UPLOAD_MBIT) in force, and the sampler for `mesh.traffic`'s last minute.
pub fn start(home: &Path) {
    let _ = HOME.set(home.to_path_buf());
    apply(from_env().unwrap_or_else(|| kept(home)));
    let _ = std::thread::Builder::new().name("traffic sampler".into()).spawn(|| loop {
        sample();
        std::thread::sleep(SAMPLE_EVERY);
    });
}

/// What the counters said at one moment.
struct Sample {
    at: Instant,
    wan: u64,
    lan: u64,
    held: u64,
    kinds: HashMap<(String, String), arcade_mesh::pace::Count>,
}

fn samples() -> &'static Mutex<VecDeque<Sample>> {
    static S: OnceLock<Mutex<VecDeque<Sample>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

fn now_sample() -> Sample {
    use std::sync::atomic::Ordering::Relaxed;
    let up = arcade_mesh::pace::up();
    Sample { at: Instant::now(), wan: up.sent_wan.load(Relaxed), lan: up.sent_lan.load(Relaxed), held: up.held.load(Relaxed), kinds: arcade_mesh::pace::traffic().snapshot() }
}

fn sample() {
    let mut s = samples().lock().unwrap();
    s.push_back(now_sample());
    while s.len() > SAMPLES {
        s.pop_front();
    }
}

fn mbit(bytes: u64, secs: f64) -> f64 {
    if secs <= 0.0 {
        return 0.0;
    }
    (bytes as f64 * 8.0 / secs / 1e6 * 100.0).round() / 100.0
}

fn cap_mbit() -> f64 {
    arcade_mesh::pace::up().cap_bits() as f64 / 1e6
}

/// mesh.upload: the cap, what went out over the last minute (over the uplink and to the home network) and since the
/// start, and how often bulk waited for the cap.
pub fn status() -> Value {
    let now = now_sample();
    let old = samples().lock().unwrap().front().map(|s| (s.at, s.wan, s.lan, s.held));
    let (secs, wan, lan, held) = match old {
        Some((at, w, l, h)) => (now.at.duration_since(at).as_secs_f64(), now.wan.saturating_sub(w), now.lan.saturating_sub(l), now.held.saturating_sub(h)),
        None => (0.0, 0, 0, 0),
    };
    let cap = cap_mbit();
    json!({
        "cap_mbit": cap,
        "capped": cap > 0.0,
        "default_mbit": DEFAULT_MBIT,
        "from_env": from_env().is_some(),
        "kept_mbit": HOME.get().map(|h| kept(h)),
        "last_secs": secs.round(),
        "sent_mbit": mbit(wan, secs),
        "sent_lan_mbit": mbit(lan, secs),
        "held": held,
        "wait_ms": arcade_mesh::pace::up().wait().as_millis() as u64,
        "total": {"sent_mb": now.wan / 1_000_000, "sent_lan_mb": now.lan / 1_000_000, "held": now.held},
        "note": "Control traffic (acks, keepalives, pings, ARCADE tips and proofs, any frame up to 4.4 KB) is never held; bulk (blocks, copies, large notices) waits for the cap. Traffic to this computer and the home network is not held. 0 = no cap.",
    })
}

/// mesh.upload_set {mbit}: the cap in megabits a second (0: none), kept for the next start and in force now.
pub fn set(req: &Value) -> Result<Value, String> {
    let m = req.get("mbit").and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))).ok_or("mbit required: megabits a second, 0 = no cap")?;
    if !m.is_finite() || m < 0.0 || m > MAX_MBIT {
        return Err(format!("mbit: 0 (no cap) to {MAX_MBIT}"));
    }
    // Below a quarter megabit the mesh's own control traffic is over the cap and nothing bulk would ever go.
    if m > 0.0 && m < 0.25 {
        return Err("mbit: at least 0.25 (or 0 for no cap)".into());
    }
    let home = HOME.get().ok_or("the arcade hasn't started yet")?;
    std::fs::write(file(home), format!("{m}")).map_err(|e| e.to_string())?;
    let mut v;
    if from_env().is_some() {
        v = status();
        v["note"] = json!("kept for the next start without ARCADE_UPLOAD_MBIT; that setting decides the cap now");
    } else {
        apply(m);
        v = status();
    }
    v["set_mbit"] = json!(m);
    Ok(v)
}

/// mesh.traffic: per linked arcade (by node id prefix, with its @tag when known) and per frame kind, what went out and
/// came in over the last minute (rates) and since the start (totals), biggest first. `peer`: only the arcades whose
/// id or @tag starts with it.
pub fn traffic(node: &crate::node::Node, req: &Value) -> Value {
    let now = now_sample();
    let old = samples().lock().unwrap().front().map(|s| (s.at, s.kinds.clone()));
    let (secs, before) = match old {
        Some((at, k)) => (now.at.duration_since(at).as_secs_f64(), k),
        None => (0.0, HashMap::new()),
    };
    // Full ids of the arcades linked now, for their @tags.
    let full: Vec<String> = node.links.lock().unwrap().values().map(|l| l.node_id.clone()).collect();
    let tag = |p: &str| full.iter().find(|f| f.starts_with(p)).and_then(|f| crate::meshview::tag_of(f));
    let want = req.get("peer").and_then(Value::as_str).map(|s| s.trim().trim_start_matches('@').to_lowercase()).filter(|s| !s.is_empty());
    #[derive(Default)]
    struct Agg {
        out_1m: u64,
        in_1m: u64,
        out: u64,
        inn: u64,
        kinds: Vec<Value>,
    }
    let mut per: BTreeMap<String, Agg> = BTreeMap::new();
    let mut kinds_all: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for ((peer, kind), c) in &now.kinds {
        let b = before.get(&(peer.clone(), kind.clone())).copied().unwrap_or_default();
        let (o1, i1) = (c.out_bytes.saturating_sub(b.out_bytes), c.in_bytes.saturating_sub(b.in_bytes));
        let a = per.entry(peer.clone()).or_default();
        a.out_1m += o1;
        a.in_1m += i1;
        a.out += c.out_bytes;
        a.inn += c.in_bytes;
        let k = kinds_all.entry(kind.clone()).or_default();
        k.0 += o1;
        k.1 += i1;
        a.kinds.push(json!({"kind": kind, "out_kbps": kbps(o1, secs), "in_kbps": kbps(i1, secs),
            "out_frames_1m": c.out_frames.saturating_sub(b.out_frames), "in_frames_1m": c.in_frames.saturating_sub(b.in_frames),
            "out_mb": mb(c.out_bytes), "in_mb": mb(c.in_bytes)}));
    }
    let mut peers: Vec<(u64, Value)> = per
        .into_iter()
        .filter(|(p, _)| !p.is_empty())
        .filter_map(|(p, mut a)| {
            let t = tag(&p);
            if let Some(w) = &want {
                if !p.starts_with(w.as_str()) && !t.as_deref().is_some_and(|t| t.to_lowercase().starts_with(w.as_str())) {
                    return None;
                }
            }
            a.kinds.sort_by(|x, y| rate(y).partial_cmp(&rate(x)).unwrap_or(std::cmp::Ordering::Equal));
            a.kinds.retain(|k| k["out_mb"].as_f64().unwrap_or(0.0) + k["in_mb"].as_f64().unwrap_or(0.0) > 0.0 || rate(k) > 0.0);
            let v = json!({"peer": p, "tag": t, "linked": full.iter().any(|f| f.starts_with(&p)),
                "out_kbps": kbps(a.out_1m, secs), "in_kbps": kbps(a.in_1m, secs), "out_mb": mb(a.out), "in_mb": mb(a.inn), "kinds": a.kinds});
            Some((a.out_1m + a.in_1m, v))
        })
        .collect();
    peers.sort_by(|a, b| b.0.cmp(&a.0));
    let mut kinds: Vec<Value> = kinds_all.into_iter().map(|(k, (o, i))| json!({"kind": k, "out_kbps": kbps(o, secs), "in_kbps": kbps(i, secs)})).collect();
    kinds.sort_by(|x, y| rate(y).partial_cmp(&rate(x)).unwrap_or(std::cmp::Ordering::Equal));
    kinds.retain(|k| rate(k) > 0.0);
    json!({
        "last_secs": secs.round(),
        "upload": status(),
        "kinds": kinds,
        "peers": peers.into_iter().map(|p| p.1).collect::<Vec<_>>(),
        "note": "Frame bytes as each link sends and reads them (sealed, before UDP chunking; acks and resends are in mesh.udp's packets). kbps = kilobytes a second over the last minute; mb = megabytes since the start.",
    })
}

fn rate(v: &Value) -> f64 {
    v["out_kbps"].as_f64().unwrap_or(0.0) + v["in_kbps"].as_f64().unwrap_or(0.0)
}

fn kbps(bytes: u64, secs: f64) -> f64 {
    if secs <= 0.0 {
        return 0.0;
    }
    (bytes as f64 / secs / 1000.0 * 10.0).round() / 10.0
}

fn mb(bytes: u64) -> f64 {
    (bytes as f64 / 1e6 * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_is_kept_and_checked() {
        let d = std::env::temp_dir().join(format!("arcade-upload-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(kept(&d), DEFAULT_MBIT, "a fresh install starts at the default");
        std::fs::write(file(&d), "2.5").unwrap();
        assert_eq!(kept(&d), 2.5);
        std::fs::write(file(&d), "junk").unwrap();
        assert_eq!(kept(&d), DEFAULT_MBIT);
        std::fs::write(file(&d), "0").unwrap();
        assert_eq!(kept(&d), 0.0, "0 = no cap, kept as such");
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(mbit(1_000_000, 8.0), 1.0);
        assert_eq!(kbps(25_000, 10.0), 2.5);
        assert_eq!(kbps(1, 0.0), 0.0);
    }

    #[test]
    fn set_refuses_what_makes_no_sense() {
        for bad in [json!({}), json!({"mbit": -1}), json!({"mbit": 0.1}), json!({"mbit": "x"}), json!({"mbit": 1e9})] {
            assert!(set(&bad).is_err(), "{bad}");
        }
    }
}
