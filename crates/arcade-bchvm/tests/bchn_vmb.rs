//! The Libauth VMB vectors Bitcoin Cash Node runs (libauth_tests.cpp, libauth_testing_setup.cpp): packs 2022 (before
//! CashTokens), 2023, 2025 (VM limits, big integers) and 2026 (May 2026), each vector "standard", "nonstandard" or
//! "invalid". As BCHN does, each is accepted (or not) as a transaction into a mempool at regtest height 101 in
//! standard mode, then in nonstandard mode; the result must match the vector's kind, and the cost of every input
//! that passes must match BCHN's libauth_expected_test_metrics.json.
//!
//! The vectors are BCHN's src/test/data/vmb_tests, bundled by testdata/bchn/mkvmb.py. The bundle (4.9 MB) is not in
//! this repository: without it this test says so and passes (testdata/bchn/README.md has the two commands).

mod common;
use arcade_bchvm::flags::*;
use arcade_bchvm::{policy, verify_input, Coin, Metrics, ScriptError, TxContext};
use arcade_chain::bch::Upgrades;
use arcade_chain::Tx;
use common::*;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::io::BufRead;

const MAX_MONEY: i64 = 21_000_000 * 100_000_000;

/// The block flags of BCHN's test chain (regtest, tip 100: no DERSIG, CLTV or CSV yet; every BCH upgrade by pack).
fn block_flags_for(pack: &str) -> u32 {
    let mut f = SCRIPT_VERIFY_P2SH
        | SCRIPT_VERIFY_STRICTENC
        | SCRIPT_ENABLE_SIGHASH_FORKID
        | SCRIPT_VERIFY_LOW_S
        | SCRIPT_VERIFY_NULLFAIL
        | SCRIPT_VERIFY_SIGPUSHONLY
        | SCRIPT_VERIFY_CLEANSTACK
        | SCRIPT_ENABLE_SCHNORR_MULTISIG
        | SCRIPT_VERIFY_MINIMALDATA
        | SCRIPT_ENFORCE_SIGCHECKS;
    if pack != "2022" {
        f |= SCRIPT_ENABLE_TOKENS | SCRIPT_ENABLE_P2SH_32;
    }
    if pack == "2025" || pack == "2026" {
        f |= SCRIPT_ENABLE_MAY2025;
    }
    if pack == "2026" {
        f |= SCRIPT_ENABLE_MAY2026;
    }
    f
}

#[allow(clippy::needless_update)]
fn upgrades_for(pack: &str) -> Upgrades {
    Upgrades {
        ctor: 0,
        tokens: if pack == "2022" { u32::MAX } else { 0 },
        may2026: if pack == "2026" { 0 } else { u32::MAX },
        ..arcade_chain::bch::TEST4
    }
}

enum Fail {
    Policy(String),
    /// A script failed under the flags; `mandatory` when it fails under the mandatory flags too.
    Script { input: usize, err: ScriptError, mandatory: bool },
}

/// CheckInputs: every input under `flags`, the transaction's SigChecks at most 3000; on a failure the input again
/// under the mandatory flags only.
fn check_inputs(ctx: &TxContext, flags: u32) -> Result<(), Fail> {
    let mut checks = 0i64;
    for i in 0..ctx.tx.inputs.len() {
        let r = verify_input(ctx, i, flags).and_then(|m| {
            checks += m.sig_checks;
            if checks > arcade_bchvm::MAX_TX_SIGCHECKS as i64 { Err(ScriptError::SigchecksLimitExceeded) } else { Ok(()) }
        });
        if let Err(err) = r {
            let mandatory_flags = flags & !STANDARD_NOT_MANDATORY_VERIFY_FLAGS;
            let mandatory = flags == mandatory_flags || verify_input(ctx, i, mandatory_flags).is_err();
            return Err(Fail::Script { input: i, err, mandatory });
        }
    }
    Ok(())
}

/// AcceptToMemoryPool, as far as these vectors reach it.
fn atmp(tx: &Tx, ctx: &TxContext, pack: &str, standard: bool) -> Result<(), Fail> {
    let block = block_flags_for(pack);
    let flags = if standard { mempool_flags(block) } else { block | STANDARD_SCRIPT_VERIFY_FLAGS };
    tx_checks(tx, ctx, pack, standard, flags, block)
}

/// A block's view: everything but standardness, scripts under the block flags of a real network with the pack's
/// upgrades (DERSIG, CHECKLOCKTIMEVERIFY and CSV on, as on mainnet, which BCHN's regtest at 101 hasn't yet).
fn consensus(tx: &Tx, ctx: &TxContext, pack: &str) -> Result<(), Fail> {
    let block = block_flags_for(pack) | SCRIPT_VERIFY_DERSIG | SCRIPT_VERIFY_CHECKLOCKTIMEVERIFY | SCRIPT_VERIFY_CHECKSEQUENCEVERIFY;
    tx_checks(tx, ctx, pack, false, block, block)
}

#[allow(clippy::too_many_arguments)]
fn tx_checks(tx: &Tx, ctx: &TxContext, pack: &str, standard: bool, flags: u32, block: u32) -> Result<(), Fail> {
    let p = |s: &str| Err(Fail::Policy(s.into()));
    // CheckRegularTransaction.
    if tx.is_coinbase() {
        return p("bad-tx-coinbase");
    }
    if tx.inputs.is_empty() {
        return p("bad-txns-vin-empty");
    }
    if tx.outputs.is_empty() {
        return p("bad-txns-vout-empty");
    }
    if tx.raw.len() > arcade_chain::bch::MAX_TX_SIZE {
        return p("bad-txns-oversize");
    }
    let mut out = 0i64;
    for o in &tx.outputs {
        let v = o.value as i64;
        if v < 0 {
            return p("bad-txns-vout-negative");
        }
        if v > MAX_MONEY {
            return p("bad-txns-vout-toolarge");
        }
        out += v;
        if out > MAX_MONEY {
            return p("bad-txns-txouttotal-toolarge");
        }
    }
    let mut seen = HashSet::new();
    for i in &tx.inputs {
        if !seen.insert(i.prevout) {
            return p("bad-txns-inputs-duplicate");
        }
        if i.prevout.is_null() {
            return p("bad-txns-prevout-null");
        }
    }
    if standard {
        if let Err(why) = policy::is_standard_tx(tx, flags) {
            return p(why);
        }
    }
    let up = upgrades_for(pack);
    if let Err(why) = arcade_chain::bch::check_tx_shape(&up, 101, tx) {
        return Err(Fail::Policy(why));
    }
    // Coins with an unspendable locking script never enter the coin view.
    if ctx.coins.iter().any(|c| policy::is_unspendable(arcade_chain::cashtoken::locking(c.script))) {
        return p("Missing inputs");
    }
    // CheckTxInputs.
    let mut value_in = 0i64;
    for c in ctx.coins {
        let v = c.value as i64;
        if !(0..=MAX_MONEY).contains(&v) {
            return p("bad-txns-inputvalues-outofrange");
        }
        value_in += v;
        if value_in > MAX_MONEY {
            return p("bad-txns-inputvalues-outofrange");
        }
    }
    if value_in < out {
        return p("bad-txns-in-belowout");
    }
    if standard && !policy::are_inputs_standard(ctx.coins, block) {
        return p("bad-txns-nonstandard-inputs");
    }
    let spent: Vec<arcade_chain::bch::SpentCoin> = ctx.coins.iter().map(|c| arcade_chain::bch::SpentCoin { script: c.script, height: 100 }).collect();
    if let Err(why) = arcade_chain::bch::check_tokens(&up, 101, tx, &spent) {
        return Err(Fail::Policy(why));
    }
    check_inputs(ctx, flags)
}

fn metrics_json(i: usize, m: &Metrics, flags: u32, script_sig: usize) -> Value {
    let lim = |x: Option<i64>| x.map_or(Value::Null, Value::from);
    let (cost, iters) = match (m.limits, flags & SCRIPT_ENABLE_MAY2025 != 0) {
        (Some((c, h)), true) => (Some(c), Some(h)),
        _ => (None, None),
    };
    let sc = (flags & SCRIPT_VERIFY_INPUT_SIGCHECKS != 0).then_some(((script_sig + 60) / 43) as i64);
    serde_json::json!([i, m.composite_op_cost(flags), lim(cost), m.hash_iters, lim(iters), m.sig_checks, lim(sc)])
}

#[derive(Default)]
struct Count {
    run: u64,
    ok: u64,
    mismatched: u64,
    metrics_checked: u64,
    metrics_bad: u64,
}

#[test]
fn bchvm_libauth_vmb_vectors() {
    let filter = std::env::var("BCHVM_VMB_FILTER").ok();
    let Ok(f) = std::fs::File::open(data("vmb_tests.jsonl.zst")) else {
        eprintln!("vmb_tests.jsonl.zst is not here (testdata/bchn/README.md says how to make it): vectors NOT run");
        return;
    };
    let rd = std::io::BufReader::new(zstd::stream::read::Decoder::new(f).unwrap());
    let mut counts: BTreeMap<(String, String, char), Count> = BTreeMap::new();
    let mut bad: Vec<String> = Vec::new();
    let mut metric_bad: Vec<String> = Vec::new();
    let mut skipped = 0;
    // As a block would see them (not BCHN's harness): (pack, std) -> (run, as the kind says).
    let mut cons: BTreeMap<(String, String), (u64, u64)> = BTreeMap::new();
    let mut cons_bad: Vec<String> = Vec::new();
    for line in rd.lines() {
        let line = line.unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        let a = v.as_array().unwrap();
        let (pack, std_, ident, desc) = (a[0].as_str().unwrap(), a[1].as_str().unwrap(), a[2].as_str().unwrap(), a[3].as_str().unwrap());
        if filter.as_deref().is_some_and(|f| !line.contains(f)) {
            continue;
        }
        let tx = parse_tx(&unhex(a[4].as_str().unwrap()));
        let outs = parse_outputs(&unhex(a[5].as_str().unwrap()));
        let n_in = a[6].as_u64().unwrap() as usize;
        let script_only = a[7].as_bool().unwrap();
        assert_eq!(outs.len(), tx.inputs.len(), "{ident}: a coin per input");
        let dupes = tx.inputs.iter().map(|i| i.prevout).collect::<HashSet<_>>().len() != tx.inputs.len();
        if dupes {
            // BCHN's loader skips these (two inputs spending one coin can't be put in its coin view).
            skipped += 1;
            continue;
        }
        let coins: Vec<Coin> = outs.iter().map(|(v, s)| Coin { value: *v, script: s }).collect();
        let ctx = TxContext::new(&tx, &coins);
        let block = block_flags_for(pack);
        if !script_only {
            let r = consensus(&tx, &ctx, pack);
            let e = cons.entry((pack.to_string(), std_.to_string())).or_default();
            e.0 += 1;
            if r.is_ok() == (std_ != "I") {
                e.1 += 1;
            } else {
                cons_bad.push(format!("{pack} {std_} {ident}: {} ({desc})", match r {
                    Ok(()) => "passes a block's checks".to_string(),
                    Err(Fail::Policy(w)) => w,
                    Err(Fail::Script { input, err, .. }) => format!("input {input}: {err}"),
                }));
            }
        }
        for (mode, standard, expect, mi) in [('S', true, std_ == "S", 8), ('N', false, std_ != "I", 9)] {
            let flags = if standard { mempool_flags(block) } else { block };
            let r: Result<(), String> = if script_only {
                let pre = if standard {
                    policy::is_standard_tx(&tx, flags).map_err(String::from).and_then(|_| {
                        if policy::are_inputs_standard(&coins, flags) { Ok(()) } else { Err("bad-txns-nonstandard-inputs".into()) }
                    })
                } else {
                    Ok(())
                };
                pre.and_then(|_| verify_input(&ctx, n_in, flags).map(|_| ()).map_err(|e| format!("script: {e}")))
            } else {
                match atmp(&tx, &ctx, pack, standard) {
                    Ok(()) => Ok(()),
                    Err(Fail::Policy(why)) => Err(why),
                    Err(Fail::Script { input, err, mandatory }) => {
                        // BCHN's harness: a nonstandard-mode failure only from a standard flag, for a vector that
                        // should pass there, is run again input by input under the block's flags.
                        if !standard && !mandatory && expect {
                            (0..tx.inputs.len()).try_for_each(|i| verify_input(&ctx, i, block).map(|_| ()).map_err(|e| format!("input {i}: {e} (block flags)")))
                        } else {
                            Err(format!("input {input}: {err}{}", if mandatory { "" } else { " (non-mandatory)" }))
                        }
                    }
                }
            };
            let c = counts.entry((pack.to_string(), std_.to_string(), mode)).or_default();
            c.run += 1;
            if r.is_ok() == expect {
                c.ok += 1;
            } else {
                c.mismatched += 1;
                bad.push(format!("{pack} {std_} {mode} {ident} [{}]: {} ({desc})", a[10].as_str().unwrap_or(""), match &r {
                    Ok(()) => "passed, should fail".to_string(),
                    Err(e) => format!("failed: {e}"),
                }));
            }
            // The cost of each input, for a run that passed (BCHN keeps them for passing runs only).
            if r.is_ok() {
                let inputs: Vec<usize> = if script_only { vec![n_in] } else { (0..tx.inputs.len()).collect() };
                let got: Vec<Value> = inputs.iter().map(|&i| {
                    let m = verify_input(&ctx, i, flags).unwrap_or_default();
                    metrics_json(i, &m, flags, tx.inputs[i].script_sig.len())
                }).collect();
                if !a[mi].is_null() {
                    c.metrics_checked += 1;
                    if a[mi] != Value::Array(got.clone()) {
                        c.metrics_bad += 1;
                        metric_bad.push(format!("{pack} {std_} {mode} {ident}: got {}, BCHN {}", Value::Array(got), a[mi]));
                    }
                }
            }
        }
    }
    println!("pack std mode: run, as BCHN, mismatched; metrics compared, differing");
    let mut tot = Count::default();
    for ((p, s, m), c) in &counts {
        println!("{p} {s} {m}: {} {} {}; {} {}", c.run, c.ok, c.mismatched, c.metrics_checked, c.metrics_bad);
        tot.run += c.run;
        tot.ok += c.ok;
        tot.mismatched += c.mismatched;
        tot.metrics_checked += c.metrics_checked;
        tot.metrics_bad += c.metrics_bad;
    }
    println!("all: {} runs, {} as BCHN, {} mismatched; metrics {} compared, {} differing; {skipped} vectors skipped (duplicate inputs, as BCHN)",
        tot.run, tot.ok, tot.mismatched, tot.metrics_checked, tot.metrics_bad);
    for ((p, s), (n, ok)) in &cons {
        println!("consensus {p} {s}: {n} run, {ok} as the kind says");
    }
    for b in cons_bad.iter().take(40) {
        println!("CONSENSUS {b}");
    }
    for b in bad.iter().take(60) {
        println!("MISMATCH {b}");
    }
    for b in metric_bad.iter().take(30) {
        println!("METRICS {}", &b[..b.len().min(600)]);
    }
    assert!(bad.is_empty() && metric_bad.is_empty() && cons_bad.is_empty());
}
