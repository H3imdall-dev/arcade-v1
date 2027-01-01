//! Check a stored chain's history against its consensus rules, read only (`rules::replay`: the
//! same check a block passes when it is connected). Scripts are run in every block (as Core with
//! -assumevalid=0) unless `assume` is given. Blocks pruned here without a sealed reader are
//! counted, not checked: inside a running arcade use the `chains.check_rules` command instead.
//!   cargo run --release -p arcade-chaindb --example rulereplay -- <chain> <chain.mdbx> [from] [to] [threads] [assume]
use arcade_chain::params::by_key;
use arcade_chaindb::rules::{replay, Report};
use arcade_chaindb::ChainDb;
use std::sync::atomic::AtomicBool;

fn line(r: &Report) -> String {
    format!("to {}: {} blocks checked ({} txs, {} inputs), {} paying the whole reward, {} without a body here, {} with an unreadable spent coin, {} BROKEN",
        r.done_to, r.checked, r.txs, r.inputs, r.full_reward, r.no_body, r.no_coin, r.broken_count)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = by_key(&a[1]).expect("chain");
    let db = ChainDb::open_readonly(&a[2]).expect("open read only");
    let tip = db.tip(p.chain_no).unwrap().expect("no blocks").height;
    let from: u32 = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let to: u32 = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(tip).min(tip);
    let threads: usize = a.get(5).and_then(|s| s.parse().ok()).unwrap_or(2).max(1);
    let all = a.get(6).map(|s| s != "assume").unwrap_or(true);
    println!("{}: {from}..={to} on {threads} threads, scripts {}; value rules {}, block rules {}", p.key,
        if all { "in every block" } else { "above the newest checkpoint" }, p.value_rules.is_some(), p.block_rules.is_some());
    let t = std::time::Instant::now();
    let r = replay(&db, p, from, to, threads, all, &AtomicBool::new(false), &|r| println!("[{:?}] {}", t.elapsed(), line(r)));
    println!("done in {:?}: {}", t.elapsed(), line(&r));
    for (h, hash, why) in r.broken.iter().take(20) {
        println!("  BROKEN {h} {hash}: {why}");
    }
    // Bitcoin Cash: ABLA's limits over the range, the closest a block came to its limit, and the state at the end
    // against the one stored by connecting the blocks (none for a chain connected by an earlier release).
    if let Some((limits, end)) = db.abla_limits(p, from, to).unwrap() {
        let (mut known, mut lo, mut hi, mut closest) = (0u64, u64::MAX, 0u64, (0f64, 0u32, 0u64, 0u64));
        for (i, l) in limits.iter().enumerate() {
            let Some(l) = *l else { continue };
            let h = from + i as u32;
            known += 1;
            (lo, hi) = (lo.min(l), hi.max(l));
            let size = db.hash_at(p.chain_no, h).unwrap().and_then(|x| db.block_raw(p.chain_no, &x).unwrap()).map_or(0, |b| b.len() as u64);
            if size as f64 / l as f64 > closest.0 {
                closest = (size as f64 / l as f64, h, size, l);
            }
        }
        println!("ABLA: {known} of {} limits known, from {lo} to {hi} bytes; fullest block {} at {} bytes of {} ({:.2}%)",
            limits.len(), closest.1, closest.2, closest.3, 100.0 * closest.0);
        println!("ABLA state at {to}: {end:?}");
        // Faster blocks: the last 600-tick block is the first whose median time past reaches the activation time.
        let sched = arcade_chain::fastblocks::schedule(p.key);
        if let (Some(a), Some(t)) = (sched.last_slow, arcade_chain::fastblocks::activation_time(p.key)) {
            let mtp = |h: u32| db.median_time_past(p.chain_no, h).unwrap();
            println!("faster blocks after {a}: median time past at {} {:?}, at {a} {:?}, activation {t} ({})", a - 1, mtp(a - 1), mtp(a),
                if mtp(a - 1).is_some_and(|x| x < t) && mtp(a).is_some_and(|x| x >= t) { "the first to reach it" } else { "NOT the first to reach it" });
        }
        match db.abla_row(p.chain_no).unwrap() {
            Some((h, id, st)) => println!("stored ABLA row: height {h} {id} {st:?}{}", if h == to && Some(st) == end { " (the same)" } else { "" }),
            None => println!("no stored ABLA row (blocks connected before it was kept)"),
        }
    }
}
