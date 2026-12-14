//! Block bodies in the B-tree vs in flat files (crate::vlog): the same real blocks, both ways.
//!   bodybench build <src chain.mdbx (a copy: it is opened for writing)> <dst dir> inline|flat <max body GB>
//!       Copies a chain's raw transactions (core.v1.block_tx, in block order) into a new file the way a
//!       sync lays them down: per transaction also a locator row at a random key (core.v1.txs) and a coin
//!       row (core.v2.outputs), with older coins spent (deleted) as it goes, a commit every 50 blocks. The
//!       coin churn frees pages that later commits reuse, so the file ages the way a synced one does.
//!   bodybench pass <dst dir>          every body in key order (the ord pass), read ahead as the real passes are
//!   bodybench lookups <dst dir> <n>   n random locator lookups (the hot table, as a spend or txid query does)
//!   bodybench bodies <dst dir> <n>    n random bodies (explorer, ord content)
//! Each prints one line: phase, mode, seconds, and what it read.
use arcade_store::{Schema, Store, TableDef};
use libmdbx::{Database, DatabaseOptions, Mode, NoWriteMap};
use std::time::Instant;

static TABLES: &[TableDef] =
    &[TableDef::plain("core.v1.block_tx"), TableDef::plain("core.v1.txs"), TableDef::plain("core.v2.outputs")];
static SCHEMA: Schema = Schema { name: "chain", version: 1, tables: TABLES, migrations: &[], max_size: 1 << 40 };
const BT: &str = "core.v1.block_tx";
const TXS: &str = "core.v1.txs";
const OUT: &str = "core.v2.outputs";

fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e3779b97f4a7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}
fn txkey(b: u32, p: u32) -> [u8; 12] {
    let h = mix(((b as u64) << 32) | p as u64);
    let g = mix(h);
    let mut k = [0u8; 12];
    k[..8].copy_from_slice(&h.to_be_bytes());
    k[8..].copy_from_slice(&g.to_be_bytes()[..4]);
    k
}
fn open(dir: &std::path::Path, flat: Option<bool>) -> Store {
    let p = dir.join("chain.mdbx");
    match flat {
        Some(true) => Store::open_bodies(&p, &SCHEMA, false, Some(std::env::var_os("BODIES_DIR").map(std::path::PathBuf::from))).unwrap(),
        _ => Store::open_bodies(&p, &SCHEMA, false, None).unwrap(),
    }
}
fn mode(s: &Store) -> &'static str {
    if s.vlog().is_some() { "flat" } else { "inline" }
}
fn sizes(dir: &std::path::Path, s: &Store) -> String {
    let db = std::fs::metadata(dir.join("chain.mdbx")).map(|m| m.len()).unwrap_or(0);
    format!("chain.mdbx {:.2} GB, bodies {:.2} GB", db as f64 / 1e9, s.vlog().map_or(0, |v| v.bytes()) as f64 / 1e9)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(&a[if a[1] == "build" { 3 } else { 2 }]);
    let t0 = Instant::now();
    match a[1].as_str() {
        "build" => {
            std::fs::create_dir_all(&dir).unwrap();
            let s = open(&dir, Some(a[4] == "flat"));
            let max = (a[5].parse::<f64>().unwrap() * 1e9) as u64;
            // Opened for writing so a file left unsynced is recovered: give it a copy, not a live file.
            let opts = DatabaseOptions { no_sub_dir: true, max_tables: Some(256), mode: Mode::ReadWrite(Default::default()), ..Default::default() };
            let src = Database::<NoWriteMap>::open_with_options(&a[2], opts).unwrap();
            let txn = src.begin_ro_txn().unwrap();
            let t = txn.open_table(Some(BT)).unwrap();
            let mut cur = txn.cursor(&t).unwrap();
            let mut it = cur.iter::<Vec<u8>, Vec<u8>>().peekable();
            let (mut bytes, mut rows, mut blocks) = (0u64, 0u64, 0u64);
            let mut coins: Vec<[u8; 16]> = Vec::new();
            let mut sample = Vec::new();
            let mut rng = 1u64;
            while bytes < max && it.peek().is_some() {
                s.write(|w| {
                    let mut nb = 0;
                    let mut last_b = u32::MAX;
                    while let Some(Ok((k, v))) = it.peek() {
                        let b = u32::from_be_bytes(k[2..6].try_into().unwrap());
                        if b != last_b {
                            if nb == 50 {
                                break;
                            }
                            nb += 1;
                            last_b = b;
                        }
                        let p = u32::from_be_bytes(k[6..10].try_into().unwrap());
                        if v.len() == 33 && v[0] == 0xff {
                            it.next(); // a pruned stub in the source: nothing to copy
                            continue;
                        }
                        w.put(BT, k, v)?;
                        let tk = txkey(b, p);
                        let mut loc = [0u8; 8];
                        loc[..4].copy_from_slice(&b.to_be_bytes());
                        loc[4..].copy_from_slice(&p.to_be_bytes());
                        w.put(TXS, &tk, &loc)?;
                        // A coin per transaction, and an older one spent (deleted) about as often.
                        let mut ck = [0u8; 16];
                        ck[..12].copy_from_slice(&tk);
                        w.put(OUT, &ck, &[7u8; 40])?;
                        coins.push(ck);
                        rng = mix(rng);
                        if coins.len() > 200_000 {
                            let i = (rng % coins.len() as u64) as usize;
                            let gone = coins.swap_remove(i);
                            w.del(OUT, &gone)?;
                        }
                        if rows % 97 == 0 {
                            sample.push((k.clone(), tk));
                        }
                        bytes += v.len() as u64;
                        rows += 1;
                        it.next();
                    }
                    blocks += nb as u64;
                    Ok(())
                })
                .unwrap();
            }
            let mut f = Vec::new();
            for (k, tk) in &sample {
                f.extend_from_slice(&(k.len() as u16).to_be_bytes());
                f.extend_from_slice(k);
                f.extend_from_slice(tk);
            }
            std::fs::write(dir.join("sample.bin"), f).unwrap();
            s.sync().unwrap();
            println!("build {} {:.1} s: {blocks} blocks, {rows} txs, {:.2} GB of bodies; {}", mode(&s), t0.elapsed().as_secs_f64(), bytes as f64 / 1e9, sizes(&dir, &s));
        }
        "pass" => {
            let s = open(&dir, None);
            // As on a chain file bigger than memory (libmdbx reads such a file at random), with the
            // pass's read-ahead on top, as the real passes have it.
            s.read_at_random_as_if_big();
            let _ahead = s.streaming();
            let (mut rows, mut bytes) = (0u64, 0u64);
            let mut after: Option<Vec<u8>> = None;
            loop {
                let chunk = s.read(|r| r.scan_after(BT, b"", after.as_deref(), 20_000)).unwrap();
                let Some((k, _)) = chunk.last() else { break };
                after = Some(k.clone());
                for (_, v) in &chunk {
                    rows += 1;
                    bytes += v.len() as u64;
                }
            }
            println!("pass {} {:.1} s: {rows} bodies, {:.2} GB, {:.0} MB/s", mode(&s), t0.elapsed().as_secs_f64(), bytes as f64 / 1e9, bytes as f64 / 1e6 / t0.elapsed().as_secs_f64());
        }
        "lookups" | "bodies" => {
            let s = open(&dir, None);
            s.read_at_random_as_if_big();
            let n: usize = a[3].parse().unwrap();
            let f = std::fs::read(dir.join("sample.bin")).unwrap();
            let mut keys = Vec::new();
            let mut i = 0;
            while i < f.len() {
                let l = u16::from_be_bytes([f[i], f[i + 1]]) as usize;
                keys.push((f[i + 2..i + 2 + l].to_vec(), f[i + 2 + l..i + 14 + l].to_vec()));
                i += 14 + l;
            }
            let mut rng = 12345u64;
            let mut bytes = 0u64;
            for _ in 0..n {
                rng = mix(rng);
                let (bk, tk) = &keys[(rng % keys.len() as u64) as usize];
                let v = s.read(|r| if a[1] == "lookups" { r.get(TXS, tk) } else { r.get(BT, bk) }).unwrap().expect("present");
                bytes += v.len() as u64;
            }
            let secs = t0.elapsed().as_secs_f64();
            println!("{} {} {:.1} s: {n} random gets, {:.2} ms each, {:.1} MB", a[1], mode(&s), secs, secs * 1e3 / n as f64, bytes as f64 / 1e6);
        }
        _ => panic!("build | pass | lookups | bodies"),
    }
}
