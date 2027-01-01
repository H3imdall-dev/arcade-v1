//! Bitcoin Cash Node's script_tests.json (script_tests.cpp script_json_test: the exact script error) and
//! sighash.json (sighash_tests.cpp sighash_from_data: the FORKID and legacy hashes).

mod common;
use arcade_bchvm::flags::*;
use arcade_bchvm::sig::SigHashType;
use arcade_bchvm::{asm, sighash, verify_script, Coin, TxContext};
use common::*;
use serde_json::Value;

fn parse_flags(s: &str) -> u32 {
    s.split(',').filter(|w| !w.is_empty()).map(|w| match w {
        "NONE" => SCRIPT_VERIFY_NONE,
        "P2SH" => SCRIPT_VERIFY_P2SH,
        "STRICTENC" => SCRIPT_VERIFY_STRICTENC,
        "DERSIG" => SCRIPT_VERIFY_DERSIG,
        "LOW_S" => SCRIPT_VERIFY_LOW_S,
        "SIGPUSHONLY" => SCRIPT_VERIFY_SIGPUSHONLY,
        "MINIMALDATA" => SCRIPT_VERIFY_MINIMALDATA,
        "DISCOURAGE_UPGRADABLE_NOPS" => SCRIPT_VERIFY_DISCOURAGE_UPGRADABLE_NOPS,
        "CLEANSTACK" => SCRIPT_VERIFY_CLEANSTACK,
        "MINIMALIF" => SCRIPT_VERIFY_MINIMALIF,
        "NULLFAIL" => SCRIPT_VERIFY_NULLFAIL,
        "CHECKLOCKTIMEVERIFY" => SCRIPT_VERIFY_CHECKLOCKTIMEVERIFY,
        "CHECKSEQUENCEVERIFY" => SCRIPT_VERIFY_CHECKSEQUENCEVERIFY,
        "SIGHASH_FORKID" => SCRIPT_ENABLE_SIGHASH_FORKID,
        "DISALLOW_SEGWIT_RECOVERY" => SCRIPT_DISALLOW_SEGWIT_RECOVERY,
        "SCHNORR_MULTISIG" => SCRIPT_ENABLE_SCHNORR_MULTISIG,
        "INPUT_SIGCHECKS" => SCRIPT_VERIFY_INPUT_SIGCHECKS,
        "ENABLE_TOKENS" => SCRIPT_ENABLE_TOKENS,
        "P2SH_32" => SCRIPT_ENABLE_P2SH_32,
        "ENABLE_MAY2025" => SCRIPT_ENABLE_MAY2025,
        "VM_LIMITS_STANDARD" => SCRIPT_VM_LIMITS_STANDARD,
        "ENABLE_MAY2026" => SCRIPT_ENABLE_MAY2026,
        x => panic!("unknown flag {x}"),
    }).fold(0, |a, b| a | b)
}

#[test]
fn bchvm_script_tests_json() {
    let tests: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(data("script_tests.json")).unwrap()).unwrap();
    let (mut run, mut bad) = (0, Vec::new());
    for t in &tests {
        let t = t.as_array().unwrap();
        let mut pos = 0;
        let mut value = 0u64;
        if let Some(a) = t[0].as_array() {
            value = (a[0].as_f64().unwrap() * 1e8).round() as u64;
            pos = 1;
        }
        if t.len() < 4 + pos {
            continue;
        }
        let sig = asm::parse(t[pos].as_str().unwrap()).unwrap();
        let spk = asm::parse(t[pos + 1].as_str().unwrap()).unwrap();
        let mut flags = parse_flags(t[pos + 2].as_str().unwrap());
        let want = t[pos + 3].as_str().unwrap();
        if flags & SCRIPT_VERIFY_CLEANSTACK != 0 {
            flags |= SCRIPT_VERIFY_P2SH;
        }
        let credit = simple_tx([0; 32], u32::MAX, &[0, 0], value, &spk);
        let spend = simple_tx(credit.txid.0, 0, &sig, value, &[]);
        let coins = [Coin { value, script: &spk }];
        let ctx = TxContext::new(&spend, &coins);
        let got = match verify_script(&sig, &spk, flags, &ctx, 0) {
            Ok(_) => "OK",
            Err(e) => e.test_name(),
        };
        run += 1;
        if got != want {
            bad.push(format!("got {got}, want {want}: {}", serde_json::to_string(t).unwrap()));
        }
    }
    for b in bad.iter().take(40) {
        println!("MISMATCH {b}");
    }
    println!("script_tests.json: {run} run, {} mismatched", bad.len());
    assert!(bad.is_empty());
}

#[test]
fn bchvm_sighash_json() {
    let tests: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(data("sighash.json")).unwrap()).unwrap();
    let (mut run, mut bad) = (0, 0);
    for t in &tests {
        let t = t.as_array().unwrap();
        if t.len() < 6 {
            continue;
        }
        let tx = parse_tx(&unhex(t[0].as_str().unwrap()));
        let code = unhex(t[1].as_str().unwrap());
        let n_in = t[2].as_i64().unwrap() as usize;
        let ht = SigHashType(t[3].as_i64().unwrap() as u32);
        let coins: Vec<Coin> = tx.inputs.iter().map(|_| Coin { value: 0, script: &code }).collect();
        let ctx = TxContext::new(&tx, &coins);
        for (flags, want) in [(SCRIPT_ENABLE_SIGHASH_FORKID, t[4].as_str().unwrap()), (0, t[5].as_str().unwrap())] {
            let (mut h, _) = sighash::signature_hash(&code, &ctx, n_in, ht, flags);
            h.reverse();
            run += 1;
            if hex::encode(h) != want {
                bad += 1;
                if bad < 20 {
                    println!("MISMATCH flags {flags:#x}: {}", serde_json::to_string(t).unwrap());
                }
            }
        }
    }
    println!("sighash.json: {run} hashes, {bad} mismatched");
    assert_eq!(bad, 0);
}
