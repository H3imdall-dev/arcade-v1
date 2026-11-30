//! Litecoin MWEB transactions against a real node (docs/MWEB.md "Wallet", steps 3 and 4), for
//! testing with Litecoin Core on regtest. Blocks come in on stdin, one `getblock <hash> 0` hex per
//! line; the transaction goes out on stdout as hex for `sendrawtransaction`; notes go to stderr.
//!
//!   mweb_send coins <chain>                                  the wallet's unspent MWEB coins in those blocks
//!   mweb_send send <chain> <to> <amount> [fee_per_kb]        to an MWEB address, or a peg-out to `script:<hex>`
//!   mweb_send pegin <chain> <amount> <txid:vout:value:script> <key hex> <change script hex> <fee_per_kb>
//!   mweb_send canon <key hex>                                the P2WPKH script of a key (for the peg-in's coin)
//!
//! MWEB keys: the 12 words in $MWEB_PHRASE, or a Core legacy wallet's HD seed with --core-seed HEX.
//! Test keys only.

use arcade_chain::mweb::MwebBlock;
use arcade_chain::params::ChainParams;
use arcade_wallet::mweb::{hrp_for, LOOKAHEAD};
use arcade_wallet::mwebtx::{self, Coin, PegOut, Spender};
use arcade_wallet::tx::{TxOutSpec, Utxo};
use std::io::Read;

fn spender(args: &[String]) -> Spender {
    if let Some(i) = args.iter().position(|a| a == "--core-seed") {
        return Spender::from_core_seed(&hex::decode(&args[i + 1]).expect("seed hex")).unwrap();
    }
    let phrase = std::env::var("MWEB_PHRASE").expect("MWEB_PHRASE or --core-seed");
    Spender::from_seed(&arcade_wallet::keys::seed_from_phrase(&phrase).unwrap()[..]).unwrap()
}

fn params(chain: &str) -> &'static ChainParams {
    if chain == "ltcregtest" {
        &arcade_chain::params::LITECOIN_REGTEST
    } else {
        arcade_chain::params::by_key(chain).expect("a chain key")
    }
}

/// The wallet's coins in the blocks on stdin, less those a later block's input spends.
fn coins(p: &ChainParams, sp: &Spender) -> Vec<Coin> {
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s).unwrap();
    let table = sp.keychain().lookahead(LOOKAHEAD);
    let mut found: Vec<Coin> = Vec::new();
    for line in s.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let b = arcade_chain::Block::parse_with(&hex::decode(line).expect("block hex"), &p.format).expect("block");
        if b.extra.is_empty() {
            continue; // before MWEB
        }
        let Some(mw) = MwebBlock::parse_extra(&b.extra).expect("extension block") else { continue };
        for i in &mw.inputs {
            found.retain(|c| c.output_id != i.output_id);
        }
        for o in &mw.outputs {
            if let Some(owned) = sp.keychain().rewind(o, &table) {
                found.push(sp.coin(o, &owned).expect("the coin's keys"));
            }
        }
    }
    found
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args[0].as_str() {
        "canon" => {
            let k = secp256k1::SecretKey::from_slice(&hex::decode(&args[1]).unwrap()).unwrap();
            let pk = secp256k1::PublicKey::from_secret_key(secp256k1::SECP256K1, &k);
            let mut s = vec![0x00, 0x14];
            s.extend_from_slice(&arcade_ledger::address::hash160(&pk.serialize()));
            println!("{}", hex::encode(s));
        }
        "coins" => {
            let (p, sp) = (params(&args[1]), spender(&args));
            for c in coins(p, &sp) {
                println!("{} index {} value {}", hex::encode(c.output_id), c.index, c.value);
            }
        }
        "send" => {
            let (p, sp) = (params(&args[1]), spender(&args));
            let (to, amount): (&str, u64) = (&args[2], args[3].parse().unwrap());
            let per_kb: u64 = args.get(4).filter(|a| !a.starts_with("--")).map_or(1000, |a| a.parse().unwrap());
            let (recipient, pegouts) = match to.strip_prefix("script:") {
                Some(h) => (None, vec![PegOut { value: amount, script: hex::decode(h).unwrap() }]),
                None => {
                    let (a, b) = arcade_wallet::mweb::decode(hrp_for(&args[1]).unwrap(), to).expect("an MWEB address of this chain");
                    (Some(mwebtx::Recipient { scan: a, spend: b, value: amount }), vec![])
                }
            };
            let mut have = coins(p, &sp);
            have.sort_by_key(|c| std::cmp::Reverse(c.value));
            let n_out = recipient.iter().count() + 1;
            let fee = mwebtx::fee(n_out, &pegouts, per_kb);
            let (mut picked, mut sum) = (Vec::new(), 0u64);
            for c in have {
                if sum >= amount + fee {
                    break;
                }
                sum += c.value;
                picked.push(c);
            }
            assert!(sum >= amount + fee, "not enough MWEB coins: {sum} for {amount} and a fee of {fee}");
            let mut recipients: Vec<mwebtx::Recipient> = recipient.into_iter().collect();
            recipients.push(sp.own(0, sum - amount - fee).unwrap());
            let b = mwebtx::build(&picked, &recipients, &pegouts, None, fee).unwrap();
            eprintln!("inputs {} fee {} change {} kernel (txid) {}", picked.len(), fee, sum - amount - fee, hex::encode(b.kernel_id));
            println!("{}", hex::encode(mwebtx::with_mweb(None, &b.mweb)));
        }
        "pegin" => {
            let (p, sp) = (params(&args[1]), spender(&args));
            let amount: u64 = args[2].parse().unwrap();
            let u: Vec<&str> = args[3].split(':').collect();
            let mut txid = hex::decode(u[0]).unwrap();
            txid.reverse();
            let utxo = Utxo {
                outpoint: arcade_chain::OutPoint { txid: arcade_chain::Hash256(txid.try_into().unwrap()), vout: u[1].parse().unwrap() },
                value: u[2].parse().unwrap(),
                script: hex::decode(u[3]).unwrap(),
            };
            let key = secp256k1::SecretKey::from_slice(&hex::decode(&args[4]).unwrap()).unwrap();
            let change_script = hex::decode(&args[5]).unwrap();
            let per_kb: u64 = args[6].parse().unwrap();
            // The MWEB side first: its kernel names the peg-in output.
            let mfee = mwebtx::fee(1, &[], per_kb);
            let b = mwebtx::build(&[], &[sp.own(arcade_wallet::mweb::PEGIN_INDEX, amount - mfee).unwrap()], &[], Some(amount), mfee).unwrap();
            let pegin = mwebtx::pegin_script(&b.kernel_id);
            // The canonical side: the peg-in output, change, and Core's 41 bytes per peg-in for the HogEx input.
            let vsize = arcade_wallet::tx::estimate_vsize_coins(std::slice::from_ref(&utxo), &[pegin.len(), change_script.len()]) + 41;
            let cfee = (per_kb * vsize as u64).div_ceil(1000);
            let change = utxo.value - amount - cfee;
            let outs = vec![TxOutSpec { value: amount, script: pegin }, TxOutSpec { value: change, script: change_script }];
            let tx = arcade_wallet::tx::sign_keys(p, 2, std::slice::from_ref(&utxo), &outs, &[key], 0).unwrap();
            eprintln!("canonical txid {} fee {} + MWEB fee {} kernel {}", tx.txid.to_hex(), cfee, mfee, hex::encode(b.kernel_id));
            println!("{}", hex::encode(mwebtx::with_mweb(Some(&tx), &b.mweb)));
        }
        x => panic!("unknown command {x}"),
    }
}

