//! The numbers behind a chain's status bars (docs/INITSYNC.md, "Progress bars"): each bar a
//! fraction of that step's own work with a plain state (waiting for X, running, done), a bar
//! that doesn't step back, a time left only from a steady pace, and an overall figure weighted
//! by what each step costs. The rows are built in `chains::status`; this finishes them.
use arcade_chaindb::initprog::{At, STEPS};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};

/// The init build's steps, what each cost. Coin set by sorted runs (Dogecoin to block 6,478,039
/// on a hard drive, 2026-11-30, hours): the sorted join and the rules check with the joined
/// coins covered the last 26.9 % of the blocks.
const BUILD_RUNS: [f64; 6] = [1.30, 11.13, 0.29, 0.53, 6.06, 0.10];
const RUNS_SHARE: f64 = 0.269;
/// Coin set in memory (Pepecoin to block 1,308,778 on a hard drive, 2026-11-28, minutes).
const BUILD_MEM: [f64; 6] = [29.0, 5.0, 2.4, 0.0, 0.0, 0.85];
/// What the bars call the build's steps.
const STEP_TEXT: [&str; 6] = ["put the blocks in order", "read every block", "write the transaction index", "match spends to coins", "check the rules", "write the coin set"];

/// A row counts as done when it is this near the newest block (it follows the chain: a new
/// block every minute must not turn a finished install back to "running").
const FOLLOW: u64 = 12;

/// How far through the init build: (percent, the step's row for the bar). `runs_expected`:
/// the coin set is expected not to fit in memory (known for sure only once it happens).
pub fn build(at: &At, runs_expected: bool) -> (f64, Value) {
    let i = STEPS.iter().position(|s| *s == at.step).unwrap_or(0);
    // Past the one pass with no spill: the coin set fitted.
    let runs = at.spill.is_some() || (runs_expected && i <= 1);
    let mut w = if runs { BUILD_RUNS } else { BUILD_MEM };
    if let (true, Some((left, all))) = (runs, at.spill) {
        let k = if all == 0 { 1.0 } else { left as f64 / all as f64 / RUNS_SHARE };
        w[3] *= k;
        w[4] *= k;
    }
    let frac = if at.of == 0 { 0.0 } else { (at.at as f64 / at.of as f64).min(1.0) };
    let done: f64 = w[..i].iter().sum::<f64>() + w[i] * frac;
    let pct = (done * 100.0 / w.iter().sum::<f64>()).min(99.9);
    let n = w[..=i].iter().filter(|x| **x > 0.0).count().max(1);
    let step = json!({"name": STEP_TEXT[i], "n": n, "steps": w.iter().filter(|x| **x > 0.0).count(), "at": at.at,
                      "of": if at.of == 0 { Value::Null } else { json!(at.of) }, "unit": at.unit, "pct": frac * 100.0});
    (pct, step)
}

/// A value over time (a bar's percent), for a pace that can be trusted.
#[derive(Default)]
pub struct Pace {
    q: VecDeque<(f64, f64)>,
    high: f64,
}

impl Pace {
    const WINDOW: f64 = 900.0;

    /// Note the value at `t` seconds. A value far back (a rebuild) starts over.
    pub fn push(&mut self, t: f64, v: f64) {
        if self.q.back().is_some_and(|b| v < b.1) {
            self.q.clear();
        }
        if self.q.back().is_none_or(|b| t - b.0 >= 5.0) {
            self.q.push_back((t, v));
        }
        while self.q.len() > 2 && self.q.front().is_some_and(|f| t - f.0 > Self::WINDOW) {
            self.q.pop_front();
        }
    }

    /// Per second over the last quarter hour, only when it can be trusted: two minutes of
    /// samples or more, moving, and the older and the newer half within 2x of each other.
    pub fn rate(&self) -> Option<f64> {
        let (a, b) = (*self.q.front()?, *self.q.back()?);
        if self.q.len() < 4 || b.0 - a.0 < 120.0 || b.1 <= a.1 {
            return None;
        }
        let m = self.q[self.q.len() / 2];
        let (r1, r2) = ((m.1 - a.1) / (m.0 - a.0).max(1.0), (b.1 - m.1) / (b.0 - m.0).max(1.0));
        (r1 > 0.0 && r2 > 0.0 && r1 / r2 < 2.0 && r2 / r1 < 2.0).then(|| (b.1 - a.1) / (b.0 - a.0))
    }

    /// Seconds until `v` reaches 100 at the trusted pace.
    pub fn eta(&self, v: f64) -> Option<u64> {
        self.rate().map(|r| ((100.0 - v).max(0.0) / r) as u64)
    }

    /// The value to show: a small step back (a total that grew: new blocks, a new peer height)
    /// holds where it was; a big one (a rebuild, a reorg) is shown as it is.
    pub fn hold(&mut self, v: f64) -> f64 {
        self.high = if v < self.high && self.high - v < 1.0 { self.high } else { v };
        self.high
    }
}

/// Bars remembered between status reads: chain/row name.
pub type Memory = HashMap<String, Pace>;

pub struct Ctx<'a> {
    pub key: &'a str,
    /// The init install's rows are among the stages.
    pub init_active: bool,
    /// The chain was installed by an init that is done.
    pub init_done: bool,
    /// Seconds on a steady clock.
    pub now: f64,
}

/// (group, weight inside the group) of a row for the overall figure. Groups keep the figure
/// steady while rows come and go (the address build's one row turns into seven, then back).
fn group(s: &Value) -> (String, f64) {
    let name = s["name"].as_str().unwrap_or("");
    let g = |g: &str, w: f64| (g.to_string(), w);
    match name {
        "Init · headers" => g("init", 7.0),
        "Init · blocks" => g("init", 0.6),
        "Init · build" => g("init", 19.4),
        "Headers" => g("chain", 0.1),
        "Blocks" | "Coins" => g("chain", 1.0),
        "Addresses · collect" => g("addresses", 0.0),
        "Index init · extract" => g("ord", 4.0),
        "Index init · ord" => g("ord", 3.0),
        "Index files · ord" => g("ord", 0.5),
        n if n.starts_with("Addresses · 1") => g("addresses", 4.0),
        n if n.starts_with("Addresses · ") || n == "Index files · addresses" => g("addresses", 0.67),
        "Addresses" => g("addresses", 1.0),
        _ => match s["group"].as_str() {
            Some(x) => g(x, 0.1),
            None => g(name, 1.0),
        },
    }
}

/// What a group weighs in the overall figure: hours on the Dogecoin install above where they
/// were measured (the init 27, the catch-up after it 1.5), estimates for the rest (the address
/// and ord builds had not finished when this was written).
fn group_weight(g: &str, init: bool) -> f64 {
    match g {
        "init" => 27.0,
        "chain" => if init { 1.5 } else { 27.0 },
        "addresses" | "ord" => 8.0,
        _ => 0.3,
    }
}

/// The overall percent: each group's rows by their weights, the groups by theirs.
pub fn overall(stages: &[Value], init_done: bool) -> f64 {
    let mut groups: Vec<(String, f64, f64)> = Vec::new();
    for s in stages.iter().filter(|s| s["info"] != true) {
        let (g, w) = group(s);
        let p = s["pct"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0);
        match groups.iter_mut().find(|x| x.0 == g) {
            Some(x) => (x.1, x.2) = (x.1 + w * p, x.2 + w),
            None => groups.push((g, w * p, w)),
        }
    }
    let init = init_done || groups.iter().any(|g| g.0 == "init");
    if init_done && !groups.iter().any(|g| g.0 == "init") {
        groups.push(("init".into(), 100.0, 1.0));
    }
    let (mut sum, mut total) = (0.0, 0.0);
    for (g, wp, w) in groups.iter().filter(|g| g.2 > 0.0) {
        let gw = group_weight(g, init);
        sum += gw * wp / w;
        total += gw;
    }
    // Every group done is 100, exactly: the weights (0.3, 1.5, ...) aren't exact in binary, so the
    // sum can land a hair under (2026-12-06: Junkcoin, every row at 100, read 99.99999999999999,
    // and the app's whole-percent line showed "99%").
    let counted = groups.iter().filter(|g| g.2 > 0.0);
    if total > 0.0 && counted.clone().count() > 0 && counted.clone().all(|(_, wp, w)| wp / w >= 100.0 - 1e-9) {
        return 100.0;
    }
    if total == 0.0 { 0.0 } else { (sum / total).min(100.0) }
}

/// Finish the rows: each one's `state` ("waiting", "running", "done"), the bar held from
/// stepping back, `eta_secs` at a trusted pace, `current` on the row being worked on. Returns
/// (overall percent, seconds left for the whole when its pace can be trusted).
pub fn finish(stages: &mut [Value], cx: &Ctx, mem: &mut Memory) -> (f64, Option<u64>) {
    for s in stages.iter_mut().filter(|s| s["info"] != true) {
        let name = s["name"].as_str().unwrap_or("").to_string();
        let mut pct = s["pct"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0);
        // Following the newest blocks counts as done.
        if s["follows"] == true && !cx.init_active {
            if let (Some(at), Some(of)) = (s["at"].as_u64(), s["of"].as_u64()) {
                if at > 0 && of.saturating_sub(at) <= FOLLOW && s["state"] != "waiting" {
                    pct = 100.0;
                    s["state"] = json!("done");
                }
            }
        }
        let state = match s["state"].as_str() {
            Some(x) => x.to_string(),
            None if pct >= 100.0 => "done".into(),
            None if pct > 0.0 => "running".into(),
            None => "waiting".into(),
        };
        let pace = mem.entry(format!("{}/{name}", cx.key)).or_default();
        match state.as_str() {
            "done" => pct = 100.0,
            // (A waiting row has no part done to show: its number would be of something else.)
            "waiting" => pct = 0.0,
            _ => pct = pace.hold(pct.min(99.9)),
        }
        pace.push(cx.now, pct);
        if state == "running" {
            if let Some(eta) = pace.eta(pct) {
                s["eta_secs"] = json!(eta);
            }
        }
        if let (true, Some(o)) = (state != "waiting", s.as_object_mut()) {
            o.remove("waiting_for");
        }
        s["pct"] = json!(pct);
        s["state"] = json!(state);
    }
    // The step being worked on: the first one running, else the first not done.
    let cur = stages.iter().position(|s| s["info"] != true && s["quiet"] != true && s["state"] == "running");
    let cur = cur.or_else(|| stages.iter().position(|s| s["info"] != true && s["quiet"] != true && s["state"] != "done"));
    if let Some(s) = cur.and_then(|i| stages.get_mut(i)) {
        s["current"] = json!(true);
    }
    let pace = mem.entry(format!("{}/", cx.key)).or_default();
    let all = pace.hold(overall(stages, cx.init_done));
    pace.push(cx.now, all);
    (all, if all < 100.0 { pace.eta(all) } else { None })
}

/// [`finish`] with this process's memory and clock.
pub fn finish_live(stages: &mut [Value], key: &str, init_active: bool, init_done: bool) -> (f64, Option<u64>) {
    static MEM: std::sync::Mutex<Option<(std::time::Instant, Memory)>> = std::sync::Mutex::new(None);
    let mut g = MEM.lock().unwrap();
    let (t0, mem) = g.get_or_insert_with(|| (std::time::Instant::now(), Memory::new()));
    finish(stages, &Ctx { key, init_active, init_done, now: t0.elapsed().as_secs_f64() }, mem)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(step: &'static str, at: u64, of: u64, spill: Option<(u64, u64)>) -> At {
        At { step, at, of, unit: "blocks", spill }
    }

    #[test]
    fn the_build_bar_moves_inside_every_step_and_never_back() {
        // The Dogecoin install: 6,478,039 blocks, the coin set to sorted runs at block 4,735,511.
        let n = 6_478_039u64;
        let spill = Some((n - 4_735_511, n));
        let mut walk: Vec<At> = Vec::new();
        for k in 0..=10 {
            walk.push(at("main", n * k / 10, n, None));
        }
        for k in 0..=10 {
            walk.push(at("pass", n * k / 10, n, if k >= 8 { spill } else { None }));
        }
        walk.push(At { step: "txs", at: 200_000_000, of: 0, unit: "rows", spill });
        for k in 0..=4 {
            walk.push(at("join", k, 4, spill));
        }
        for k in 0..=10 {
            walk.push(at("rules", 1_742_528 * k / 10, 1_742_528, spill));
        }
        walk.push(at("coins", 202_008_597, 202_008_597, spill));
        let mut last = -1.0;
        let mut seen = std::collections::BTreeSet::new();
        for a in &walk {
            let (p, step) = build(a, true);
            assert!(p >= last - 0.5, "{a:?}: {p} after {last}");
            assert!(p <= 99.9);
            last = last.max(p);
            seen.insert((p * 10.0) as u64);
            assert_eq!(step["steps"], 6);
        }
        assert!(seen.len() > 30, "many positions, not four: {}", seen.len());
        // Where the old bar said 25 % for eleven hours (half way through the one pass).
        let (p, step) = build(&at("pass", 500, 1000, None), true);
        assert!((34.0..36.0).contains(&p), "{p}");
        assert_eq!((step["n"].as_u64(), step["name"].as_str(), step["pct"].as_f64()), (Some(2), Some("read every block"), Some(50.0)));
        // By the measured hours: the pass done at 12.43 h of 19.41 h.
        let (p, _) = build(&at("txs", 0, 0, spill), true);
        assert!((p - 12.43 * 100.0 / 19.41).abs() < 0.2, "{p}");
    }

    #[test]
    fn a_coin_set_in_memory_has_four_steps() {
        let (p, step) = build(&at("main", 500, 1000, None), false);
        assert!((p - 14.5 * 100.0 / 37.25).abs() < 0.01, "{p}");
        assert_eq!((step["n"].as_u64(), step["steps"].as_u64()), (Some(1), Some(4)));
        // Expected to spill, but it fitted: past the pass the memory figures count.
        let (p, step) = build(&at("coins", 0, 10, None), true);
        assert!(p > 97.0, "{p}");
        assert_eq!((step["n"].as_u64(), step["steps"].as_u64()), (Some(4), Some(4)));
    }

    #[test]
    fn a_pace_is_given_only_when_steady() {
        let mut p = Pace::default();
        for i in 0..5 {
            p.push(i as f64 * 20.0, 10.0 + i as f64);
            assert_eq!(p.rate(), None, "under two minutes of samples");
        }
        for i in 5..=10 {
            p.push(i as f64 * 20.0, 10.0 + i as f64);
        }
        assert!((p.rate().unwrap() - 0.05).abs() < 1e-9);
        assert!((1599..=1600).contains(&p.eta(20.0).unwrap()));
        // Closer than 5 s to the last sample: not taken.
        p.push(201.0, 50.0);
        assert!((p.rate().unwrap() - 0.05).abs() < 1e-9);
        // A burst (the newer half over 2x the older): no pace.
        p.push(400.0, 80.0);
        assert_eq!(p.rate(), None);
        // Standing still: none either.
        let mut s = Pace::default();
        for i in 0..20 {
            s.push(i as f64 * 30.0, 16.6);
        }
        assert_eq!(s.rate(), None);
        // Old samples leave the window.
        for i in 0..100 {
            s.push(600.0 + i as f64 * 30.0, 16.6 + i as f64 * 0.01);
        }
        assert!(s.q.front().unwrap().0 >= 600.0 + 99.0 * 30.0 - Pace::WINDOW - 30.0);
        assert!(s.rate().is_some());
    }

    #[test]
    fn a_bar_holds_a_small_step_back_and_shows_a_big_one() {
        let mut p = Pace::default();
        assert_eq!(p.hold(40.0), 40.0);
        assert_eq!(p.hold(39.5), 40.0, "the total grew a little");
        assert_eq!(p.hold(40.2), 40.2);
        assert_eq!(p.hold(3.0), 3.0, "a rebuild");
    }

    /// The Dogecoin install's rows at hour 33.7 (2026-11-30), as the builders now hand them over.
    fn doge_rows() -> Vec<Value> {
        let top = 6_479_817u64;
        let mut v = vec![
            json!({"name": "Source", "pct": 100.0, "info": true}),
            json!({"name": "Headers", "pct": 99.99998, "at": top - 1, "of": top, "follows": true}),
            json!({"name": "Blocks", "pct": 99.99995, "at": top - 3, "of": top, "follows": true}),
            json!({"name": "Coins", "pct": 99.99995, "at": top - 3, "of": top, "follows": true}),
            json!({"name": "Index init · extract", "pct": 71.41, "at": 4_626_000, "of": 6_478_039, "state": "running"}),
            json!({"name": "Index init · ord", "pct": 0.0, "at": 0, "of": 1_877_040, "state": "waiting", "waiting_for": "Index init · extract"}),
            json!({"name": "Index files · addresses", "pct": 0.0, "at": 0, "of": 6_400_000, "state": "waiting"}),
            json!({"name": "Addresses · collect", "pct": 99.99995, "at": top - 3, "of": top, "follows": true}),
            json!({"name": "Addresses · 1 sort the log", "pct": 71.41, "at": 4_626_000, "of": 6_478_039, "state": "running"}),
        ];
        for (i, n) in ["2 address history", "3 spends", "4 address coins", "5 transaction index", "6 clear the log"].iter().enumerate() {
            v.push(json!({"name": format!("Addresses · {n}"), "pct": 0.0, "state": "waiting", "waiting_for": format!("Addresses · step {}", i + 1)}));
        }
        for (n, at) in [("Messages", 6_425_846u64), ("Arcade ledger", 6_425_836), ("Profiles", 6_425_814)] {
            v.push(json!({"name": n, "pct": (at - 6_414_999) as f64 * 100.0 / 64_818.0, "at": at, "of": top, "from": 6_415_000, "follows": true}));
        }
        for n in ["Ord index", "Names", "Maps", "DRC-20 tokens"] {
            v.push(json!({"name": n, "group": "ord", "pct": 5.3e-5, "at": 4_599_999, "of": top, "state": "waiting", "waiting_for": "Index init · ord", "follows": true}));
        }
        v.push(json!({"name": "Collections", "group": "ord", "pct": 0.0, "state": "waiting", "waiting_for": "Ord index"}));
        v.push(json!({"name": "DogeFeed", "pct": 1.52, "at": 6_302_740, "of": top, "from": 6_300_000, "follows": true}));
        v
    }

    #[test]
    fn the_dogecoin_install_at_hour_33() {
        let mut rows = doge_rows();
        let mut mem = Memory::new();
        let cx = |now| Ctx { key: "doge", init_active: false, init_done: true, now };
        let (all, eta) = finish(&mut rows, &cx(0.0), &mut mem);
        let row = |rows: &[Value], n: &str| rows.iter().find(|s| s["name"] == n).cloned().unwrap();
        // At the tip: done, however many blocks came in the last minute.
        for n in ["Headers", "Blocks", "Coins", "Addresses · collect"] {
            assert_eq!((row(&rows, n)["state"].as_str(), row(&rows, n)["pct"].as_f64()), (Some("done"), Some(100.0)), "{n}");
        }
        // The row being worked on is the extract, not Blocks whenever a block arrives.
        assert_eq!(rows.iter().filter(|s| s["current"] == true).map(|s| s["name"].as_str().unwrap()).collect::<Vec<_>>(), ["Index init · extract"]);
        // Waiting rows say for what, at 0 %.
        let ord = row(&rows, "Ord index");
        assert_eq!((ord["state"].as_str(), ord["pct"].as_f64(), ord["waiting_for"].as_str()), (Some("waiting"), Some(0.0), Some("Index init · ord")));
        assert_eq!(row(&rows, "Messages")["state"], "running");
        assert!(row(&rows, "Messages").get("waiting_for").is_none());
        // The init's 27 h and the catch-up are behind it; the address and ord builds are about a third in.
        assert!((75.0..76.5).contains(&all), "{all}");
        assert_eq!(eta, None, "no pace yet");
        // Half an hour on at a steady pace: a time left, and nothing stepped back.
        let mut last = all;
        for i in 1..=60u64 {
            for s in rows.iter_mut() {
                if s["name"].as_str().unwrap().starts_with("Index init · extract") || s["name"] == "Addresses · 1 sort the log" {
                    s["pct"] = json!(71.41 + i as f64 * 0.05);
                    s["state"] = json!("running");
                }
                // A new block: the plain rows fall a block or two behind again.
                if s["follows"] == true && s["state"] == "done" {
                    s["of"] = json!(6_479_817 + i);
                    s["at"] = json!(6_479_817 + i - (i % 3));
                    s["pct"] = json!(99.9999);
                    s.as_object_mut().unwrap().remove("state");
                }
                s.as_object_mut().unwrap().remove("current");
            }
            let (all, _) = finish(&mut rows, &cx(i as f64 * 30.0), &mut mem);
            assert!(all >= last, "{all} after {last}");
            last = all;
            assert_eq!(row(&rows, "Blocks")["state"], "done");
            assert_eq!(rows.iter().filter(|s| s["current"] == true).count(), 1);
        }
        let x = row(&rows, "Index init · extract");
        let left = x["eta_secs"].as_u64().unwrap();
        // 25.59 points left at 0.05 a 30 s.
        assert!((15_000..15_800).contains(&left), "{left}");
        let (_, eta) = finish(&mut rows, &cx(1830.0), &mut mem);
        assert!(eta.is_some());
    }

    #[test]
    fn the_overall_figure_weighs_the_steps_by_their_cost() {
        // An init install half way through its build: headers 7 h + blocks 0.6 h + half of 19.4 h, of
        // 27 h; the rest (1.5 + 8 + 0.3) not begun.
        let rows = vec![
            json!({"name": "Init · headers", "pct": 100.0}),
            json!({"name": "Init · blocks", "pct": 100.0}),
            json!({"name": "Init · build", "pct": 50.0}),
            json!({"name": "Headers", "pct": 100.0, "quiet": true}),
            json!({"name": "Blocks", "pct": 0.0, "quiet": true}),
            json!({"name": "Coins", "pct": 0.0, "quiet": true}),
            json!({"name": "Addresses", "pct": 0.0}),
            json!({"name": "Messages", "pct": 0.0}),
        ];
        let init = (7.0 + 0.6 + 9.7) / 27.0 * 100.0;
        let want = (27.0 * init + 1.5 * (0.1 * 100.0 / 2.1) + 0.0) / (27.0 + 1.5 + 8.0 + 0.3);
        assert!((overall(&rows, false) - want).abs() < 1e-9);
        // Done, its rows gone: the init still counts as done work.
        let after = vec![json!({"name": "Blocks", "pct": 100.0}), json!({"name": "Coins", "pct": 100.0}), json!({"name": "Addresses", "pct": 0.0})];
        assert!((overall(&after, true) - 28.5 * 100.0 / 36.5).abs() < 1e-9);
        // A plain sync: the blocks are the work.
        assert!((overall(&after, false) - 27.0 * 100.0 / 35.0).abs() < 1e-9);
        assert_eq!(overall(&[], false), 0.0);
    }

    #[test]
    fn every_row_done_is_exactly_100() {
        // Junkcoin's rows after its init install (2026-12-06): read 99.99999999999999, shown "99%".
        let names = ["Source", "Headers", "Blocks", "Coins", "MWEB roots", "Addresses", "Arcade ledger", "Profiles"];
        let rows: Vec<Value> = names.iter().map(|n| json!({"name": n, "pct": 100.0})).collect();
        assert_eq!(overall(&rows, true), 100.0);
        assert_eq!(overall(&rows, false), 100.0);
        // Every set of done rows, whichever rows a chain has.
        let more = ["Init · headers", "Init · blocks", "Init · build", "Addresses · 1 sort the log", "Addresses · collect", "Index init · ord", "Messages", "Names"];
        let all: Vec<&str> = names.iter().chain(more.iter()).copied().collect();
        for mask in 1u32..(1 << all.len()) {
            let rows: Vec<Value> = (0..all.len()).filter(|i| mask & (1 << i) != 0).map(|i| json!({"name": all[i], "pct": 100.0})).collect();
            assert_eq!(overall(&rows, true), 100.0, "{rows:?}");
        }
        // One row a hair short is not done.
        let mut short = rows.clone();
        short[4]["pct"] = json!(99.9);
        assert!(overall(&short, true) < 100.0);
    }
}
