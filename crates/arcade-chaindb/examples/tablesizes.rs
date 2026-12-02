//! Every table's rows and bytes on disk in a chain database, from libmdbx's own table stats (no
//! scan; safe beside a running arcade, the file is opened read-only). `tablesizes <chain.mdbx>`
fn main() {
    let path = std::env::args().nth(1).expect("tablesizes <chain.mdbx>");
    let store = arcade_store::Store::open_readonly(&path, &arcade_chaindb::schema::CHAIN_SCHEMA).unwrap();
    let mut t = store.table_sizes().unwrap();
    t.sort_by(|a, b| b.2.cmp(&a.2));
    let total: u64 = t.iter().map(|x| x.2).sum();
    let file = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    println!("file {:.1} GB, tables {:.1} GB, free inside {:.1} GB", file as f64 / 1e9, total as f64 / 1e9, file.saturating_sub(total) as f64 / 1e9);
    for (n, rows, bytes) in t.iter().filter(|x| x.2 > 0) {
        println!("{:>8.2} GB {:>5.1}% {:>14} rows  {n}", *bytes as f64 / 1e9, *bytes as f64 * 100.0 / total.max(1) as f64, rows);
    }
}
