//! Read-only size of every table in a chain file (safe while arcaded runs: opens read-only, reads only the
//! table records in the main table, never walks a tree or the free list).
//!   tablestat <chain.mdbx>
use libmdbx::{Database, DatabaseOptions, Mode, NoWriteMap};
fn main() {
    let path = std::env::args().nth(1).expect("tablestat <chain.mdbx>");
    let opts = DatabaseOptions { no_sub_dir: true, max_tables: Some(256), mode: Mode::ReadOnly, ..Default::default() };
    let db = Database::<NoWriteMap>::open_with_options(&path, opts).unwrap();
    let file = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let used = (db.info().unwrap().last_pgno() as u64 + 1) * db.stat().unwrap().page_size() as u64;
    let txn = db.begin_ro_txn().unwrap();
    let main = txn.open_table(None).unwrap();
    let mut names = Vec::new();
    for item in txn.cursor(&main).unwrap().iter::<Vec<u8>, Vec<u8>>() {
        let (k, _) = item.unwrap();
        names.push(String::from_utf8_lossy(&k).into_owned());
    }
    let mut rows = Vec::new();
    for n in &names {
        let Ok(t) = txn.open_table(Some(n)) else { continue };
        let s = txn.table_stat(&t).unwrap();
        rows.push((s.total_size(), n.clone(), s.entries(), s.leaf_pages(), s.overflow_pages(), s.depth()));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    let sum: u64 = rows.iter().map(|r| r.0).sum();
    println!("{:<28} {:>14} {:>10} {:>12} {:>12} {:>6}", "table", "entries", "GB", "leaf pages", "ovf pages", "depth");
    for (sz, n, e, l, o, d) in &rows {
        println!("{n:<28} {e:>14} {:>10.2} {l:>12} {o:>12} {d:>6}", *sz as f64 / 1e9);
    }
    println!("tables {:.2} GB · used to last page {:.2} GB · file {:.2} GB · free/unused {:.2} GB",
        sum as f64 / 1e9, used as f64 / 1e9, file as f64 / 1e9, file.saturating_sub(sum) as f64 / 1e9);
}
