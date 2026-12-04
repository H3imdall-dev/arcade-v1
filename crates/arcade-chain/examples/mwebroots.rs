//! Check every MWEB header's roots (kernel, output, leafset) over real Litecoin blocks, from a
//! stopped node's block files: the whole MWEB history from activation, in height order.
//!   cargo run --release -p arcade-chain --example mwebroots -- ltctest <datadir>/blocks [stop height]
use arcade_chain::mweb::{MwebBlock, MwebState};
use arcade_chain::params::by_key;
use arcade_chain::{Block, Hash256, Header, Reader};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = by_key(&a[1]).expect("chain");
    let stop: u32 = a.get(3).map(|s| s.parse().unwrap()).unwrap_or(u32::MAX);
    // MWEB_HASH_AT=<height>: print that block's hash (a checkpoint's own-node source) and stop.
    if let Some(at) = std::env::var("MWEB_HASH_AT").ok().and_then(|v| v.parse::<u32>().ok()) {
        let (h, raw) = from_blk_files(p, Path::new(&a[2]), at).next().expect("block");
        let b = Block::parse_with(&raw, &p.format).unwrap();
        println!("{} {h} {}", p.key, p.format.block_id(&b.header));
        return;
    }
    let t0 = Instant::now();
    let mut st = MwebState::default();
    let (mut n, mut kernels, mut bad, mut first) = (0u64, 0u64, 0u64, None);
    for (h, raw) in from_blk_files(p, Path::new(&a[2]), match p.key { "ltc" => 2_265_900, "ltctest" => 2_215_500, _ => 0 }) {
        if h > stop {
            break;
        }
        let b = Block::parse_with(&raw, &p.format).unwrap_or_else(|e| panic!("{h}: parse {e}"));
        let Some(mw) = MwebBlock::parse_extra(&b.extra).ok().flatten() else { continue };
        first.get_or_insert(h);
        n += 1;
        kernels += mw.kernels.len() as u64;
        if let Err(e) = st.apply(&mw) {
            bad += 1;
            println!("FAIL {h}: {e} (outputs {} kernels {} inputs {})", mw.outputs.len(), mw.kernels.len(), mw.inputs.len());
            if bad >= 5 {
                break;
            }
        }
        if n % 100_000 == 0 {
            eprintln!("{h}: {n} MWEB blocks, {} TXOs, {} unspent, {:.0} s", st.roots.outputs.leaves, st.unspent.len(), t0.elapsed().as_secs_f64());
        }
    }
    println!(
        "MWEB blocks {n} from {first:?}: {} TXOs, {} unspent, {kernels} kernels, {bad} failures, {:.0} s",
        st.roots.outputs.leaves,
        st.unspent.len(),
        t0.elapsed().as_secs_f64()
    );
}
fn from_blk_files(p: &'static arcade_chain::params::ChainParams, dir: &Path, from: u32) -> impl Iterator<Item = (u32, Vec<u8>)> {
    let magic = p.magic;
    let mut at: HashMap<Hash256, (u16, u64, u32, Hash256)> = HashMap::new();
    for f in 0u16.. {
        let path = dir.join(format!("blk{f:05}.dat"));
        let Ok(bytes) = std::fs::read(&path) else { break };
        let mut o = 0usize;
        while o + 8 + 80 <= bytes.len() {
            if bytes[o..o + 4] != magic {
                break; // zero padding at the end of a file
            }
            let len = u32::from_le_bytes(bytes[o + 4..o + 8].try_into().unwrap());
            let hdr = Header::decode(&mut Reader::new(&bytes[o + 8..o + 88])).unwrap();
            at.insert(p.format.block_id(&hdr), (f, (o + 8) as u64, len, hdr.prev));
            o += 8 + len as usize;
        }
    }
    // Heights by walking back from every block (memoised), then the highest one's chain.
    let mut height: HashMap<Hash256, u32> = HashMap::new();
    height.insert(p.genesis_hash(), 0);
    let ids: Vec<Hash256> = at.keys().copied().collect();
    for id in ids {
        let mut path = vec![];
        let mut cur = id;
        while !height.contains_key(&cur) {
            match at.get(&cur) {
                Some(e) => {
                    path.push(cur);
                    cur = e.3;
                }
                None => break,
            }
        }
        let Some(&base) = height.get(&cur) else { continue };
        for (i, x) in path.iter().rev().enumerate() {
            height.insert(*x, base + 1 + i as u32);
        }
    }
    let (tip, top) = height.iter().max_by_key(|(_, h)| **h).map(|(a, b)| (*a, *b)).unwrap();
    let mut chain = vec![Hash256::ZERO; top as usize + 1];
    let mut cur = tip;
    for h in (1..=top).rev() {
        chain[h as usize] = cur;
        cur = at[&cur].3;
    }
    eprintln!("{} blocks on file, tip {tip} at {top}", at.len());
    let dir = dir.to_path_buf();
    (from.max(1)..=top).map(move |h| {
        let (f, o, len, _) = at[&chain[h as usize]];
        let mut file = std::fs::File::open(dir.join(format!("blk{f:05}.dat"))).unwrap();
        file.seek(SeekFrom::Start(o)).unwrap();
        let mut buf = vec![0; len as usize];
        file.read_exact(&mut buf).unwrap();
        (h, buf)
    })
}
