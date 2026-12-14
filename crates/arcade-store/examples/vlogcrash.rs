//! Crash test for the body files (crate::vlog): kill -9 the writer at random moments, then check.
//!   vlogcrash write <dir>          commits batches of 40 rows forever (every 5th batch is aborted
//!                                  after writing), printing each committed batch number
//!   vlogcrash check <dir> <batch>  every row of batches 0..=batch reads back exactly; the next batch is
//!                                  whole or absent; nothing from an aborted batch or past it exists
use arcade_store::{Schema, Store, StoreError, TableDef};
use std::io::Write;

static TABLES: &[TableDef] = &[TableDef::plain("core.v1.block_tx")];
static SCHEMA: Schema = Schema { name: "chain", version: 1, tables: TABLES, migrations: &[], max_size: 1 << 36 };
const T: &str = "core.v1.block_tx";
const PER: u64 = 40;

fn val(k: u64) -> Vec<u8> {
    let len = 64 + (k.wrapping_mul(7919) % 20_000) as usize;
    (0..len).map(|j| (k as usize).wrapping_mul(131).wrapping_add(j) as u8).collect()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = std::path::Path::new(&a[2]);
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("chain.mdbx");
    let s = Store::open_bodies(&path, &SCHEMA, false, Some(None)).unwrap();
    match a[1].as_str() {
        "write" => {
            let start = s.read(|r| r.last_with_prefix(T, b"")).unwrap().map_or(0, |(k, _)| u64::from_be_bytes(k[..8].try_into().unwrap()) / PER + 1);
            let mut out = std::io::stdout();
            for b in start.. {
                let abort = b % 5 == 4;
                let r = s.write(|w| {
                    for i in 0..PER {
                        let k = b * PER + i;
                        w.put(T, &k.to_be_bytes(), &val(k))?;
                    }
                    if abort { Err(StoreError::Other("abort".into())) } else { Ok(()) }
                });
                if !abort {
                    r.unwrap();
                    writeln!(out, "{b}").unwrap();
                    out.flush().unwrap();
                }
            }
        }
        "check" => {
            let last: i64 = a[3].parse().unwrap();
            let rows = s.read(|r| r.scan_prefix(T, b"")).unwrap();
            let mut per_batch = std::collections::BTreeMap::<u64, u64>::new();
            for (k, v) in &rows {
                let k = u64::from_be_bytes(k[..8].try_into().unwrap());
                assert_eq!(v, &val(k), "row {k} reads back wrong");
                *per_batch.entry(k / PER).or_default() += 1;
            }
            for (b, n) in &per_batch {
                assert_eq!(*n, PER, "batch {b} is partial ({n} rows)");
                assert!(b % 5 != 4, "aborted batch {b} is there");
                assert!(*b as i64 <= last + 1 || (*b as i64 == last + 2 && (last + 1) % 5 == 4), "batch {b} is past what was committed ({last})");
            }
            for b in 0..=last {
                if b % 5 != 4 {
                    assert_eq!(per_batch.get(&(b as u64)), Some(&PER), "committed batch {b} is missing");
                }
            }
            println!("ok: {} rows in {} batches, {} body bytes", rows.len(), per_batch.len(), s.vlog().unwrap().bytes());
        }
        _ => panic!("write | check"),
    }
}
