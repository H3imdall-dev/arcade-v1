//! Every script of a stored Bitcoin Cash chain checked by arcade_bchvm (Bitcoin Cash Node's script machine), with the
//! rest of its block rules: `rules::replay` with scripts in every block (no checkpoint skipped), read only. Prints the
//! inputs checked and every block that breaks a rule.
//!   cargo run --release -p arcade-chaindb --example bchscripts -- <bch|bchtest> <chain.mdbx> [from] [to] [threads]
use arcade_chain::params::by_key;
use arcade_chaindb::rules::{replay, Report};
use arcade_chaindb::ChainDb;
use std::sync::atomic::AtomicBool;

fn line(r: &Report) -> String {
    format!("to {}: {} blocks ({} txs, {} inputs scripted), {} without a body here, {} with an unreadable spent coin, {} BROKEN",
        r.done_to, r.checked, r.txs, r.inputs, r.no_body, r.no_coin, r.broken_count)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = by_key(&a[1]).expect("chain");
    assert!(p.format.cash && p.block_rules.is_some_and(|b| b.scripts), "{}: not a Bitcoin Cash chain whose scripts run here", p.key);
    let h = arcade_bchvm::flags::heights(p.key).expect("its upgrade heights");
    let db = ChainDb::open_readonly(&a[2]).expect("open read only");
    let tip = db.tip(p.chain_no).unwrap().expect("no blocks").height;
    let from: u32 = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let to: u32 = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(tip).min(tip);
    let threads: usize = a.get(5).and_then(|s| s.parse().ok()).unwrap_or(2).max(1);
    println!("{}: {from}..={to} on {threads} threads, every script on arcade_bchvm; flags at {from}: {:#x}, at {to}: {:#x}", p.key,
        arcade_bchvm::flags::block_flags(&h, from), arcade_bchvm::flags::block_flags(&h, to));
    let t = std::time::Instant::now();
    let r = replay(&db, p, from, to, threads, true, &AtomicBool::new(false), &|r| println!("[{:?}] {}", t.elapsed(), line(r)));
    println!("done in {:?}: {}", t.elapsed(), line(&r));
    let (inputs, failed, ecdsa, schnorr) = arcade_bchvm::stats::get();
    println!("arcade_bchvm: {inputs} inputs verified, {failed} failed; signatures checked: {ecdsa} ECDSA, {schnorr} Schnorr");
    for (h, hash, why) in r.broken.iter().take(100) {
        println!("  BROKEN {h} {hash}: {why}");
    }
}
