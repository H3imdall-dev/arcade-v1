//! Build DigiDollar mints and redeems with arcade_wallet::ddmint for a test against a real DigiByte Core on regtest
//! (tools/ddmint_regtest.py drives it). JSON in on stdin, JSON out:
//!   keys   {key}                                                        -> {pub, p2pkh, p2wpkh, dd}
//!   mint   {key, utxos: [{txid, vout, value, script}], cents, tier, tip, collateral}  -> {hex, txid, lock_height, fee}
//!   redeem {key, vault: {txid, vout, value, cents, lock}, held: [{txid, vout, cents}], fees: [utxo], pay, burn}
//!                                                                          -> {hex, txid, fee, burned, back}
use arcade_chain::params::DIGIBYTE_TEST;
use arcade_chain::{Hash256, OutPoint};
use arcade_wallet::dd::Held;
use arcade_wallet::ddmint::{self, Vault};
use arcade_wallet::tx::Utxo;
use secp256k1::{PublicKey, SecretKey, SECP256K1};
use serde_json::{json, Value};
use std::io::Read;

fn utxo(v: &Value) -> Utxo {
    Utxo {
        outpoint: OutPoint { txid: Hash256::from_hex(v["txid"].as_str().unwrap()).unwrap(), vout: v["vout"].as_u64().unwrap() as u32 },
        value: v["value"].as_u64().unwrap_or(0),
        script: hex::decode(v["script"].as_str().unwrap_or("")).unwrap(),
    }
}

fn main() {
    let mode = std::env::args().nth(1).expect("mode: keys, mint or redeem");
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s).unwrap();
    let a: Value = serde_json::from_str(&s).unwrap();
    let p = &DIGIBYTE_TEST;
    let key = SecretKey::from_slice(&hex::decode(a["key"].as_str().unwrap()).unwrap()).unwrap();
    let pk = PublicKey::from_secret_key(SECP256K1, &key);
    let h = arcade_chain::hash::hash160(&pk.serialize());
    let dd = arcade_wallet::taproot::p2tr_script(&arcade_wallet::taproot::output_key(&pk).unwrap());
    let out = match mode.as_str() {
        "keys" => json!({"pub": hex::encode(pk.serialize()), "p2pkh": hex::encode(arcade_ledger::address::p2pkh_script(&h)),
                         "p2wpkh": hex::encode(arcade_ledger::address::p2wpkh_script(&h)), "dd": hex::encode(&dd)}),
        "mint" => {
            let utxos: Vec<Utxo> = a["utxos"].as_array().unwrap().iter().map(utxo).collect();
            let change = arcade_ledger::address::p2pkh_script(&h);
            let m = ddmint::build_mint(p, &key, &utxos, &change, a["cents"].as_i64().unwrap(), a["tier"].as_u64().unwrap() as usize,
                a["tip"].as_i64().unwrap(), a["collateral"].as_u64().unwrap());
            match m {
                Ok(m) => json!({"hex": hex::encode(&m.tx.raw), "txid": m.tx.txid.to_hex(), "lock_height": m.lock_height, "fee": m.fee}),
                Err(e) => json!({"error": e}),
            }
        }
        "redeem" => {
            let v = &a["vault"];
            let vault = Vault { cents: v["cents"].as_i64().unwrap(), lock_height: v["lock"].as_i64().unwrap(), owner: ddmint::owner_of(&key) };
            let coin = Utxo { script: vault.script(), ..utxo(v) };
            let held: Vec<Held> = a["held"].as_array().unwrap().iter().map(|x| Held { coin: Utxo { script: dd.clone(), value: 0, ..utxo(x) }, cents: x["cents"].as_i64().unwrap() }).collect();
            let fees: Vec<Utxo> = a["fees"].as_array().unwrap().iter().map(utxo).collect();
            let pay = hex::decode(a["pay"].as_str().unwrap()).unwrap();
            match ddmint::build_redeem(p, &key, &coin, &vault, &held, &fees, &pay, a["burn"].as_i64().unwrap()) {
                Ok(r) => json!({"hex": hex::encode(&r.tx.raw), "txid": r.tx.txid.to_hex(), "fee": r.fee, "burned": r.burned, "back": r.change_cents}),
                Err(e) => json!({"error": e}),
            }
        }
        _ => panic!("mode: keys, mint or redeem"),
    };
    println!("{out}");
}
