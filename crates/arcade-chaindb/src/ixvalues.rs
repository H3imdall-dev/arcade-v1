//! Spent values joined ahead of a bulk index pass (docs/INDEXINIT.md §2.2), for an index that
//! reads whole blocks with every input's spent value ([`crate::indexer::Bulk::whole_values`]:
//! Bitcoin-kind ord, Litecoin's).
//!
//! The pass used to look every input's spent value up as the walk does (`locate`: the tx index,
//! then the spent transaction from its block): one or two reads at random per input. On a file
//! bigger than memory on a hard drive that is a wait for the platter each, ~130 a second, and a
//! Litecoin block of the inscription years has hundreds of inputs: 0.1 blocks a second, months
//! for the chain. Here the values are joined from sorted runs before the pass, reading the
//! stored blocks in order (with read-ahead, arcade_store::Streaming) as the address build's join
//! does (crate::ixinit):
//!
//! 1. **spends**: the blocks of the pass's heights are read; each input of each transaction but a
//!    coinbase goes to a run as (spent txid, vout) -> (height, position, input). The spent coins
//!    go to a Bloom filter.
//! 2. **coins**: the blocks from height 1 to the last are read; each output the filter may hold
//!    goes to a run as (txid, vout) -> value.
//! 3. **join**: both merged in coin order: each spend gets its coin's value, to a run keyed by
//!    (height, position, input).
//! 4. that run in order is the **values file**: per height, per transaction, its inputs' values.
//!
//! The pass reads the file in height order beside its stream. A block whose record is missing or
//! does not fit the block (a spend whose coin the join did not find, a block not as it was read)
//! has its values looked up as before: the file can make the pass faster, never different.

use crate::coreimport::{Sorted, Sorter};
use crate::db::ChainDb;
use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Tx};
use arcade_store::{Result, StoreError};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// The values file and its record (written last: "ixvalues1 <from> <to>").
const FILE: &str = "values.bin";
const META: &str = "values.meta";
/// The runs while the file is made (gone after).
const TMP: &str = "values.tmp";
/// Bytes of records per run of one reader.
const RUN_BYTES: usize = 128 << 20;
/// Bloom filter: bits per spend, and probes per coin (~0.6 % of other coins pass).
const BLOOM_BITS: u64 = 12;
const BLOOM_K: u64 = 4;

fn err(s: impl Into<String>) -> StoreError {
    StoreError::Other(s.into())
}

fn io(e: std::io::Error) -> StoreError {
    StoreError::Other(e.to_string())
}

/// One block's spent values: per transaction but the coinbase, its position and its inputs'
/// values in input order.
pub(crate) type BlockValues = Vec<(u32, Vec<u64>)>;

/// The values file, read in height order.
pub(crate) struct Values {
    r: BufReader<std::fs::File>,
    /// The next record's height (None: past the end, or the file is unreadable from here).
    next: Option<u32>,
}

impl Values {
    /// The values file in a stream's folder, when it covers heights `from..=to`.
    pub(crate) fn open(dir: &Path, from: u32, to: u32) -> Option<Values> {
        let meta = std::fs::read_to_string(dir.join(META)).ok()?;
        let f: Vec<&str> = meta.split_whitespace().collect();
        if f.len() != 3 || f[0] != "ixvalues1" {
            return None;
        }
        let (vf, vt): (u32, u32) = (f[1].parse().ok()?, f[2].parse().ok()?);
        if vf > from || vt < to {
            return None;
        }
        let r = BufReader::with_capacity(4 << 20, std::fs::File::open(dir.join(FILE)).ok()?);
        let mut v = Values { r, next: None };
        v.next = v.head();
        Some(v)
    }

    fn head(&mut self) -> Option<u32> {
        let mut b = [0u8; 4];
        self.r.read_exact(&mut b).ok()?;
        Some(u32::from_le_bytes(b))
    }

    /// Height `h`'s values (heights asked in order). None: not in the file (looked up instead).
    pub(crate) fn block(&mut self, h: u32) -> Option<BlockValues> {
        loop {
            let at = self.next?;
            if at > h {
                return None;
            }
            let mut b = [0u8; 8];
            if self.r.read_exact(&mut b).is_err() {
                self.next = None;
                return None;
            }
            let (raw, packed) = (u32::from_le_bytes(b[..4].try_into().unwrap()) as usize, u32::from_le_bytes(b[4..].try_into().unwrap()) as usize);
            if at < h {
                if self.r.seek_relative(packed as i64).is_err() {
                    self.next = None;
                    return None;
                }
                self.next = self.head();
                continue;
            }
            // (Lengths from the file: bit rot mustn't ask for gigabytes. A block's record is far below this.)
            const RECORD_MAX: usize = 256 << 20;
            if raw > RECORD_MAX || packed > RECORD_MAX {
                self.next = None;
                return None;
            }
            let mut p = vec![0u8; packed];
            let ok = self.r.read_exact(&mut p).is_ok();
            self.next = if ok { self.head() } else { None };
            let bytes = zstd::bulk::decompress(&p, raw).ok().filter(|_| ok)?;
            return parse_block(&bytes);
        }
    }
}

fn parse_block(mut b: &[u8]) -> Option<BlockValues> {
    let mut out = Vec::new();
    let u32le = |b: &mut &[u8]| -> Option<u32> {
        let (x, rest) = b.split_at_checked(4)?;
        *b = rest;
        Some(u32::from_le_bytes(x.try_into().unwrap()))
    };
    while !b.is_empty() {
        let pos = u32le(&mut b)?;
        let n = u32le(&mut b)? as usize;
        let (x, rest) = b.split_at_checked(n.checked_mul(8)?)?;
        b = rest;
        out.push((pos, x.chunks_exact(8).map(|v| u64::from_le_bytes(v.try_into().unwrap())).collect()));
    }
    Some(out)
}

/// A block's values in the walk's shape (per transaction, per input; a coinbase's none), when
/// the record fits the block: every transaction but the coinbase, with as many values as inputs.
pub(crate) fn fit(blk: &Block, rec: &BlockValues) -> Option<Vec<Vec<u64>>> {
    let mut it = rec.iter().peekable();
    let mut out = Vec::with_capacity(blk.txs.len());
    for (i, tx) in blk.txs.iter().enumerate() {
        if tx.is_coinbase() || tx.inputs.is_empty() {
            out.push(Vec::new());
            continue;
        }
        let (pos, v) = it.next()?;
        if *pos as usize != i || v.len() != tx.inputs.len() {
            return None;
        }
        out.push(v.clone());
    }
    it.peek().is_none().then_some(out)
}

/// A coin's key in the runs: txid, vout (big-endian, so the runs sort by coin).
fn coin_key(txid: &[u8; 32], vout: u32) -> [u8; 36] {
    let mut k = [0u8; 36];
    k[..32].copy_from_slice(txid);
    k[32..].copy_from_slice(&vout.to_be_bytes());
    k
}

/// The Bloom filter of the spent coins: `bits` a power of two.
struct Bloom {
    words: Vec<u64>,
    mask: u64,
}

impl Bloom {
    fn new(spends: u64, max_bytes: u64) -> Bloom {
        let want = (spends.max(1) * BLOOM_BITS).next_power_of_two().max(1 << 16);
        // At most `max_bytes`: the largest power of two that fits (fewer bits, more other coins pass).
        let cap = max_bytes.saturating_mul(8).max(1 << 16);
        let bits = want.min(1u64 << (63 - cap.leading_zeros()));
        Bloom { words: vec![0; (bits / 64) as usize], mask: bits - 1 }
    }

    /// The bits a coin key (txid 32, vout 4 BE) sets: double hashing over two words of the txid
    /// (a hash already), each mixed with the vout.
    fn probes(k: &[u8]) -> impl Iterator<Item = u64> {
        let vout = u32::from_be_bytes(k[32..36].try_into().unwrap()) as u64 + 1;
        let a = u64::from_le_bytes(k[..8].try_into().unwrap()) ^ vout.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let b = (u64::from_le_bytes(k[8..16].try_into().unwrap()) ^ vout.wrapping_mul(0xC2B2_AE3D_27D4_EB4F).rotate_left(31)) | 1;
        (0..BLOOM_K).map(move |i| a.wrapping_add(i.wrapping_mul(b)))
    }

    fn add(&mut self, k: &[u8]) {
        for p in Self::probes(k) {
            let p = p & self.mask;
            self.words[(p >> 6) as usize] |= 1 << (p & 63);
        }
    }

    fn has(&self, k: &[u8]) -> bool {
        Self::probes(k).all(|p| {
            let p = p & self.mask;
            self.words[(p >> 6) as usize] & (1 << (p & 63)) != 0
        })
    }
}

/// Every key of these run files (as a Sorter writes them), in no particular order.
fn each_key(runs: &[PathBuf], mut f: impl FnMut(&[u8])) -> Result<()> {
    for p in runs {
        let mut r = BufReader::with_capacity(1 << 20, std::fs::File::open(p).map_err(io)?);
        let mut rec = Vec::new();
        loop {
            if r.fill_buf().map_err(io)?.is_empty() {
                break;
            }
            let mut n = [0u8; 4];
            r.read_exact(&mut n).map_err(io)?;
            rec.resize(u32::from_be_bytes(n) as usize, 0);
            r.read_exact(&mut rec).map_err(io)?;
            let kn = u16::from_be_bytes([rec[0], rec[1]]) as usize;
            f(&rec[2..2 + kn]);
        }
    }
    Ok(())
}

/// What a join made: spends, those given a value, coins kept from the reads.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Made {
    pub spends: u64,
    pub joined: u64,
    pub coins: u64,
}

impl ChainDb {
    /// Join the spent values of heights `from..=to` into the values file of the stream's folder
    /// `dir` (see the module notes). Ok(None): stopped (nothing kept). `mem_mb`: the pass's memory
    /// budget (the filter takes at most half of it). Notes go to `note` (from several threads).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ix_values_build(&self, params: &ChainParams, dir: &Path, from: u32, to: u32, mem_mb: u64, stop: &AtomicBool, note: &(dyn Fn(String) + Sync)) -> Result<Option<Made>> {
        let tmp = dir.join(TMP);
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::remove_file(dir.join(META));
        let _ = std::fs::remove_file(dir.join(FILE));
        std::fs::create_dir_all(&tmp).map_err(io)?;
        let r = self.values_steps(params, dir, &tmp, from, to, mem_mb, stop, note);
        let _ = std::fs::remove_dir_all(&tmp);
        if !matches!(r, Ok(Some(_))) {
            let _ = std::fs::remove_file(dir.join(FILE));
        }
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn values_steps(&self, params: &ChainParams, dir: &Path, tmp: &Path, from: u32, to: u32, mem_mb: u64, stop: &AtomicBool, note: &(dyn Fn(String) + Sync)) -> Result<Option<Made>> {
        let t0 = Instant::now();
        let mut made = Made::default();
        let tag = AtomicUsize::new(0);
        // ARCADE_INDEX_INIT_VALUES_RUN_BYTES: tests, for many runs of a small chain.
        let run_bytes = std::env::var("ARCADE_INDEX_INIT_VALUES_RUN_BYTES").ok().and_then(|v| v.parse().ok()).unwrap_or(RUN_BYTES);
        let new_sorter = |t: &str| Sorter::with_budget(tmp, &format!("{t}{}", tag.fetch_add(1, Ordering::Relaxed)), run_bytes).ok();
        let runs: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
        let done = |st: Option<Sorter>| -> Result<()> {
            let s = st.ok_or_else(|| err("the spent values' run files could not be made"))?;
            runs.lock().unwrap().extend(s.into_runs()?);
            Ok(())
        };
        let parse = |raw: &[u8]| Tx::parse_with(raw, &params.format).map_err(|e| err(e.to_string()));

        // 1. The spends of the pass's blocks.
        let spends = AtomicU64::new(0);
        let span = (to - from + 1) as u64;
        let each = |st: &mut Option<Sorter>, h: u32, _b: u32, txs: &[(u32, Vec<u8>)]| -> Result<()> {
            let s = st.as_mut().ok_or_else(|| err("the spent values' run files could not be made"))?;
            let mut n = 0u64;
            for (p, raw) in txs {
                let tx = parse(raw)?;
                if tx.is_coinbase() {
                    continue;
                }
                for (vin, i) in tx.inputs.iter().enumerate() {
                    let mut v = [0u8; 12];
                    v[..4].copy_from_slice(&h.to_be_bytes());
                    v[4..8].copy_from_slice(&p.to_be_bytes());
                    v[8..].copy_from_slice(&(vin as u32).to_be_bytes());
                    s.push(&coin_key(&i.prevout.txid.0, i.prevout.vout), &v)?;
                    n += 1;
                }
            }
            spends.fetch_add(n, Ordering::Relaxed);
            Ok(())
        };
        let progress = |n: u64, _: &[u32]| note(format!("spent values, step 1 of 3: reading the spends of blocks {from}..={to} ({} of {span})", n.min(span)));
        if !crate::ixinit::read_blocks(self, params, from, to, stop, &progress, || new_sorter("s"), &each, &done)? {
            return Ok(None);
        }
        let s_runs = std::mem::take(&mut *runs.lock().unwrap());
        made.spends = spends.load(Ordering::Relaxed);
        let t1 = t0.elapsed().as_secs_f64();

        // The spent coins' filter.
        let mut bloom = Bloom::new(made.spends, (mem_mb << 20) / 2);
        each_key(&s_runs, |k| bloom.add(k))?;
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }

        // 2. The coins they may spend: every block's outputs the filter holds.
        let coins = AtomicU64::new(0);
        let bloom = &bloom;
        let each = |st: &mut Option<Sorter>, _h: u32, _b: u32, txs: &[(u32, Vec<u8>)]| -> Result<()> {
            let s = st.as_mut().ok_or_else(|| err("the spent values' run files could not be made"))?;
            let mut n = 0u64;
            for (_, raw) in txs {
                let tx = parse(raw)?;
                for (vout, o) in tx.outputs.iter().enumerate() {
                    let k = coin_key(&tx.txid.0, vout as u32);
                    if bloom.has(&k) {
                        s.push(&k, &o.value.to_le_bytes())?;
                        n += 1;
                    }
                }
            }
            coins.fetch_add(n, Ordering::Relaxed);
            Ok(())
        };
        let progress = |n: u64, _: &[u32]| note(format!("spent values, step 2 of 3: reading the coins of blocks 1..={to} ({} of {to})", n.min(to as u64)));
        if !crate::ixinit::read_blocks(self, params, 1, to, stop, &progress, || new_sorter("m"), &each, &done)? {
            return Ok(None);
        }
        let m_runs = std::mem::take(&mut *runs.lock().unwrap());
        made.coins = coins.load(Ordering::Relaxed);
        let t2 = t0.elapsed().as_secs_f64();

        // 3. The join: each spend gets its coin's value, in (height, position, input) order.
        note(format!("spent values, step 3 of 3: joining {} spends with {} coins", made.spends, made.coins));
        let mut v = Sorter::with_budget(tmp, "v", run_bytes.saturating_mul(2))?;
        {
            let mut s = Sorted::from_runs(s_runs)?;
            let mut m = Sorted::from_runs(m_runs)?;
            let mut coin = m.next_kv()?;
            let mut i = 0u64;
            while let Some((sk, place)) = s.next_kv()? {
                while coin.as_ref().is_some_and(|(mk, _)| *mk < sk) {
                    coin = m.next_kv()?;
                }
                if let Some((_, value)) = coin.as_ref().filter(|(mk, _)| *mk == sk) {
                    v.push(&place, value)?;
                    made.joined += 1;
                }
                i += 1;
                if i.is_multiple_of(1 << 20) && stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
            }
        }

        // 4. The values file, height by height (every height has a record, an empty one too).
        let part = dir.join(format!("{FILE}.part"));
        let mut f = BufWriter::with_capacity(4 << 20, std::fs::File::create(&part).map_err(io)?);
        let mut v = v.finish()?;
        let mut rec: Vec<(u32, u32, u64)> = Vec::new();
        let mut h = from;
        let put = |f: &mut BufWriter<std::fs::File>, h: u32, rec: &mut Vec<(u32, u32, u64)>| -> Result<()> {
            let mut b = Vec::with_capacity(rec.len() * 9);
            let mut i = 0;
            while i < rec.len() {
                let pos = rec[i].0;
                let j = i + rec[i..].iter().take_while(|r| r.0 == pos).count();
                // Inputs 0, 1, ... each once: else the transaction is left out (its block looked up).
                if rec[i..j].iter().enumerate().all(|(n, r)| r.1 == n as u32) {
                    b.extend_from_slice(&pos.to_le_bytes());
                    b.extend_from_slice(&((j - i) as u32).to_le_bytes());
                    for r in &rec[i..j] {
                        b.extend_from_slice(&r.2.to_le_bytes());
                    }
                }
                i = j;
            }
            rec.clear();
            let packed = zstd::bulk::compress(&b, 1).map_err(io)?;
            f.write_all(&h.to_le_bytes()).map_err(io)?;
            f.write_all(&(b.len() as u32).to_le_bytes()).map_err(io)?;
            f.write_all(&(packed.len() as u32).to_le_bytes()).map_err(io)?;
            f.write_all(&packed).map_err(io)
        };
        while let Some((k, val)) = v.next_kv()? {
            let at = u32::from_be_bytes(k[..4].try_into().unwrap());
            while h < at {
                put(&mut f, h, &mut rec)?;
                h += 1;
            }
            rec.push((u32::from_be_bytes(k[4..8].try_into().unwrap()), u32::from_be_bytes(k[8..12].try_into().unwrap()), u64::from_le_bytes(val[..8].try_into().map_err(|_| err("a short value in the runs"))?)));
        }
        while h <= to {
            put(&mut f, h, &mut rec)?;
            h += 1;
        }
        f.flush().map_err(io)?;
        f.get_ref().sync_all().map_err(io)?;
        drop(f);
        std::fs::rename(&part, dir.join(FILE)).map_err(io)?;
        let mt = dir.join(format!("{META}.part"));
        std::fs::write(&mt, format!("ixvalues1 {from} {to}\n")).map_err(io)?;
        std::fs::rename(&mt, dir.join(META)).map_err(io)?;
        note(format!(
            "spent values of blocks {from}..={to}: {} spends, {} given their value ({} coins kept); spends read in {t1:.0}s, coins in {:.0}s, joined in {:.0}s",
            made.spends,
            made.joined,
            made.coins,
            t2 - t1,
            t0.elapsed().as_secs_f64() - t2
        ));
        Ok(Some(made))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bloom_holds_every_coin_added() {
        let mut b = Bloom::new(10_000, 1 << 30);
        let key = |i: u32| {
            let mut t = [0u8; 32];
            t[..4].copy_from_slice(&i.wrapping_mul(2_654_435_761).to_le_bytes());
            t[31] = i as u8;
            coin_key(&t, i % 7)
        };
        for i in 0..10_000 {
            b.add(&key(i));
        }
        assert!((0..10_000).all(|i| b.has(&key(i))));
        let others = (10_000..110_000).filter(|i| b.has(&key(*i))).count();
        assert!(others < 2_000, "{others} of 100000 other coins pass");
        // Capped: smaller, still no coin left out.
        let mut small = Bloom::new(10_000, 1024);
        for i in 0..10_000 {
            small.add(&key(i));
        }
        assert!((0..10_000).all(|i| small.has(&key(i))));
    }

    #[test]
    fn a_record_fits_its_block_or_nothing() {
        let rec = |b: &BlockValues| {
            let mut out = Vec::new();
            for (p, v) in b {
                out.extend_from_slice(&p.to_le_bytes());
                out.extend_from_slice(&(v.len() as u32).to_le_bytes());
                for x in v {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
            out
        };
        let b: BlockValues = vec![(1, vec![5, 6]), (3, vec![u64::MAX])];
        assert_eq!(parse_block(&rec(&b)), Some(b.clone()));
        assert_eq!(parse_block(&[]), Some(vec![]));
        assert_eq!(parse_block(&rec(&b)[..9]), None);
    }
}
