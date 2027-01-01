//! An init install (docs/INITSYNC.md) run by hand, outside an arcade: for testing a chain's fast first sync on one
//! machine without the mesh. Headers from the chain's own P2P peers (DNS seeds), blocks from a local copy of the chain
//! (a synced chain.mdbx, read only) or from the peers, then the build, then the normal sync from a peer.
//!
//!   initlocal info    <chain.mdbx> <chain> [height | hash...]   tip, hashes at heights (heights of hashes), the coin set's count, total and
//!                                                        digest (sha256d of the V1.0 coins copy's rows, copyout), and
//!                                                        the address rows' digests
//!   initlocal init    <fresh chain.mdbx> <chain> <local chain.mdbx | p2p> <build height | tail> [budget MB]
//!                                                        headers, blocks, build (to that height when it is over 1,000,
//!                                                        else that many under the best header)
//!   initlocal follow  <chain.mdbx> <chain> <to height>   the normal sync from a peer, up to that height
//!   initlocal addrs   <chain.mdbx> <chain> [redo]        the address build (redo: every address row again first)
//!
//! Run each on a copy: `init` and `follow` write to their chain file.
use arcade_chain::p2p::{HeaderEntry, Peer};
use arcade_chain::params::{by_key, ChainParams};
use arcade_chain::Hash256;
use arcade_chaindb::initsync::Phase;
use arcade_chaindb::schema::{k_chain, BY_SCRIPT, SCRIPT_HIST};
use arcade_chaindb::sync::{BlockSource, Syncer};
use arcade_chaindb::ChainDb;
use std::net::ToSocketAddrs;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// A synced chain file as a block source (read only); blocks it lacks (newer than it) from a peer.
struct Local<'a> {
    db: &'a ChainDb,
    c: u16,
    peer: Option<&'a mut Peer>,
    from_peer: u64,
}

impl BlockSource for Local<'_> {
    fn get_headers(&mut self, locator: &[Hash256]) -> Result<Vec<HeaderEntry>, String> {
        let from = locator
            .iter()
            .find_map(|h| self.db.header(self.c, h).ok().flatten().filter(|r| self.db.hash_at(self.c, r.height).ok().flatten() == Some(*h)).map(|r| r.height + 1))
            .unwrap_or(0);
        let mut out = Vec::new();
        for h in from..from + 2000 {
            let Some(x) = self.db.hash_at(self.c, h).map_err(|e| e.to_string())? else { break };
            let r = self.db.header(self.c, &x).map_err(|e| e.to_string())?.ok_or("no header")?;
            out.push(HeaderEntry { header: r.header, auxpow: None });
        }
        Ok(out)
    }
    fn get_blocks(&mut self, hashes: &[Hash256]) -> Result<Vec<Vec<u8>>, String> {
        let mut out: Vec<Option<Vec<u8>>> = hashes.iter().map(|h| self.db.block_raw(self.c, h).map_err(|e| e.to_string())).collect::<Result<_, _>>()?;
        let lack: Vec<Hash256> = hashes.iter().zip(&out).filter(|(_, x)| x.is_none()).map(|(h, _)| *h).collect();
        if !lack.is_empty() {
            let peer = self.peer.as_deref_mut().ok_or("not in the local copy")?;
            let mut got = BlockSource::get_blocks(peer, &lack)?.into_iter();
            self.from_peer += lack.len() as u64;
            for x in out.iter_mut().filter(|x| x.is_none()) {
                *x = Some(got.next().ok_or("the peer sent fewer blocks")?);
            }
        }
        Ok(out.into_iter().map(|x| x.unwrap()).collect())
    }
    fn describe(&self) -> String {
        "local copy".into()
    }
}

/// The chain's P2P peers from its DNS seeds, at most one per network group (/16, IPv6 /32), up to `most`.
fn peers(p: &ChainParams, most: usize) -> Vec<(String, Peer)> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    let addrs: Vec<std::net::SocketAddr> = p.fixed_peers.iter().filter_map(|x| x.to_socket_addrs().ok()).flatten()
        .chain(p.dns_seeds.iter().flat_map(|d| (*d, p.p2p_port).to_socket_addrs().into_iter().flatten()))
        .collect();
    for a in addrs {
        if out.len() >= most {
            break;
        }
        let g = match a.ip() {
            std::net::IpAddr::V4(v) => format!("{}.{}", v.octets()[0], v.octets()[1]),
            std::net::IpAddr::V6(v) => format!("{:x}:{:x}", v.segments()[0], v.segments()[1]),
        };
        if !seen.insert(g.clone()) {
            continue;
        }
        match Peer::connect(p, &a.to_string(), Duration::from_secs(15)) {
            Ok(peer) => {
                println!("peer {a} ({g}) {} at {}", peer.version.user_agent, peer.version.start_height);
                out.push((g, peer));
            }
            Err(e) => {
                println!("peer {a}: {e}");
                seen.remove(&g);
            }
        }
    }
    out
}

fn digests(db: &ChainDb, p: &ChainParams) -> String {
    let c = p.chain_no;
    let tip = db.tip(c).unwrap().expect("no tip");
    // The V1.0 coins copy's rows (canonical: no local block numbers), framed as in the copy.
    let mut stream = Vec::new();
    let (n, total) = db
        .store(c)
        .read(|r| {
            arcade_chaindb::copyout::export_coins(r, p, tip.height, &mut |rec| {
                arcade_chaindb::copyout::record(&mut stream, rec);
                Ok(())
            })
        })
        .unwrap();
    let coins = arcade_chain::hash::sha256d(&stream);
    // Address coins as (script id, height, position, vout | value) and the history rows as stored (keyed by height).
    let pre = k_chain(c);
    let (mut by, mut hist) = (Vec::new(), Vec::new());
    db.store(c)
        .read(|r| {
            r.for_each_prefix(BY_SCRIPT, &pre, |k, v| {
                let n = k.len();
                let mut row = k[2..n - 12].to_vec();
                row.extend_from_slice(&v[8..12]);
                row.extend_from_slice(&k[n - 8..]);
                row.extend_from_slice(&v[..8]);
                by.push(row);
                Ok(true)
            })?;
            r.for_each_prefix(SCRIPT_HIST, &pre, |k, v| {
                arcade_chaindb::copyout::record(&mut hist, k);
                hist.extend_from_slice(v);
                Ok(true)
            })
        })
        .unwrap();
    by.sort();
    let mut bys = Vec::new();
    for r in &by {
        arcade_chaindb::copyout::record(&mut bys, r);
    }
    let unit = 10u64.pow(8);
    format!(
        "{} tip {} {} · coins {n} · total {}.{:08} · coins digest {} · address coins {} digest {} · history bytes {} digest {}",
        p.key, tip.height, tip.hash, total / unit, total % unit, coins, by.len(), arcade_chain::hash::sha256d(&bys), hist.len(), arcade_chain::hash::sha256d(&hist)
    )
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = by_key(&a[3]).expect("chain key");
    let c = p.chain_no;
    let db = ChainDb::open(&a[2]).expect("open");
    let t0 = Instant::now();
    let stop = AtomicBool::new(false);
    match a[1].as_str() {
        "info" => {
            for x in &a[4..] {
                if x.len() == 64 {
                    let r = db.header(c, &Hash256::from_hex(x).unwrap()).unwrap();
                    println!("block {x}: height {:?}, on the main chain {}", r.as_ref().map(|r| r.height), r.is_some_and(|r| db.hash_at(c, r.height).unwrap().map(|h| h.to_hex()) == Some(x.clone())));
                } else {
                    let h: u32 = x.parse().unwrap();
                    println!("height {h}: {:?}", db.hash_at(c, h).unwrap().map(|x| x.to_hex()));
                }
            }
            println!("{}", digests(&db, p));
        }
        "init" => {
            let local_db = (a[4] != "p2p").then(|| ChainDb::open(&a[4]).expect("open the local copy"));
            let at: u32 = a[5].parse().unwrap();
            let budget = a.get(6).map(|m| m.parse::<usize>().unwrap() << 20).unwrap_or(4096 << 20);
            let mut ps = peers(p, 8);
            assert!(!ps.is_empty(), "no peer");
            let s = Syncer::new(&db, p);
            s.ensure_genesis(&mut ps[0].1).unwrap();
            if db.init_phase(c).unwrap().is_none() {
                db.init_start(c).unwrap();
            }
            println!("[{:?}] init: {:?}, floor {:?}", t0.elapsed(), db.init_phase(c).unwrap(), p.init_floor().map(|(h, x)| (h, x.to_hex())));
            // Headers: rounds until they agree and bring nothing new.
            let round = |ps: &mut Vec<(String, Peer)>| loop {
                let mut v: Vec<(String, &mut dyn BlockSource)> = ps.iter_mut().map(|(g, x)| (g.clone(), x as &mut dyn BlockSource)).collect();
                let t = Instant::now();
                let ag = db.init_headers_round(&s, &mut v, &stop).unwrap();
                println!("[{:?}] headers round in {:?}: {}", t0.elapsed(), t.elapsed(), ag.text());
                if ag.done() && ag.new_headers == 0 {
                    return ag;
                }
                if !ag.done() && ag.new_headers == 0 {
                    panic!("the headers don't agree: {}", ag.text());
                }
            };
            round(&mut ps);
            db.set_init_phase(c, Phase::Blocks).unwrap();
            let t = Instant::now();
            let missing = db.init_missing(c).unwrap().len();
            let stored = match &local_db {
                Some(l) => {
                    let mut src = Local { db: l, c, peer: Some(&mut ps[0].1), from_peer: 0 };
                    let n = db.init_fetch_blocks(p, &mut [&mut src as &mut dyn BlockSource], 500, &stop).unwrap();
                    println!("  ({} of them from {}, newer than the local copy)", src.from_peer, ps[0].0);
                    n
                }
                None => {
                    let mut v: Vec<&mut dyn BlockSource> = ps.iter_mut().map(|(_, x)| x as &mut dyn BlockSource).collect();
                    db.init_fetch_blocks(p, &mut v, 200, &stop).unwrap()
                }
            };
            println!("[{:?}] blocks: {stored} of {missing} stored in {:?} from {}", t0.elapsed(), t.elapsed(), if local_db.is_some() { "the local copy" } else { "the peers" });
            // The newest blocks (above the build) may be missing: the normal sync's after the build.
            let ag = round(&mut ps);
            db.set_init_phase(c, Phase::Build).unwrap();
            let tail = if at > 1000 { ag.height.checked_sub(at).expect("the build height is over the best header") } else { at };
            let t = Instant::now();
            let tmp = std::path::Path::new(&a[2]).with_extension("initsync");
            let built = db
                .init_build(p, tail, arcade_chaindb::cpushare::all_cores(), budget, &tmp, &stop, &mut |x| {
                    if !x.contains("block ") || x.contains("000 of") {
                        println!("  {x}");
                    }
                })
                .unwrap();
            for l in &built.timing {
                println!("  {l}");
            }
            let r = built.rules.as_ref();
            println!(
                "[{:?}] build to {} in {:?}: {} txs, {} coins (on disk {}), rules checked {} blocks, {} broken, refetch {}",
                t0.elapsed(), built.height, t.elapsed(), built.txs, built.coins, built.on_disk, built.rules_checked, r.map(|r| r.broken_count).unwrap_or(0), built.refetch
            );
            println!("phase {:?}", db.init_phase(c).unwrap());
            println!("{}", digests(&db, p));
        }
        "follow" => {
            let to: u32 = a[4].parse().unwrap();
            let s = Syncer::new(&db, p);
            'outer: for (_, mut peer) in peers(p, 4) {
                loop {
                    match s.sync_headers_once(&mut peer) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(e) => {
                            println!("headers: {e}");
                            continue 'outer;
                        }
                    }
                }
                loop {
                    let tip = db.tip(c).unwrap().unwrap().height;
                    if tip >= to {
                        break 'outer;
                    }
                    match s.sync_blocks(&mut peer, (to - tip).min(500), 100) {
                        Ok(pr) if pr.blocks == 0 => break 'outer,
                        Ok(pr) => println!("[{:?}] blocks to {} (+{}, {} disconnected)", t0.elapsed(), db.tip(c).unwrap().unwrap().height, pr.blocks, pr.disconnected),
                        Err(e) => {
                            println!("blocks: {e}");
                            continue 'outer;
                        }
                    }
                }
            }
            if let Some(w) = db.rule_watch(c).unwrap() {
                println!("rule watch: heights {:?}, {} checked, {} broken; first broken {:?}", w.ranges, w.checked, w.broken, w.first);
            }
            println!("{}", digests(&db, p));
        }
        "addrs" => {
            if a.get(4).map(String::as_str) == Some("redo") {
                db.redo_addresses(c).unwrap();
            }
            let tmp = std::path::Path::new(&a[2]).with_extension("addrs");
            let t = Instant::now();
            let done = db.build_addresses(p, &tmp, &stop, &mut |x| println!("  {x}")).unwrap();
            println!("[{:?}] address build: {done} in {:?}", t0.elapsed(), t.elapsed());
            println!("{}", digests(&db, p));
        }
        x => panic!("unknown command {x}"),
    }
}
