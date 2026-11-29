//! Litecoin MWEB view keys against real blocks (docs/MWEB.md "Wallet"):
//!
//!   mweb_rewind address <chain> <index> [--core-seed HEX]   the address at a subaddress index
//!   mweb_rewind block <chain> [--core-seed HEX] < block.hex  the outputs of a block (getblock <hash> 0) that are ours
//!
//! Keys: the 12 words in $MWEB_PHRASE (BIP39, m/1000'/0' and /1'), or a Litecoin Core legacy
//! wallet's HD seed with --core-seed (m/0'/100'/0' and /1'). Test keys only.

use arcade_wallet::mweb::{hrp_for, Keychain, LOOKAHEAD};
use std::io::Read;

fn keychain(args: &[String]) -> Keychain {
    if let Some(i) = args.iter().position(|a| a == "--core-seed") {
        return Keychain::from_core_seed(&hex::decode(&args[i + 1]).expect("seed hex")).unwrap();
    }
    let phrase = std::env::var("MWEB_PHRASE").expect("MWEB_PHRASE or --core-seed");
    Keychain::from_seed(&arcade_wallet::keys::seed_from_phrase(&phrase).unwrap()[..]).unwrap()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let chain = args.get(1).expect("chain");
    let p = if chain == "ltcregtest" { &arcade_chain::params::LITECOIN_REGTEST } else { arcade_chain::params::by_key(chain).expect("a chain key") };
    let k = keychain(&args);
    match args[0].as_str() {
        "address" => {
            let i: u32 = args[2].parse().unwrap();
            println!("{}", k.address(hrp_for(chain).expect("a Litecoin chain"), i).unwrap());
        }
        "block" => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s).unwrap();
            let raw = hex::decode(s.trim()).expect("block hex");
            let b = arcade_chain::Block::parse_with(&raw, &p.format).expect("block");
            let Some(mw) = arcade_chain::mweb::MwebBlock::parse_extra(&b.extra).expect("extension block") else {
                println!("no extension block");
                return;
            };
            let table = k.lookahead(LOOKAHEAD);
            println!("outputs {} inputs {} kernels {}", mw.outputs.len(), mw.inputs.len(), mw.kernels.len());
            for o in &mw.outputs {
                match k.rewind(o, &table) {
                    Some(c) => println!("OURS id {} index {} value {}", hex::encode(c.output_id), c.index, c.value),
                    None => println!("not ours id {}", hex::encode(o.id)),
                }
            }
            for i in &mw.inputs {
                println!("input spends {}", hex::encode(i.output_id));
            }
        }
        x => panic!("unknown command {x}"),
    }
}
