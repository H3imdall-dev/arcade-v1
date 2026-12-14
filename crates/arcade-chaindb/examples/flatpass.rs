//! A pass over every stored block of a chain, in height order (the pattern of the ord / index
//! passes), and random single-block reads, through ChainDb as arcaded opens it. Prints a digest of
//! what it read, to compare a chain before and after `arcaded chain-flatten` (docs/FLATBODIES.md).
//!
//!   flatpass <home> <chain key> [random reads, default 3000] [seed, default 1]
use arcade_chain::hash::sha256;
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let home = std::path::PathBuf::from(&a[1]);
    let p = arcade_chain::params::by_key(&a[2]).expect("chain key");
    let n: u32 = a.get(3).and_then(|v| v.parse().ok()).unwrap_or(3000);
    let mut seed: u64 = a.get(4).and_then(|v| v.parse().ok()).unwrap_or(1) | 1;
    let c = p.chain_no;
    let t = Instant::now();
    // Opened for writing, as arcaded opens it at start.
    let db = arcade_chaindb::ChainDb::open(home.join("chain.mdbx")).expect("open");
    let tip = db.tip(c).unwrap().expect("tip");
    println!("open: {:.2} s, tip {} at {}", t.elapsed().as_secs_f64(), tip.hash, tip.height);
    let t = Instant::now();
    let (mut d, mut blocks, mut bytes, mut missing) = ([0u8; 32], 0u64, 0u64, 0u64);
    for h in 0..=tip.height {
        let Some(id) = db.hash_at(c, h).unwrap() else {
            missing += 1;
            continue;
        };
        match db.block_raw(c, &id).unwrap() {
            Some(raw) => {
                let mut x = d.to_vec();
                x.extend_from_slice(&sha256(&raw));
                d = sha256(&x);
                blocks += 1;
                bytes += raw.len() as u64;
            }
            None => missing += 1,
        }
    }
    let s = t.elapsed().as_secs_f64();
    println!(
        "pass: {blocks} blocks, {:.2} GB, {missing} not stored, {:.1} s ({:.1} MB/s), digest {}",
        bytes as f64 / 1e9,
        s,
        bytes as f64 / 1e6 / s,
        hex::encode(d)
    );
    let t = Instant::now();
    let mut d = [0u8; 32];
    for _ in 0..n {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let h = (seed % (tip.height as u64 + 1)) as u32;
        let raw = db.hash_at(c, h).unwrap().and_then(|id| db.block_raw(c, &id).unwrap()).unwrap_or_default();
        let mut x = d.to_vec();
        x.extend_from_slice(&sha256(&raw));
        d = sha256(&x);
    }
    let s = t.elapsed().as_secs_f64();
    println!("random: {n} blocks, {:.3} ms each, digest {}", s * 1e3 / n.max(1) as f64, hex::encode(d));
}
