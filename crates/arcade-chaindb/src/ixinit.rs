//! Index init, part 1 (docs/INDEXINIT.md §2): the address rows and the tx index of a stored
//! chain built from its blocks without a lookup per input.
//!
//! The address build from the stored blocks (addrbuild, "backfill") used to find every input's
//! spent coin by its txid (`locate`: the tx index, then the spent transaction read from its
//! block): one random read or two per input, which on a hard disk is days for a big chain.
//! Here the blocks are read once, in parallel (**extract**), into sorted run files, and every
//! input is matched to its coin by merging sorted runs (**join**):
//!
//! 1. extract, per transaction: `T` its txid → where it is; `M` each output → its height, value,
//!    script id; `S` each input → the spent txid and vout, and where the input is; and the
//!    receive side of the address history straight away.
//! 2. `S` sorted by spent txid, merged with `T`: each spend gets the spent transaction's place.
//! 3. sorted by spent outpoint, merged with `M`: each spend gets the coin's value and script id,
//!    which gives the spends rows and the spent side of the history; an output nothing spent is
//!    an address coin.
//!
//! The rows are handed to the address build as its step 1's run files (same records), so steps
//! 2-6 (written in key order, resume, clearing) are the build's own. The tables come out the same
//! as from the old path (tested), with one difference that only a chain the old path got wrong
//! shows: a spent transaction is looked for among the main chain's blocks only, never a copy on
//! another branch.
//!
//! The same extract also writes the tx index of stored blocks in parallel (`write_txs_for`).

use crate::coreimport::Sorted;
use crate::db::{is_unspendable, ChainDb};
use crate::schema::*;
use arcade_chain::params::ChainParams;
use arcade_chain::Tx;
use arcade_store::key::be_u32;
use arcade_store::{Result, StoreError};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Heights between step 1's checkpoints (docs/INDEXINIT.md §5): Dogecoin on a hard drive,
/// ~30-45 min of reading each.
const CHECKPOINT_HEIGHTS: u32 = if cfg!(test) { 70 } else { 250_000 };

/// STATE: the address build's step 1 by the join at its last checkpoint (docs/INDEXINIT.md
/// §5): written last, after the files it lists were synced. A file not in it is scratch.
pub const X_STATE: &str = "ixinit.x";

/// The checkpoint record. Plain lines, as the build's own record.
#[derive(Default, Debug, Clone, PartialEq)]
pub(crate) struct XRec {
    upto: u32,
    /// Every block of heights 1..=h is in the files (stage 0).
    h: u32,
    /// 0 reading the blocks; 1 the spends joined to their transactions (T and S gone);
    /// 2 the spends matched to their coins (M and J gone).
    stage: u8,
    /// The direct plan the files were written for: its height and whether the tx index is filed.
    fu: Option<u32>,
    txs: bool,
    /// The index stream the read writes on the way: (index, from, to, slim).
    tap: Option<(String, u32, u32, bool)>,
    xrows: u64,
    /// Per kind of run file (its tag): the next file number, and the files.
    next: Vec<(String, usize)>,
    files: Vec<(String, PathBuf)>,
}

impl XRec {
    fn encode(&self) -> Vec<u8> {
        let mut o = format!(
            "upto {}\nh {}\nstage {}\nfu {}\ntxs {}\nxrows {}\n",
            self.upto,
            self.h,
            self.stage,
            self.fu.map(|f| f.to_string()).unwrap_or_else(|| "-".into()),
            self.txs as u8,
            self.xrows
        );
        if let Some((name, from, to, slim)) = &self.tap {
            o.push_str(&format!("tap {name} {from} {to} {}\n", *slim as u8));
        }
        for (t, n) in &self.next {
            o.push_str(&format!("next {t} {n}\n"));
        }
        for (t, p) in &self.files {
            o.push_str(&format!("file {t} {}\n", p.display()));
        }
        o.into_bytes()
    }

    fn decode(v: &[u8]) -> Option<XRec> {
        let mut r = XRec::default();
        for line in std::str::from_utf8(v).ok()?.lines() {
            let (k, rest) = line.split_once(' ')?;
            match k {
                "upto" => r.upto = rest.parse().ok()?,
                "h" => r.h = rest.parse().ok()?,
                "stage" => r.stage = rest.parse().ok()?,
                "fu" => r.fu = if rest == "-" { None } else { Some(rest.parse().ok()?) },
                "txs" => r.txs = rest == "1",
                "xrows" => r.xrows = rest.parse().ok()?,
                "tap" => {
                    let f: Vec<&str> = rest.split(' ').collect();
                    if f.len() != 4 {
                        return None;
                    }
                    r.tap = Some((f[0].to_string(), f[1].parse().ok()?, f[2].parse().ok()?, f[3] == "1"));
                }
                "next" => {
                    let (t, n) = rest.split_once(' ')?;
                    r.next.push((t.to_string(), n.parse().ok()?));
                }
                "file" => {
                    let (t, p) = rest.split_once(' ')?;
                    r.files.push((t.to_string(), PathBuf::from(p)));
                }
                _ => {}
            }
        }
        (r.upto > 0).then_some(r)
    }
}

/// Heights a reader takes at a time.
const SPAN: u32 = if cfg!(test) { 7 } else { 500 };
/// Tests: heights per span when set (the timing tests, to keep a round's spans per reader near a
/// real chain's).
#[cfg(test)]
pub(crate) static TEST_SPAN: AtomicU32 = AtomicU32::new(0);

/// Tests: bytes per run file when set (the timing tests, for files nearer a real chain's).
#[cfg(test)]
pub(crate) static TEST_RUN_BYTES: AtomicUsize = AtomicUsize::new(0);

fn run_bytes() -> usize {
    #[cfg(test)]
    if let n @ 1.. = TEST_RUN_BYTES.load(Ordering::Relaxed) {
        return n;
    }
    RUN_BYTES
}

fn span_len() -> u32 {
    #[cfg(test)]
    if let n @ 1.. = TEST_SPAN.load(Ordering::Relaxed) {
        return n;
    }
    SPAN
}
/// Bytes of records a reader holds per kind before it sorts them into a run file.
const RUN_BYTES: usize = if cfg!(test) { 6000 } else { 64 << 20 };
/// Rows between checks for a stop (and progress notes) in the joins.
const CHECK_EVERY: u64 = if cfg!(test) { 50 } else { 1 << 20 };

fn err(s: impl Into<String>) -> StoreError {
    StoreError::Other(s.into())
}

fn io(e: std::io::Error) -> StoreError {
    StoreError::Other(e.to_string())
}

/// Run files written by several threads, each sorted by key, in the Sorter's format
/// (u32 length | u16 key length | key | value).
pub(crate) struct Runs {
    tmp: PathBuf,
    tag: String,
    next: AtomicUsize,
    files: Mutex<Vec<PathBuf>>,
}

impl Runs {
    pub(crate) fn new(tmp: &Path, tag: &str) -> Runs {
        Runs { tmp: tmp.to_path_buf(), tag: tag.into(), next: AtomicUsize::new(0), files: Mutex::new(Vec::new()) }
    }

    /// Files a checkpoint recorded, taken over after a restart; new files are numbered from `next`.
    fn adopt(&self, files: Vec<PathBuf>, next: usize) {
        *self.files.lock().unwrap() = files;
        self.next.store(next, Ordering::Relaxed);
    }

    fn list(&self) -> Vec<PathBuf> {
        self.files.lock().unwrap().clone()
    }

    /// Delete the files not in `keep` (written after the last checkpoint).
    fn keep_only(&self, keep: &std::collections::HashSet<PathBuf>) {
        self.files.lock().unwrap().retain(|p| {
            let k = keep.contains(p);
            if !k {
                let _ = std::fs::remove_file(p);
            }
            k
        });
    }

    /// Sort `recs` (records: u16 key length | key | value) by key and write them as one run.
    pub(crate) fn write(&self, recs: &mut Vec<Vec<u8>>) -> Result<()> {
        if recs.is_empty() {
            return Ok(());
        }
        recs.sort_unstable_by(|a, b| key(a).cmp(key(b)));
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let path = self.tmp.join(format!("{}-{n}.run", self.tag));
        let mut f = BufWriter::with_capacity(1 << 20, std::fs::File::create(&path).map_err(io)?);
        for r in recs.drain(..) {
            f.write_all(&(r.len() as u32).to_be_bytes()).map_err(io)?;
            f.write_all(&r).map_err(io)?;
        }
        f.flush().map_err(io)?;
        self.files.lock().unwrap().push(path);
        Ok(())
    }

    pub(crate) fn take(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.files.lock().unwrap())
    }

    /// Every record in key order (the files go when the reader is dropped).
    pub(crate) fn sorted(&self) -> Result<Sorted> {
        Sorted::from_runs(self.take())
    }

    /// Delete what was written.
    pub(crate) fn remove(&self) {
        for p in self.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn key(r: &[u8]) -> &[u8] {
    let n = u16::from_be_bytes([r[0], r[1]]) as usize;
    &r[2..2 + n]
}

pub(crate) fn rec(key: &[u8], val: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(2 + key.len() + val.len());
    r.extend_from_slice(&(key.len() as u16).to_be_bytes());
    r.extend_from_slice(key);
    r.extend_from_slice(val);
    r
}

/// One reader's records of one kind, written as a run when they pass RUN_BYTES.
pub(crate) struct Buf<'a> {
    runs: &'a Runs,
    recs: Vec<Vec<u8>>,
    bytes: usize,
}

impl<'a> Buf<'a> {
    pub(crate) fn new(runs: &'a Runs) -> Buf<'a> {
        Buf { runs, recs: Vec::new(), bytes: 0 }
    }
    pub(crate) fn push(&mut self, r: Vec<u8>) -> Result<()> {
        self.bytes += r.len() + 32;
        self.recs.push(r);
        if self.bytes >= run_bytes() {
            self.flush()?;
        }
        Ok(())
    }
    pub(crate) fn flush(&mut self) -> Result<()> {
        self.bytes = 0;
        self.runs.write(&mut self.recs)
    }
}

/// What a reader does with one block: its state, height, block number, (position, raw tx) rows.
type BlockFn<'a, S> = dyn Fn(&mut S, u32, u32, &[(u32, Vec<u8>)]) -> Result<()> + Sync + 'a;

/// Readers over the main chain's stored blocks, `SPAN` heights at a time: each height's block
/// number and its transactions (raw), handed to `f` with the reader's own state. Blocks are read
/// in height order per span, which for a chain stored by an init install or synced the normal
/// way is the order they lie in the file. False when stopped.
#[allow(clippy::too_many_arguments)]
pub(crate) fn read_blocks<S: Send>(
    db: &ChainDb,
    params: &ChainParams,
    from: u32,
    upto: u32,
    stop: &AtomicBool,
    progress: &(dyn Fn(u64, &[u32]) + Sync),
    state: impl Fn() -> S + Sync,
    f: &BlockFn<'_, S>,
    done: &(dyn Fn(S) -> Result<()> + Sync),
) -> Result<bool> {
    read_blocks_tapered(db, params, from, upto, false, stop, progress, state, f, done)
}

/// As [`read_blocks`]; with `taper` the spans shrink near `upto` (down to a sixteenth), so
/// the readers end close together: a read in rounds between checkpoints (crate::ixinit) has
/// them wait for the slowest at each round's end.
#[allow(clippy::too_many_arguments)]
pub(crate) fn read_blocks_tapered<S: Send>(
    db: &ChainDb,
    params: &ChainParams,
    from: u32,
    upto: u32,
    taper: bool,
    stop: &AtomicBool,
    progress: &(dyn Fn(u64, &[u32]) + Sync),
    state: impl Fn() -> S + Sync,
    f: &BlockFn<'_, S>,
    done: &(dyn Fn(S) -> Result<()> + Sync),
) -> Result<bool> {
    let c = params.chain_no;
    if from > upto {
        return Ok(true);
    }
    // Read ahead while the pass runs (arcade_store::Streaming).
    let _streaming = db.streaming(c);
    let next = AtomicU32::new(from);
    let read = AtomicU64::new(0);
    let failed: Mutex<Option<StoreError>> = Mutex::new(None);
    let threads = crate::cpushare::threads(crate::cpushare::all_cores().min(8));
    let at: Vec<AtomicU32> = (0..threads).map(|_| AtomicU32::new(0)).collect();
    let work = |slot: usize| -> Result<()> {
        let mut st = state();
        loop {
            if stop.load(Ordering::Relaxed) || failed.lock().unwrap().is_some() {
                break;
            }
            crate::cpushare::pace();
            crate::pace::wait(c);
            let (lo, len) = if taper {
                let mut lo = next.load(Ordering::Relaxed);
                loop {
                    let len = ((upto.saturating_sub(lo) + 1) / (2 * threads as u32)).clamp((span_len() / 16).max(1), span_len());
                    if lo > upto {
                        break (lo, len);
                    }
                    match next.compare_exchange_weak(lo, lo.saturating_add(len), Ordering::Relaxed, Ordering::Relaxed) {
                        Ok(_) => break (lo, len),
                        Err(now) => lo = now,
                    }
                }
            } else {
                (next.fetch_add(span_len(), Ordering::Relaxed), span_len())
            };
            if lo > upto {
                break;
            }
            let hi = lo.saturating_add(len - 1).min(upto);
            db.store(c).read(|r| {
                for h in lo..=hi {
                    at[slot].store(h, Ordering::Relaxed);
                    let hv = r.get(HEIGHT, &k_height(c, h))?.ok_or_else(|| err(format!("height {h} is not on the main chain")))?;
                    let b = be_u32(&hv, 32);
                    let txs: Vec<(u32, Vec<u8>)> = r.scan_prefix(BLOCK_TX, &k_block(c, b))?.into_iter().map(|(k, raw)| (be_u32(&k, k.len() - 4), raw)).collect();
                    // A pruned block's from its sealed copy, or fetched and checked against our header.
                    let txs = db.block_bodies(params, b, txs)?;
                    f(&mut st, h, b, &txs)?;
                }
                Ok(())
            })?;
            at[slot].store(0, Ordering::Relaxed);
            read.fetch_add((hi - lo + 1) as u64, Ordering::Relaxed);
        }
        done(st)
    };
    std::thread::scope(|sc| {
        let (work, failed) = (&work, &failed);
        let hs: Vec<_> = (0..threads).map(|i| sc.spawn(move || if let Err(e) = work(i) { failed.lock().unwrap().get_or_insert(e); })).collect();
        let mut last = std::time::Instant::now();
        while hs.iter().any(|h| !h.is_finished()) {
            std::thread::sleep(std::time::Duration::from_millis(if cfg!(test) { 1 } else { 200 }));
            if last.elapsed() >= std::time::Duration::from_secs(if cfg!(test) { 0 } else { 2 }) {
                let now: Vec<u32> = at.iter().map(|a| a.load(Ordering::Relaxed)).filter(|h| *h > 0).collect();
                progress(read.load(Ordering::Relaxed), &now);
                last = std::time::Instant::now();
            }
        }
    });
    if let Some(e) = failed.into_inner().unwrap() {
        return Err(e);
    }
    progress(read.load(Ordering::Relaxed), &[]);
    Ok(!stop.load(Ordering::Relaxed))
}

/// One reader's buffers in step 1's extract: T, M, S, the receive side of the history, the
/// index stream, the filed history rows, the filed tx rows.
pub(crate) type St<'a> = (Buf<'a>, Buf<'a>, Buf<'a>, Buf<'a>, crate::ixbulk::TapState, Buf<'a>, Buf<'a>);

/// Step 1's rows of one transaction at height `h`, block number `b`, position `p` (and its entry
/// in the index stream). `fu`: rows at or below it are filed (crate::ixdirect).
#[allow(clippy::too_many_arguments)]
fn extract_tx(c: u16, cash: bool, fu: Option<u32>, xt_on: bool, xrows: &AtomicU64, tap: Option<&crate::ixbulk::Tap<'_>>, st: &mut St<'_>, h: u32, b: u32, p: u32, tx: &Tx) -> Result<()> {
    use crate::addrbuild::hist_val;
    let filed = |h: u32| fu.is_some_and(|f| h <= f);
    if let Some(t) = tap {
        t.tx(&mut st.4, p, tx);
    }
    let t12 = tx.txid.t12();
    let mut bp = [0u8; 8];
    bp[..4].copy_from_slice(&b.to_be_bytes());
    bp[4..].copy_from_slice(&p.to_be_bytes());
    st.0.push(rec(&tx.txid.0, &bp))?;
    if xt_on && filed(h) {
        st.6.push(rec(&crate::ixfile::tx_row(tx.txid.0[..8].try_into().unwrap(), h, p), &[]))?;
        xrows.fetch_add(1, Ordering::Relaxed);
    }
    if !tx.is_coinbase() {
        for (vin, inp) in tx.inputs.iter().enumerate() {
            let mut k = inp.prevout.txid.0.to_vec();
            k.extend_from_slice(&inp.prevout.vout.to_be_bytes());
            // Where the input is: height, block number, position, vin, its tx's prefix.
            let mut v = Vec::with_capacity(28);
            v.extend_from_slice(&h.to_be_bytes());
            v.extend_from_slice(&bp);
            v.extend_from_slice(&(vin as u32).to_be_bytes());
            v.extend_from_slice(&t12);
            st.2.push(rec(&k, &v))?;
        }
    }
    for (vout, o) in tx.outputs.iter().enumerate() {
        // Bitcoin Cash: the address is the locking script's, after any token prefix (crate::db::addr_script).
        let locking = if cash { arcade_chain::cashtoken::locking(&o.script_pubkey) } else { &o.script_pubkey[..] };
        let sid = script_id(locking);
        let unspendable = is_unspendable(o.value, locking);
        let mut v = Vec::with_capacity(34);
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&o.value.to_be_bytes());
        v.extend_from_slice(&sid);
        v.push(unspendable as u8);
        st.1.push(rec(&k_pos(c, b, p, vout as u32)[2..], &v))?;
        if !unspendable {
            if filed(h) {
                st.5.push(rec(&crate::ixfile::hist_row(&sid, h, p, 0, 0)[..29], &hist_val(o.value, 0)))?;
                xrows.fetch_add(1, Ordering::Relaxed);
            } else {
                st.3.push(rec(&k_hist(c, &sid, h, &t12), &hist_val(o.value, 0)))?;
            }
        }
    }
    Ok(())
}

/// A reader's buffers written out at its end (or at a round's end): run files, the stream's
/// span file closed.
fn finish_st(mut st: St<'_>, tap: Option<&crate::ixbulk::Tap<'_>>) -> Result<()> {
    st.0.flush()?;
    st.1.flush()?;
    st.2.flush()?;
    st.3.flush()?;
    st.5.flush()?;
    st.6.flush()?;
    match tap {
        Some(t) => t.done(&mut st.4),
        None => Ok(()),
    }
}

/// The kinds of step 1's run files by their tag in the record.
const TAGS: [&str; 10] = ["t", "m", "s", "H", "S", "B", "xh", "xp", "xt", "j"];

fn kinds(dir: &Path, tmp: &Path, c: u16) -> [Runs; 10] {
    TAGS.map(|t| match t {
        // The rows the address build goes on with: beside its other run files.
        "H" | "S" | "B" => Runs::new(tmp, &format!("addr-{c}-join-{t}")),
        _ => Runs::new(dir, t),
    })
}

/// Step 1's extract written by the init build's one pass over the stored blocks (crate::initpass)
/// instead of a read of its own afterwards (docs/INDEXINIT.md §5, "One pass"): the same rows as
/// the join's read of heights 1..=upto, recorded as a checkpoint at `upto` for the address build
/// to go on from with its merges. ARCADE_IX_ONE_PASS=0 turns it off.
pub(crate) struct OnePass<'a> {
    db: &'a ChainDb,
    c: u16,
    /// Bitcoin Cash (token prefixes).
    cash: bool,
    upto: u32,
    dir: PathBuf,
    tmp: PathBuf,
    fu: Option<u32>,
    xt_on: bool,
    xrows: AtomicU64,
    runs: [Runs; 10],
    tap: Option<crate::ixbulk::Tap<'a>>,
    _mark: Option<crate::ixbulk::Mark<'a, u16>>,
}

impl<'a> OnePass<'a> {
    pub(crate) fn state(&self) -> St<'_> {
        let r = &self.runs;
        (Buf::new(&r[0]), Buf::new(&r[1]), Buf::new(&r[2]), Buf::new(&r[3]), crate::ixbulk::TapState::default(), Buf::new(&r[6]), Buf::new(&r[8]))
    }

    /// One block at height `h` (block number `b`), its transactions in order.
    pub(crate) fn block(&self, st: &mut St<'_>, h: u32, b: u32, txs: &[Tx]) -> Result<()> {
        if h > self.upto {
            return Ok(());
        }
        let tap = self.tap.as_ref();
        if let Some(t) = tap {
            t.begin(&mut st.4, h, b)?;
        }
        for (p, tx) in txs.iter().enumerate() {
            extract_tx(self.c, self.cash, self.fu, self.xt_on, &self.xrows, tap, st, h, b, p as u32, tx)?;
        }
        Ok(())
    }

    /// Whether its `t` runs hold the tx index rows of a pass over heights `from..=to` (every
    /// block of them read and extracted): then they give the tx index too ([`OnePass::txs_rows`])
    /// and the pass writes no runs of its own for it.
    pub(crate) fn covers(&self, from: u32, to: u32) -> bool {
        from >= 1 && to <= self.upto
    }

    /// The tx index rows from the `t` runs, in key order, once every reader is done. The files
    /// stay: the record [`OnePass::finish`] writes names them for the address build's join.
    pub(crate) fn txs_rows(&self) -> Result<Sorted> {
        Ok(Sorted::keeping(self.runs[0].list())?.into_txs_rows(self.c))
    }

    /// A reader is done.
    pub(crate) fn done(&self, st: St<'_>) -> Result<()> {
        finish_st(st, self.tap.as_ref())
    }

    /// Memory the readers' buffers may hold at most (counted against the build's budget).
    pub(crate) fn mem() -> usize {
        crate::cpushare::threads(crate::cpushare::all_cores().min(8)) * 6 * run_bytes()
    }

    /// Every block 1..=upto was read: the files synced and the record written (stage 0 at
    /// `upto`). The stream is finished by the address build when it goes on.
    pub(crate) fn finish(self) -> Result<()> {
        let named: Vec<(&str, &Runs)> = TAGS.iter().copied().zip(self.runs.iter()).collect();
        let x = XRec {
            upto: self.upto,
            h: self.upto,
            stage: 0,
            fu: self.fu,
            txs: self.xt_on,
            tap: self.tap.as_ref().map(|t| {
                let (n, f, to, s) = t.rec();
                (n.to_string(), f, to, s)
            }),
            xrows: self.xrows.load(Ordering::Relaxed),
            next: named.iter().map(|(t, r)| (t.to_string(), r.next.load(Ordering::Relaxed))).collect(),
            files: named.iter().flat_map(|(t, r)| r.list().into_iter().map(move |p| (t.to_string(), p))).collect(),
        };
        let also = match &self.tap {
            Some(t) => t.span_files_upto(self.upto)?,
            None => Vec::new(),
        };
        let mut dirs = vec![self.dir.clone(), self.tmp.clone()];
        if let Some(t) = &self.tap {
            dirs.push(t.dir().to_path_buf());
        }
        self.db.x_write(self.c, &x, &also, &dirs, &Mutex::new(Default::default()))?;
        eprintln!("addrbuild: heights 1..={} extracted by the init build's pass ({} run files)", self.upto, x.files.len());
        Ok(())
    }

    /// The pass was cut short: nothing is kept.
    pub(crate) fn discard(self) {
        for r in &self.runs {
            r.remove();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        if let Some(t) = &self.tap {
            t.discard();
            self.db.index_init_tap_progress(self.c, 0, Some(false));
        }
    }
}

/// What the address build gets back from the join: run files per kind (addrbuild's kinds).
pub(crate) type KindRuns = Vec<(u8, PathBuf)>;
/// With them: the index files the join wrote itself (crate::ixdirect), for the caller to switch on.
pub(crate) type Joined = (KindRuns, Option<crate::ixdirect::AddrDirect>);

impl ChainDb {
    /// Step 1 of the address build for heights 1..=upto of a stored chain, by the join (see the
    /// module notes). Returns the run files of history, spends and address coins, in the
    /// address build's record format. False when stopped: what the last checkpoint recorded
    /// stays for the next start (docs/INDEXINIT.md §5), the rest is deleted.
    pub(crate) fn address_runs_by_join(&self, params: &ChainParams, upto: u32, tmp: &Path, stop: &AtomicBool, note: &mut dyn FnMut(String)) -> Result<Option<Joined>> {
        let c = params.chain_no;
        let dir = tmp.join(format!("join-{c}"));
        let direct = self.addr_direct_plan(params, upto)?;
        // A record of a build cut short: taken when it is for the same heights and plan and
        // every file it lists is there; else it goes with its files.
        let saved = self.x_saved(c);
        let rec = saved.clone().filter(|r| {
            self.ixbulk.ix_resume() && r.upto == upto && r.fu == direct.map(|d| d.upto) && r.txs == direct.is_some_and(|d| d.txs) && r.files.iter().all(|(_, p)| p.exists())
        });
        if rec.is_none() {
            if let Some(r) = saved {
                self.x_clear(c)?;
                for (_, p) in &r.files {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        // Scratch is what no record lists: the join's folder, and its rows beside the build's files.
        let keep: std::collections::HashSet<PathBuf> = rec.iter().flat_map(|r| r.files.iter().map(|(_, p)| p.clone())).collect();
        if rec.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        for d in [&dir, &tmp.to_path_buf()] {
            if let Ok(rd) = std::fs::read_dir(d) {
                let ours = format!("addr-{c}-join-");
                for e in rd.flatten() {
                    let p = e.path();
                    if (d == &dir || e.file_name().to_string_lossy().starts_with(&ours)) && p.is_file() && !keep.contains(&p) {
                        let _ = std::fs::remove_file(p);
                    }
                }
            }
        }
        std::fs::create_dir_all(&dir).map_err(io)?;
        let t0 = std::time::Instant::now();
        let r = self.join_inner(params, upto, tmp, &dir, direct, rec, stop, note);
        // With a record stored the folder stays for it (the address build deletes it once its
        // own record holds the run files).
        if self.x_saved(c).is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        if !matches!(r, Ok(Some((_, Some(_))))) {
            self.set_direct_progress(c, "addresses", None);
        }
        if let Ok(Some(_)) = &r {
            eprintln!("addrbuild: heights 1..={upto} joined in {:.1}s", t0.elapsed().as_secs_f64());
        }
        r
    }

    /// The init build's one pass over heights 1..=upto also writes step 1's extract (see
    /// [`OnePass`]): when it is on, the address build of this chain will take the join (the
    /// node says so: `set_ix_one_pass`), and the build's first step reads from block 1. A record
    /// of an earlier build goes, with its files and the scratch folder.
    pub(crate) fn one_pass_extract<'a>(&'a self, params: &'a ChainParams, upto: u32) -> Result<Option<OnePass<'a>>> {
        let c = params.chain_no;
        if !self.ixbulk.one_pass() || !self.ixbulk.ix_resume() {
            return Ok(None);
        }
        let Some(tmp) = self.ixbulk.one_pass_tmp.lock().unwrap().get(&c).cloned() else { return Ok(None) };
        if let Some(r) = self.x_saved(c) {
            self.x_clear(c)?;
            for (_, p) in &r.files {
                let _ = std::fs::remove_file(p);
            }
        }
        let dir = tmp.join(format!("join-{c}"));
        let _ = std::fs::remove_dir_all(&dir);
        if let Ok(rd) = std::fs::read_dir(&tmp) {
            let ours = format!("addr-{c}-join-");
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with(&ours) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        std::fs::create_dir_all(&dir).map_err(io)?;
        let direct = self.addr_direct_plan_at(params, upto, Some(upto))?;
        let (tap, mark) = match self.index_init_tap_at(params, upto) {
            Some((t, m)) => (Some(t), Some(m)),
            None => (None, None),
        };
        Ok(Some(OnePass {
            db: self,
            c,
            cash: params.format.cash,
            upto,
            runs: kinds(&dir, &tmp, c),
            dir,
            tmp,
            fu: direct.map(|d| d.upto),
            xt_on: direct.is_some_and(|d| d.txs),
            xrows: AtomicU64::new(0),
            tap,
            _mark: mark,
        }))
    }

    /// Tests and timing: the init build's one pass over the stored blocks 1..=tip (nothing but
    /// its tx index rows kept: no coin set, no rules), with step 1's extract when it applies
    /// (`set_ix_one_pass`). Its tx index rows (sorted), and whether the extract was recorded.
    #[doc(hidden)]
    pub fn ix_one_pass_read(&self, params: &ChainParams, scratch: &Path) -> Result<(Vec<(Vec<u8>, Vec<u8>)>, bool)> {
        let c = params.chain_no;
        let to = self.tip(c)?.map(|t| t.height).unwrap_or(0);
        let plan = crate::initpass::Plan { from: 1, to, txs_from: Some(1), rules_from: None, coins: false, budget: usize::MAX, threads: 2, all_scripts: false, join: None, feed: None };
        let x = self.one_pass_extract(params, to)?;
        let p = self.init_pass_with(params, &plan, x.as_ref(), scratch, &AtomicBool::new(false), &mut |_| {})?;
        let recorded = x.is_some();
        if let Some(x) = x {
            x.finish()?;
        }
        let mut rows = Vec::new();
        if let Some(mut s) = p.txs {
            while let Some(kv) = s.next_kv()? {
                rows.push(kv);
            }
        }
        // (The rows of one key in value order, as TXS holds them: from the extract's runs they
        // may come in another order than from runs of their own.)
        rows.sort();
        Ok((rows, recorded))
    }

    /// Step 1's record and its files go (an address build that does not take the join).
    pub(crate) fn x_drop(&self, c: u16, tmp: &Path) -> Result<()> {
        if let Some(r) = self.x_saved(c) {
            self.x_clear(c)?;
            for (_, p) in &r.files {
                let _ = std::fs::remove_file(p);
            }
            self.x_done(c, tmp);
        }
        Ok(())
    }

    fn x_saved(&self, c: u16) -> Option<XRec> {
        self.store(c).read(|r| r.get(STATE, &k_state(c, X_STATE))).ok().flatten().and_then(|v| XRec::decode(&v))
    }

    pub(crate) fn x_clear(&self, c: u16) -> Result<()> {
        self.wstore(c)?.write(|w| {
            w.del(STATE, &k_state(c, X_STATE))?;
            Ok(())
        })
    }

    /// The files of step 1's records (kept by the cleanup at start).
    pub(crate) fn x_files(&self) -> Vec<PathBuf> {
        self.stores()
            .iter()
            .flat_map(|s| s.read(|r| r.scan_prefix(STATE, b"")).unwrap_or_default())
            .filter(|(k, _)| k.len() > 2 && &k[2..] == X_STATE.as_bytes())
            .filter_map(|(_, v)| XRec::decode(&v))
            .flat_map(|r| r.files.into_iter().map(|(_, p)| p))
            .collect()
    }

    /// A checkpoint of step 1 (docs/INDEXINIT.md §5): the files it lists (and the stream's
    /// span files, the folders) to the disk, then the record, synced. Files synced at an earlier
    /// checkpoint are not synced again.
    fn x_write(&self, c: u16, x: &XRec, also: &[PathBuf], dirs: &[PathBuf], synced: &Mutex<std::collections::HashSet<PathBuf>>) -> Result<()> {
        for p in x.files.iter().map(|(_, p)| p).chain(also) {
            if !synced.lock().unwrap().contains(p) {
                sync_file(p).map_err(io)?;
                synced.lock().unwrap().insert(p.clone());
            }
        }
        // Windows can't open a folder as a file (and NTFS keeps a file's name with the file).
        #[cfg(not(windows))]
        for d in dirs {
            std::fs::File::open(d).and_then(|f| f.sync_all()).map_err(io)?;
        }
        #[cfg(windows)]
        let _ = dirs;
        let s = self.wstore(c)?;
        s.write(|w| w.put(STATE, &k_state(c, X_STATE), &x.encode()))?;
        s.sync()
    }

    /// The address build recorded step 1's run files (in the write that deletes step 1's own
    /// record): the join's folder goes.
    pub(crate) fn x_done(&self, c: u16, tmp: &Path) {
        let _ = std::fs::remove_dir_all(tmp.join(format!("join-{c}")));
    }

    #[allow(clippy::too_many_arguments)]
    fn join_inner(&self, params: &ChainParams, upto: u32, tmp: &Path, dir: &Path, direct: Option<crate::ixdirect::AddrDirect>, xrec: Option<XRec>, stop: &AtomicBool, note: &mut dyn FnMut(String)) -> Result<Option<Joined>> {
        use crate::addrbuild::{hist_val, COIN, HIST, SPEND};
        let c = params.chain_no;
        let resume = self.ixbulk.ix_resume();
        let (t_runs, m_runs, s_runs) = (Runs::new(dir, "t"), Runs::new(dir, "m"), Runs::new(dir, "s"));
        // The rows the address build goes on with: beside its other run files, not in the scratch folder.
        let (hist, spend, coin) = (Runs::new(tmp, &format!("addr-{c}-join-H")), Runs::new(tmp, &format!("addr-{c}-join-S")), Runs::new(tmp, &format!("addr-{c}-join-B")));
        let span = upto as u64;
        // Index files written on the way (crate::ixdirect): rows at or below `fu` go to run
        // files sorted by the files' keys instead of the table runs.
        let fu: Option<u32> = direct.map(|d| d.upto);
        let filed = |h: u32| fu.is_some_and(|f| h <= f);
        let (xh, xp, xt) = (Runs::new(dir, "xh"), Runs::new(dir, "xp"), Runs::new(dir, "xt"));
        let joined = Runs::new(dir, "j");
        let xt_on = direct.is_some_and(|d| d.txs);
        let xrows = AtomicU64::new(0);
        // Every kind by its tag in the record.
        let named: [(&str, &Runs); 10] = [("t", &t_runs), ("m", &m_runs), ("s", &s_runs), ("H", &hist), ("S", &spend), ("B", &coin), ("xh", &xh), ("xp", &xp), ("xt", &xt), ("j", &joined)];
        let (from_h, stage) = match &xrec {
            Some(r) => {
                for (tag, runs) in &named {
                    let files: Vec<PathBuf> = r.files.iter().filter(|(t, _)| t == tag).map(|(_, p)| p.clone()).collect();
                    let next = r.next.iter().find(|(t, _)| t == tag).map(|(_, n)| *n).unwrap_or(0);
                    runs.adopt(files, next);
                }
                xrows.store(r.xrows, Ordering::Relaxed);
                note(format!("building addresses: step 1 of 4, going on from block {} of {upto} (kept from before the restart)", (r.h + 1).min(upto)));
                (r.h + 1, r.stage)
            }
            None => (1, 0),
        };
        if let Some(f) = fu {
            self.set_direct_progress(c, "addresses", Some(crate::ixbulk::PhaseProgress { state: 0, at: (from_h - 1).min(f + 1) as u64, of: f as u64 + 1, unit: "blocks", note: String::new() }));
        }
        // 1. Extract.
        let notes = Mutex::new(Vec::<String>::new());
        // An index of this chain waiting for its bulk build (crate::ixbulk): its stream is
        // written by this same read, so the stored blocks are read once for both. Going on
        // after a restart: the stream the record names, if the index still waits for it.
        let (tap, tap_mark) = match &xrec {
            None => match self.index_init_tap(params, upto) {
                Some((t, m)) => (Some(t), Some(m)),
                None => (None, None),
            },
            Some(r) => match r.tap.as_ref().filter(|_| r.stage == 0) {
                Some((name, from, to, slim)) => match self.index_init_tap_resume(params, name, *from, *to, *slim, r.h, upto) {
                    Some((t, m)) => (Some(t), Some(m)),
                    None => (None, None),
                },
                None => (None, None),
            },
        };
        let tap = tap.as_ref();
        // Heights read before this round (the rounds between checkpoints).
        let base = AtomicU64::new(from_h as u64 - 1);
        let progress = |done: u64, now: &[u32]| {
            let done = base.load(Ordering::Relaxed) + done;
            self.set_step(c, 0, done.min(span), span, "blocks", 1);
            if tap.is_some() {
                self.index_init_tap_progress(c, done, None);
            }
            let now: Vec<String> = now.iter().map(|h| h.to_string()).collect();
            notes.lock().unwrap().push(format!("building addresses: step 1 of 4, reading the stored blocks (block {} of {upto}; threads at {})", done.min(span), now.join(", ")));
        };
        self.set_step(c, 0, (from_h as u64 - 1).min(span), span, "blocks", 1);
        // A checkpoint (docs/INDEXINIT.md §5): what each kind holds now (kinds already merged
        // hold nothing) and the stream's span files to `h`, taken at once; synced and recorded
        // by a thread of its own while the work goes on (the next record waits for it).
        let records = AtomicU32::new(0);
        let synced = Mutex::new(std::collections::HashSet::<PathBuf>::new());
        let mut dirs = vec![dir.to_path_buf(), tmp.to_path_buf()];
        if let Some(t) = tap {
            dirs.push(t.dir().to_path_buf());
        }
        let snapshot = |h: u32, stage: u8| -> Result<(XRec, Vec<PathBuf>)> {
            let tap = tap.filter(|_| stage == 0);
            let x = XRec {
                upto,
                h,
                stage,
                fu,
                txs: xt_on,
                tap: tap.map(|t| {
                    let (n, f, to, s) = t.rec();
                    (n.to_string(), f, to, s)
                }),
                xrows: xrows.load(Ordering::Relaxed),
                next: named.iter().map(|(t, r)| (t.to_string(), r.next.load(Ordering::Relaxed))).collect(),
                files: named.iter().flat_map(|(t, r)| r.list().into_iter().map(move |p| (t.to_string(), p))).collect(),
            };
            Ok((x, match tap {
                Some(t) => t.span_files_upto(h)?,
                None => Vec::new(),
            }))
        };
        std::thread::scope(|bg| -> Result<Option<Joined>> {
            // Tests: leave as a crash would after this record (heights to read first).
            let pending: Mutex<Option<std::thread::ScopedJoinHandle<'_, Result<()>>>> = Mutex::new(None);
            // Files to delete once the pending record (which no longer lists them) is written.
            let after_saved: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
            let wait_saved = || -> Result<()> {
                let h = pending.lock().unwrap().take();
                if let Some(h) = h {
                    h.join().unwrap_or_else(|_| Err(err("a checkpoint's write failed")))?;
                }
                for p in after_saved.lock().unwrap().drain(..) {
                    let _ = std::fs::remove_file(p);
                }
                Ok(())
            };
            let save = |h: u32, stage: u8| -> Result<()> {
                wait_saved()?;
                let (x, also) = snapshot(h, stage)?;
                let (synced, dirs) = (&synced, &dirs);
                *pending.lock().unwrap() = Some(bg.spawn(move || self.x_write(c, &x, &also, dirs, synced)));
                records.fetch_add(1, Ordering::Relaxed);
                Ok(())
            };
            let cut = || -> Option<u32> {
                let v = self.ixbulk.ix_cut.load(Ordering::Relaxed);
                ((v >> 32) as u32 != 0 && records.load(Ordering::Relaxed) == (v >> 32) as u32).then(|| {
                    self.ixbulk.ix_cut.store(0, Ordering::Relaxed);
                    v as u32
                })
            };
            let state = || (Buf::new(&t_runs), Buf::new(&m_runs), Buf::new(&s_runs), Buf::new(&hist), crate::ixbulk::TapState::default(), Buf::new(&xh), Buf::new(&xt));
            let each = |st: &mut St<'_>, h: u32, b: u32, txs: &[(u32, Vec<u8>)]| -> Result<()> {
                if let Some(t) = tap {
                    t.begin(&mut st.4, h, b)?;
                }
                for (p, raw) in txs {
                    let tx = Tx::parse_with(raw, &params.format).map_err(|e| err(e.to_string()))?;
                    extract_tx(c, params.format.cash, fu, xt_on, &xrows, tap, st, h, b, *p, &tx)?;
                }
                Ok(())
            };
            let done = |st: St<'_>| finish_st(st, tap);
            let all = [&t_runs, &m_runs, &s_runs, &hist, &spend, &coin, &xh, &xp, &xt, &joined];
            // Cut short: with a record, what it lists stays (the rest goes); else everything goes.
            let gone = |all: &[&Runs]| match wait_saved().ok().and_then(|_| self.x_saved(c)) {
                Some(r) => {
                    let keep: std::collections::HashSet<PathBuf> = r.files.into_iter().map(|(_, p)| p).collect();
                    all.iter().for_each(|x| x.keep_only(&keep));
                }
                None => all.iter().for_each(|r| r.remove()),
            };
            let ck = match self.ixbulk.ix_checkpoint.load(Ordering::Relaxed) {
                0 => CHECKPOINT_HEIGHTS,
                n => n,
            };
            // The read, in rounds between checkpoints (one round when they are off): at the end of
            // a round every reader has written what it holds, so heights 1..=its end are whole on
            // disk. 0 read, 1 stopped, 2 left as a crash (tests).
            let rounds = || -> Result<u8> {
                let mut h0 = from_h;
                while stage == 0 && h0 <= upto {
                    let h1 = if resume { h0.saturating_add(ck - 1).min(upto) } else { upto };
                    base.store(h0 as u64 - 1, Ordering::Relaxed);
                    if !read_blocks_tapered(self, params, h0, h1, resume, stop, &progress, state, &each, &done)? {
                        return Ok(1);
                    }
                    if resume {
                        save(h1, 0)?;
                        notes.lock().unwrap().push(format!("building addresses: step 1 of 4, checkpoint at block {h1} of {upto} (a restart goes on from here)"));
                        if let Some(more) = cut() {
                            wait_saved()?;
                            if more > 0 && h1 < upto {
                                base.store(h1 as u64, Ordering::Relaxed);
                                // Read on, but leave without a checkpoint, as a crash would.
                                read_blocks(self, params, h1 + 1, h1.saturating_add(more).min(upto), stop, &progress, state, &each, &|st| {
                                    drop(st);
                                    Ok(())
                                })?;
                            }
                            return Ok(2);
                        }
                    }
                    h0 = h1 + 1;
                }
                Ok(0)
            };
            let read = std::thread::scope(|sc| {
                let h = sc.spawn(rounds);
                // Notes come from this thread (`note` isn't Sync).
                loop {
                    let fin = h.is_finished();
                    for n in notes.lock().unwrap().drain(..) {
                        note(n);
                    }
                    if fin {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(if cfg!(test) { 1 } else { 500 }));
                }
                h.join().unwrap()
            });
            for n in notes.lock().unwrap().drain(..) {
                note(n);
            }
            if matches!(read, Ok(2)) {
                return Ok(None);
            }
            if !matches!(read, Ok(0)) {
                let _ = wait_saved();
            }
            if let Some(t) = tap {
                // The stream is whole once every block was read, whatever becomes of the join. Cut
                // short with a record naming it, it stays for the next start.
                if matches!(read, Ok(0)) && t.finish().is_ok() {
                    self.index_init_tap_progress(c, span, Some(true));
                } else {
                    if !self.x_saved(c).is_some_and(|r| r.tap.is_some()) {
                        t.discard();
                    }
                    self.index_init_tap_progress(c, 0, Some(false));
                }
            }
            drop(tap_mark);
            match read {
                Ok(0) => {}
                Ok(_) => {
                    gone(&all);
                    return Ok(None);
                }
                Err(e) => {
                    gone(&all);
                    return Err(e);
                }
            }
            self.set_step(c, 0, span, span, "blocks", 1);
            let stopped = || stop.load(Ordering::Relaxed);
            // The merges' inputs: with checkpoints they stay until the record that no longer
            // lists them is written (a restart in a merge runs the merge again from them).
            let sorted = |r: &Runs| -> Result<(Sorted, Vec<PathBuf>)> {
                let files = r.take();
                if resume {
                    Ok((Sorted::keeping(files.clone())?, files))
                } else {
                    Ok((Sorted::from_runs(files)?, Vec::new()))
                }
            };
            let rm = |files: Vec<PathBuf>| files.into_iter().for_each(|p| drop(std::fs::remove_file(p)));
            // After a merge: its record (stage 2 only when index files are written next: else the
            // address build's own record follows at once); its inputs go once that is written.
            let cut_here = |stage: u8, used: Vec<PathBuf>| -> Result<bool> {
                if !resume {
                    rm(used);
                    return Ok(false);
                }
                if stage == 2 && direct.is_none() {
                    return Ok(false);
                }
                save(upto, stage)?;
                after_saved.lock().unwrap().extend(used);
                if cut().is_some() {
                    wait_saved()?;
                    return Ok(true);
                }
                Ok(false)
            };

            // 2. Each spend to its transaction's place (a txid stored twice, BIP30-style: the copy
            // with the highest block number and position, as `locate` takes the latest stored copy).
            if stage == 0 {
                let mut used = Vec::new();
                let res = (|| -> Result<bool> {
                    let (mut ts, tf) = sorted(&t_runs)?;
                    let (mut ss, sf) = sorted(&s_runs)?;
                    used.extend(tf);
                    used.extend(sf);
                    let mut out = Buf::new(&joined);
                    let mut t_cur: Option<(Vec<u8>, [u8; 8])> = None;
                    let mut t_next = ts.next_kv()?;
                    let mut n = 0u64;
                    while let Some((sk, sv)) = ss.next_kv()? {
                        n += 1;
                        if n.is_multiple_of(CHECK_EVERY) {
                            if stopped() {
                                return Ok(false);
                            }
                            note(format!("building addresses: step 1 of 4, finding each spent coin's transaction ({n} inputs)"));
                        }
                        let txid = &sk[..32];
                        if t_cur.as_ref().is_none_or(|(k, _)| k.as_slice() != txid) {
                            t_cur = None;
                            while let Some((tk, _)) = &t_next {
                                if tk.as_slice() >= txid {
                                    break;
                                }
                                t_next = ts.next_kv()?;
                            }
                            while let Some((tk, tv)) = &t_next {
                                if tk.as_slice() != txid {
                                    break;
                                }
                                let bp: [u8; 8] = tv[..8].try_into().unwrap();
                                if t_cur.as_ref().is_none_or(|(_, cur)| bp > *cur) {
                                    t_cur = Some((tk.clone(), bp));
                                }
                                t_next = ts.next_kv()?;
                            }
                        }
                        let Some((_, bp)) = &t_cur else {
                            return Err(err(format!("block {}: a spent coin's transaction is missing", be_u32(&sv, 0))));
                        };
                        // Spent outpoint (block number, position, vout) -> the input's place.
                        let mut k = bp.to_vec();
                        k.extend_from_slice(&sk[32..36]);
                        out.push(rec(&k, &sv))?;
                    }
                    out.flush()?;
                    Ok(true)
                })();
                match res {
                    Ok(true) => {}
                    other => {
                        if !resume {
                            joined.remove();
                        }
                        gone(&all);
                        return other.map(|_| None);
                    }
                }
                if cut_here(1, used)? {
                    return Ok(None);
                }
            }

            // 3. Each spend to its coin; outputs nothing spent are address coins.
            if stage <= 1 {
                let mut used = Vec::new();
                let res = (|| -> Result<bool> {
                    let (mut ms, mf) = sorted(&m_runs)?;
                    let (mut js, jf) = sorted(&joined)?;
                    used.extend(mf);
                    used.extend(jf);
                    let (mut hb, mut sb, mut cb) = (Buf::new(&hist), Buf::new(&spend), Buf::new(&coin));
                    let (mut xhb, mut xpb) = (Buf::new(&xh), Buf::new(&xp));
                    let mut j_next = js.next_kv()?;
                    let mut n = 0u64;
                    while let Some((mk, mv)) = ms.next_kv()? {
                        n += 1;
                        if n.is_multiple_of(CHECK_EVERY) {
                            if stopped() {
                                return Ok(false);
                            }
                            note(format!("building addresses: step 1 of 4, matching spends to their coins ({n} outputs)"));
                        }
                        // Spends of outputs that don't exist (no such vout) give no rows, as before.
                        while let Some((jk, _)) = &j_next {
                            if jk.as_slice() >= mk.as_slice() {
                                break;
                            }
                            j_next = js.next_kv()?;
                        }
                        let (h, value) = (be_u32(&mv, 0), u64::from_be_bytes(mv[4..12].try_into().unwrap()));
                        let sid: [u8; 21] = mv[12..33].try_into().unwrap();
                        let (b, p, vout) = (be_u32(&mk, 0), be_u32(&mk, 4), be_u32(&mk, 8));
                        let mut spent = false;
                        while let Some((jk, jv)) = &j_next {
                            if jk.as_slice() != mk.as_slice() {
                                break;
                            }
                            spent = true;
                            // jv: height | block number | position | vin | the spender's txid prefix.
                            let sh = be_u32(jv, 0);
                            let t12: [u8; 12] = jv[16..28].try_into().unwrap();
                            if filed(sh) {
                                // Filed under the spender's height: the coin by its height and position,
                                // the spender by its height, position and input.
                                let (sp, vin) = (be_u32(jv, 8), be_u32(jv, 12));
                                xpb.push(rec(&crate::ixfile::spend_row(h, p, vout, 0, 0, 0)[..12], &crate::ixfile::spend_row(0, 0, 0, sh, sp, vin)[12..]))?;
                                xhb.push(rec(&crate::ixfile::hist_row(&sid, sh, sp, 0, 0)[..29], &hist_val(0, value)))?;
                                xrows.fetch_add(2, Ordering::Relaxed);
                            } else {
                                sb.push(rec(&k_pos(c, b, p, vout), &jv[4..16]))?;
                                hb.push(rec(&k_hist(c, &sid, sh, &t12), &hist_val(0, value)))?;
                            }
                            j_next = js.next_kv()?;
                        }
                        if !spent && mv[33] == 0 {
                            let mut v = value.to_le_bytes().to_vec();
                            v.extend_from_slice(&h.to_le_bytes());
                            cb.push(rec(&k_by_script(c, &sid, b, p, vout), &v))?;
                        }
                    }
                    hb.flush()?;
                    sb.flush()?;
                    cb.flush()?;
                    xhb.flush()?;
                    xpb.flush()?;
                    Ok(true)
                })();
                match res {
                    Ok(true) => {}
                    other => {
                        gone(&all);
                        return other.map(|_| None);
                    }
                }
                if cut_here(2, used)? {
                    return Ok(None);
                }
            }
            // 4. The settled rows into their index files, read back and checked (the caller
            // switches them on in the write that records the run files below).
            if let Some(d) = &direct {
                let res = (|| {
                    let (h, _) = sorted(&xh)?;
                    let (p, _) = sorted(&xp)?;
                    let t = if d.txs { Some(sorted(&xt)?.0) } else { None };
                    self.addr_direct_write(params, d, h, p, t, xrows.load(Ordering::Relaxed), stop, note)
                })();
                match res {
                    Ok(true) => {}
                    other => {
                        gone(&all);
                        return other.map(|_| None);
                    }
                }
            }
            let mut out: KindRuns = Vec::new();
            for (kind, r) in [(HIST, &hist), (SPEND, &spend), (COIN, &coin)] {
                out.extend(r.take().into_iter().map(|p| (kind, p)));
            }
            wait_saved()?;
            Ok(Some((out, direct)))
        })
    }

    /// The tx index rows (txid prefix → block number, position) of the stored blocks `bs`,
    /// read and hashed by several threads, each block's rows sorted into run files; merged.
    pub(crate) fn txs_rows_sorted(&self, params: &ChainParams, bs: &[u32], tmp: &Path, stop: &AtomicBool, note: &mut dyn FnMut(String)) -> Result<Sorted> {
        let c = params.chain_no;
        let runs = Runs::new(tmp, &format!("txs-{c}"));
        let next = AtomicUsize::new(0);
        let read = AtomicUsize::new(0);
        let failed: Mutex<Option<StoreError>> = Mutex::new(None);
        let threads = crate::cpushare::threads(crate::cpushare::all_cores().min(8));
        const CHUNK: usize = if cfg!(test) { 3 } else { 500 };
        let work = || -> Result<()> {
            let mut buf = Buf::new(&runs);
            loop {
                if stop.load(Ordering::Relaxed) || failed.lock().unwrap().is_some() {
                    break;
                }
                crate::cpushare::pace();
                crate::pace::wait(c);
                let i = next.fetch_add(CHUNK, Ordering::Relaxed);
                if i >= bs.len() {
                    break;
                }
                let chunk = &bs[i..(i + CHUNK).min(bs.len())];
                self.store(c).read(|r| {
                    for &b in chunk {
                        for (k, raw) in r.scan_prefix(BLOCK_TX, &k_block(c, b))? {
                            let p = be_u32(&k, k.len() - 4);
                            let txid = crate::db::row_txid(&raw, params)?;
                            let mut bp = b.to_be_bytes().to_vec();
                            bp.extend_from_slice(&p.to_be_bytes());
                            buf.push(rec(&k_txs(c, &txid.t12()), &bp))?;
                        }
                    }
                    Ok(())
                })?;
                read.fetch_add(chunk.len(), Ordering::Relaxed);
            }
            buf.flush()
        };
        std::thread::scope(|sc| {
            let (work, failed) = (&work, &failed);
            let hs: Vec<_> = (0..threads).map(|_| sc.spawn(move || if let Err(e) = work() { failed.lock().unwrap().get_or_insert(e); })).collect();
            let mut last = std::time::Instant::now();
            while hs.iter().any(|h| !h.is_finished()) {
                std::thread::sleep(std::time::Duration::from_millis(if cfg!(test) { 1 } else { 200 }));
                if last.elapsed() >= std::time::Duration::from_secs(if cfg!(test) { 0 } else { 60 }) {
                    note(format!("transaction index: reading block {} of {} ({threads} threads)", read.load(Ordering::Relaxed), bs.len()));
                    last = std::time::Instant::now();
                }
            }
        });
        if let Some(e) = failed.into_inner().unwrap() {
            runs.remove();
            return Err(e);
        }
        if stop.load(Ordering::Relaxed) {
            runs.remove();
            return Err(err("stopped"));
        }
        runs.sorted()
    }
}

/// Write a file's data to the disk. Windows flushes only through a handle that may write
/// (FlushFileBuffers on a read-only one is "Access is denied"); elsewhere a read-only open does.
fn sync_file(p: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new().read(true).write(cfg!(windows)).open(p)?.sync_all()
}
