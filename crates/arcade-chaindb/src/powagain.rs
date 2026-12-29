//! Mined blocks again after a staked chain's pause ([`arcade_chain::pow::PowAgain`]: Kotia from
//! 2027-01-01) over what an older release stored. One that didn't know the rule refused the first
//! mined block and marked it invalid (or, its stake checks not on yet, kept it and marked its stake
//! row bad), and counted a mined header as much as a staked one. An arcade updated after that day
//! would stay where it stopped, so it is put right once, before the first new headers.

use crate::db::{header_rec, mtp_at, pick_best, put_hdr, ChainDb, Rd, STATUS_HEADER, STATUS_INVALID, UNDO_DEPTH};
use crate::schema::{k_header, k_height, HDR, HEADERS};
use arcade_chain::params::{median_time_below, ChainParams, PowCheck, MEDIAN_TIME_SPAN};
use arcade_chain::{Hash256, Header};
use arcade_store::Result;

/// STATE: what an older release stored was gone over.
const DONE: &str = "pow_again_checked";

impl ChainDb {
    /// Once per chain with the rule: from where mining is allowed again, every branch, clear the invalid marks (a
    /// block that is really bad is marked again when it comes up), set each header's total work as this release
    /// counts it, take the best header again, and work out again the stake rows marked bad. The headers are one
    /// write, the rows short ones, and it is noted as done after both: stopped anywhere, it starts over and finds
    /// what it did in order. Before that time, and on a new copy, there is nothing to change.
    pub(crate) fn pow_again_recheck(&self, params: &ChainParams) -> Result<()> {
        let c = params.chain_no;
        let (Some(again), Some(from)) = (params.pow_again(), params.staked_from()) else { return Ok(()) };
        if self.state_text(c, DONE)?.is_some() {
            return Ok(());
        }
        let tip = self.tip(c)?.map_or(0, |t| t.height);
        // The connected chain's first height where a mined block is allowed (past its tip if none is yet). The
        // median time only grows, so it is found by halving.
        let first = self.store(c).read(|r| {
            let (mut lo, mut hi) = (from, (tip + 1).max(from));
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if mtp_at(r, c, mid - 1)?.is_some_and(|t| t >= again.mtp) { hi = mid } else { lo = mid + 1 }
            }
            Ok(lo)
        })?;
        // Other branches may get there lower: as far down as a reorg goes.
        let floor = from.max(first.saturating_sub(UNDO_DEPTH));
        let (cleared, weighed) = self.wstore(c)?.write(|w| {
            let (mut cleared, mut weighed) = (0u32, 0u32);
            // The headers under the one looked at, parent first; slid along while each is built on the last.
            let mut below: (Hash256, Vec<Header>) = (Hash256::ZERO, Vec::new());
            for height in floor.. {
                let rows = w.scan(HDR, &k_height(c, height))?;
                if rows.is_empty() {
                    break;
                }
                for (_, d) in rows {
                    let header = Header::parse(d[..80].try_into().unwrap());
                    // (A block's time is after its parent's median time.)
                    if header.time <= again.mtp {
                        continue;
                    }
                    let hash = params.block_id(&header);
                    let (Some(mut rec), Some(parent)) = (header_rec(w, c, &hash)?, header_rec(w, c, &header.prev)?) else { continue };
                    if below.0 != header.prev {
                        below = (header.prev, headers_from(w, c, header.prev)?);
                    }
                    let under = below.1.clone();
                    below.0 = hash;
                    below.1.insert(0, header);
                    below.1.truncate(MEDIAN_TIME_SPAN);
                    if median_time_below(height, &under).is_none_or(|t| t < again.mtp) {
                        continue;
                    }
                    if rec.status == STATUS_INVALID {
                        rec.status = STATUS_HEADER;
                        w.put(HEADERS, &k_header(c, &hash.0), &rec.index_value())?;
                        cleared += 1;
                    }
                    // (After the pause no block counts its bits, so whether its work was checked makes no difference.)
                    let mine = params.header_work(header.bits, PowCheck::NotCheckable, height, params.mined_again(&header, height, &under));
                    let work = parent.work.checked_add(mine).unwrap_or(rec.work);
                    if work != rec.work {
                        rec.work = work;
                        put_hdr(w, c, height, &hash, &rec.data_value())?;
                        weighed += 1;
                    }
                }
            }
            if cleared + weighed > 0 {
                // (A header built on one that stays invalid is marked again with it.)
                pick_best(w, params, floor - 1, true, None)?;
            }
            Ok((cleared, weighed))
        })?;
        if cleared + weighed > 0 {
            eprintln!("{}: mined blocks are allowed again: {cleared} headers an older release refused are tried again, {weighed} weighed anew", params.key);
        }
        self.stake_redo_bad(params, first)?;
        self.set_state_text(c, DONE, Some("1"))
    }
}

/// Up to MEDIAN_TIME_SPAN stored headers from `at` down.
fn headers_from<R: Rd>(r: &R, c: u16, mut at: Hash256) -> Result<Vec<Header>> {
    let mut v = Vec::with_capacity(MEDIAN_TIME_SPAN);
    while v.len() < MEDIAN_TIME_SPAN {
        let Some(rec) = header_rec(r, c, &at)? else { break };
        v.push(rec.header);
        at = rec.header.prev;
    }
    Ok(v)
}
