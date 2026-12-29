//! Confirmations that count for money (swaps, payments, "confirmed" balances).
//!
//! On most chains a block on top of a payment is a confirmation: each header's work is checked
//! and its bits are tied to the chain's difficulty (MAX_EASIER or the retarget rule), so a block
//! costs what the chain's blocks cost. Where that does not hold
//! ([`ChainParams::confirms_by_proven_work`]: DigiByte, Kotia, Wojakcoin) a header at the
//! minimum difficulty, or one whose work can't be checked here (DigiByte's Groestl, Qubit and
//! Odocrypt; Kotia's staked blocks), still extends the tip, and costs next to nothing to make.
//! Sync lets such headers count only the chain's minimum work (ChainParams::header_work), so
//! they can't outweigh a real block, but they are still blocks, and a payment in one, or under
//! a run of them, proves nothing.
//!
//! So on those chains confirmations are counted in proven work: a block's counted work less the
//! minimum every block counts anyway, which is zero for a header whose work wasn't checked or
//! that sits at the minimum difficulty. The proven work from the payment's block to the tip is
//! measured against the chain's own: the average proven work per block over [`REFERENCE_SPAN`]
//! blocks ending [`REFERENCE_DEPTH`] under the tip (blocks a branch served now can only change
//! by replacing more than the undo window), taken [`PROVEN_SHARE`] times to allow for the way
//! real blocks vary (DigiByte's algorithms differ in work by orders of magnitude, and three of
//! its five carry none that is checked here). The count is never more than the plain depth. A
//! chain with no proven work in that stretch confirms nothing (Kotia after its last
//! proof-of-work height, until its stake checks are on): there the answer is 0, and money paths
//! refuse the chain.
//!
//! On the chains of [`ChainParams::confirms_by_usual_work`] (Dogecoin, Litecoin, Bitcoin, Bellscoin,
//! Luckycoin, Junkcoin, Shibacoin, Flopcoin) confirmations are counted by work: the work from the payment's
//! block to the tip, in blocks of the chain's usual work. That is the average of the [`NEAR`] blocks right
//! under the payment's, or of the reference stretch where that is more, a block with [`USUAL`] of it counting
//! as whole (difficulties drift). Never more than the depth, and the plain depth once [`SETTLED`] usual
//! blocks' work lies on it. In the chain's ordinary blocks that is the depth; after a sharp fall in
//! difficulty a payment waits for a few more.
//!
//! A staked chain past its last proof-of-work height ([`ChainParams::staked_from`]: Kotia)
//! counts staked blocks whose stake was checked here as they connected (crate::stake) instead:
//! the plain depth when every block from the payment's up to the tip was checked, 0 if any one
//! of them wasn't, and 0 while the checks are not on. Deeper than [`STAKE_RUN`] blocks under a
//! checked run, the plain depth. Blocks mined there again (crate::stake's MARK_MINED) don't break the
//! run, but are not counted: they are cheap beside staked ones.

use crate::db::{ChainDb, UNDO_DEPTH};
use arcade_chain::params::ChainParams;
use arcade_chain::pow::U256;
use arcade_store::Result;

/// How far under the tip the reference stretch ends.
pub const REFERENCE_DEPTH: u32 = UNDO_DEPTH;
/// How many blocks the reference stretch spans.
pub const REFERENCE_SPAN: u32 = 1000;
/// A block confirms with 1/PROVEN_SHARE of the reference's average proven work per block.
pub const PROVEN_SHARE: u64 = 2;
/// Blocks right under a payment's own whose work says what a block costs then.
pub const NEAR: u32 = 100;
/// The part of the usual work that is a whole block still (numerator, denominator). On a chain that sets its difficulty
/// anew every block, ordinary blocks are often a quarter easier than the usual one; one of half its work is not whole.
pub const USUAL: (u64, u64) = (3, 5);
/// This many usual blocks' work on a payment settles it: the plain depth from there on (a chain that lost most of its
/// miners for good still shows its old payments as deep as they are).
pub const SETTLED: u64 = 100;
/// On a staked chain: checked blocks from the tip down that settle every payment under them.
pub const STAKE_RUN: u32 = UNDO_DEPTH;

/// Counts confirmations for money on one chain, as of its tip when made ([`ChainDb::money_depth`]).
pub struct MoneyDepth<'a> {
    db: &'a ChainDb,
    params: &'a ChainParams,
    tip: Option<(u32, U256)>,
    /// None: the plain depth (a chain whose blocks' work is all checked and bounded). Some:
    /// the reference stretch's proven work and its length in blocks.
    reference: Option<(U256, u32)>,
    /// A staked chain past its last proof-of-work height: whether its checks are on, and how
    /// many blocks from the tip down were found checked so far (Err: that many, then one that
    /// wasn't). Of those, the mined ones: how far under the tip each is, in order.
    stake: Option<(bool, std::cell::Cell<std::result::Result<u32, u32>>, std::cell::RefCell<Vec<u32>>)>,
    /// Counted in blocks of the chain's usual work: the reference stretch's work and its length in blocks (none on a
    /// chain no longer than that is deep: the blocks near a payment say it alone).
    usual: Option<Option<(U256, u32)>>,
}

impl ChainDb {
    /// While `on`, nothing on the chain counts for money ([`ChainDb::money_depth`]: no confirmations): its copy here is
    /// a branch the network isn't on (the ARCADE chain on an arcade left behind by its rules, arcaded's arcbehind).
    pub fn hold_money(&self, chain_no: u16, on: bool) {
        let mut held = self.money_held.write().unwrap_or_else(|e| e.into_inner());
        if on {
            held.insert(chain_no);
        } else {
            held.remove(&chain_no);
        }
    }

    /// Confirmations for money on `params`'s chain (see the module doc).
    pub fn money_depth<'a>(&'a self, params: &'a ChainParams) -> Result<MoneyDepth<'a>> {
        self.money_depth_with(params, REFERENCE_DEPTH, REFERENCE_SPAN)
    }

    /// [`ChainDb::money_depth`] with the reference stretch `span` blocks long, ending `depth`
    /// under the tip (all of a chain no higher than `depth`).
    pub fn money_depth_with<'a>(&'a self, params: &'a ChainParams, depth: u32, span: u32) -> Result<MoneyDepth<'a>> {
        let c = params.chain_no;
        let mut m = MoneyDepth { db: self, params, tip: None, reference: None, stake: None, usual: None };
        let Some(tip) = self.tip(c)? else { return Ok(m) };
        let Some(tip_work) = self.work_at(c, tip.height)? else { return Ok(m) };
        if self.money_held.read().unwrap_or_else(|e| e.into_inner()).contains(&c) {
            return Ok(m);
        }
        m.tip = Some((tip.height, tip_work));
        if params.staked_from().is_some_and(|f| tip.height >= f) {
            m.stake = Some((self.stake_on(params)?, std::cell::Cell::new(Ok(0)), Default::default()));
            return Ok(m);
        }
        if params.confirms_by_usual_work() {
            let top = tip.height.saturating_sub(depth);
            let from = (top + 1).saturating_sub(span.max(1)).max(1);
            m.usual = Some(if top >= from { self.work_in(c, from, top)?.map(|w| (w, top - from + 1)) } else { None });
            return Ok(m);
        }
        if !params.confirms_by_proven_work() {
            return Ok(m);
        }
        let top = if tip.height > depth { tip.height - depth } else { tip.height };
        let from = (top + 1).saturating_sub(span.max(1)).max(1);
        m.reference = Some((U256::ZERO, 0));
        if top >= from {
            if let (Some(low), Some(high)) = (self.work_at(c, from - 1)?, self.work_at(c, top)?) {
                m.reference = Some((proven(params, low, high, top - from + 1), top - from + 1));
            }
        }
        Ok(m)
    }

    /// Work of the connected blocks `from` to `to`.
    fn work_in(&self, c: u16, from: u32, to: u32) -> Result<Option<U256>> {
        let low = if from == 0 { Some(U256::ZERO) } else { self.work_at(c, from - 1)? };
        Ok(low.zip(self.work_at(c, to)?).and_then(|(l, h)| h.checked_sub(l)))
    }

    /// Total work up to the connected block at `height`.
    fn work_at(&self, c: u16, height: u32) -> Result<Option<U256>> {
        let Some(h) = self.hash_at(c, height)? else { return Ok(None) };
        Ok(self.header(c, &h)?.map(|r| r.work))
    }
}

/// Proven work of the `n` blocks above total work `low` up to total work `high`: their counted
/// work less the minimum each counts anyway (0 if less).
fn proven(params: &ChainParams, low: U256, high: U256, n: u32) -> U256 {
    let counted = high.checked_sub(low).unwrap_or(U256::ZERO);
    let floor = params.min_work().mul_u64(n as u64).unwrap_or(U256::MAX);
    counted.checked_sub(floor).unwrap_or(U256::ZERO)
}

impl MoneyDepth<'_> {
    /// The tip's height (0 before the chain has one).
    pub fn tip(&self) -> u32 {
        self.tip.map(|t| t.0).unwrap_or(0)
    }

    /// Whether this chain confirms anything at all here: false where its reference stretch
    /// holds no proven work (every block staked, or none checked).
    pub fn confirms(&self) -> bool {
        if let Some((on, ..)) = &self.stake {
            // (A mined tip does: the staked blocks under it count.)
            return *on && self.checked_run(1) >= 1;
        }
        self.tip.is_some() && self.reference.is_none_or(|(w, _)| !w.is_zero())
    }

    /// Staked chain: checked blocks from the tip down, looked at up to `want` (at most STAKE_RUN).
    /// A run reaching down past the staked stretch counts as STAKE_RUN: what lies under it was mined.
    fn checked_run(&self, want: u32) -> u32 {
        let (Some((_, run, mined)), Some((tip, _))) = (&self.stake, self.tip) else { return 0 };
        let from = self.params.staked_from().unwrap_or(0);
        let want = want.min(STAKE_RUN).min(tip + 1);
        let mut n = match run.get() {
            Err(n) => return n,
            Ok(n) if n >= want => return n,
            Ok(n) => n,
        };
        let c = self.params.chain_no;
        while n < want {
            if tip - n < from {
                run.set(Ok(STAKE_RUN));
                return STAKE_RUN;
            }
            match self.db.stake_row_at(c, tip - n) {
                Ok(Some(r)) if r.mark == crate::stake::MARK_OK => {}
                // Mined after the pause, its work and bits checked: the run goes on, but it isn't counted (`at`).
                Ok(Some(r)) if r.mark == crate::stake::MARK_MINED => mined.borrow_mut().push(n),
                _ => {
                    run.set(Err(n));
                    return n;
                }
            }
            n += 1;
        }
        run.set(Ok(n));
        n
    }

    /// Confirmations for money of the connected block at `height` (0 above the tip).
    pub fn at(&self, height: u32) -> u32 {
        let Some((tip, tip_work)) = self.tip else { return 0 };
        if height > tip {
            return 0;
        }
        let plain = tip - height + 1;
        if let Some((on, _, mined)) = &self.stake {
            if !*on {
                return 0;
            }
            let run = self.checked_run(plain);
            if run < plain && run < STAKE_RUN {
                return 0;
            }
            // The staked ones from the block up to the tip.
            return plain - mined.borrow().partition_point(|n| *n < plain) as u32;
        }
        if let Some(old) = self.usual {
            return self.by_usual_work(height, plain, tip_work, old).unwrap_or(0);
        }
        let Some((ref_work, ref_n)) = self.reference else { return plain };
        if ref_work.is_zero() {
            return 0;
        }
        let low = match height {
            0 => Some(U256::ZERO),
            h => self.db.work_at(self.params.chain_no, h - 1).ok().flatten(),
        };
        let Some(low) = low else { return 0 };
        let above = proven(self.params, low, tip_work, plain);
        // above / (ref_work / ref_n / PROVEN_SHARE), in whole blocks.
        let n = above.mul_u64(PROVEN_SHARE * ref_n as u64).unwrap_or(U256::MAX).div(ref_work);
        if n >= U256([plain as u64, 0, 0, 0]) {
            plain
        } else {
            n.0[0] as u32
        }
    }

    /// [`MoneyDepth::at`] in blocks of the chain's usual work; None when the headers can't be read.
    fn by_usual_work(&self, height: u32, plain: u32, tip_work: U256, old: Option<(U256, u32)>) -> Option<u32> {
        let c = self.params.chain_no;
        let work = |from: u32, to: u32| self.db.work_in(c, from, to).ok().flatten();
        let low = if height == 0 { U256::ZERO } else { self.db.work_at(c, height - 1).ok().flatten()? };
        let above = tip_work.checked_sub(low)?;
        let first = height.saturating_sub(NEAR).max(1);
        let near = if first < height { Some((work(first, height - 1)?, height - first)) } else { None };
        let mut blocks = U256([plain as u64, 0, 0, 0]);
        for (usual, n) in [near, old].into_iter().flatten().filter(|(w, _)| !w.is_zero()) {
            // above / (usual / n * USUAL), in whole blocks.
            let share = usual.mul_u64(USUAL.0).unwrap_or(U256::MAX);
            blocks = blocks.min(above.mul_u64(USUAL.1 * n as u64).unwrap_or(U256::MAX).div(share));
        }
        Some(if blocks >= U256([SETTLED, 0, 0, 0]) { plain } else { blocks.0[0] as u32 })
    }
}
