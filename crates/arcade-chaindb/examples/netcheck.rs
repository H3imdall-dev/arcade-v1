//! Whether a P2P peer is on a chain's network, where another network shares its genesis and magic (Bitcoin Cash
//! chipnet and testnet4: `Syncer::check_network`), read only. The peer's headers after this chain's block at the split
//! are shown too.
//!   cargo run --release -p arcade-chaindb --example netcheck -- <chain> <chain.mdbx> <ip:port>
use arcade_chain::p2p::Peer;
use arcade_chain::params::by_key;
use arcade_chaindb::{sync::Syncer, ChainDb};
use std::time::Duration;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = by_key(&a[1]).expect("chain");
    let db = ChainDb::open_readonly(&a[2]).expect("open read only");
    let (at, pin) = p.fork_pin().expect("no other network shares this chain's genesis");
    let best = db.best_header(p.chain_no).unwrap().and_then(|b| db.header(p.chain_no, &b).unwrap()).map_or(0, |r| r.height);
    let mut peer = Peer::connect(p, &a[3], Duration::from_secs(30)).expect("connect");
    println!("{}: our best header {best}; split at {at} ({pin}); peer {} {} tip {}", p.key, peer.addr, peer.version.user_agent, peer.version.start_height);
    let after = peer.get_headers(&[pin]).expect("headers");
    println!("headers after our block {at}: {} (first builds on {})", after.len(), after.first().map_or("-".into(), |e| e.header.prev.to_hex()));
    match Syncer::new(&db, p).check_network(&mut peer) {
        Ok(()) => println!("check_network: same network"),
        Err(e) => println!("check_network: refused: {e}"),
    }
}
