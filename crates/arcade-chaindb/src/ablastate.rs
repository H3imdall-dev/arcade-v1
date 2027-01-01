//! Bitcoin Cash's adaptive block size limit over a stored chain ([`arcade_chain::abla`]). The state of the main chain's
//! tip is kept in one STATE row ("abla": its height, block id and state), written when a block connects through the
//! block's logged writer, so disconnecting the block puts its parent's row back: after reorgs and restarts the row is
//! the tip's. A block's limit comes from its parent's state. Where the row isn't the parent's (a chain stored by a
//! release before this one, or connected another way), the state is made again from the stored blocks' sizes from
//! ABLA's first block on, as Bitcoin Cash Node's VerifyAblaStateForChain does.

use crate::db::{raw_block_at, Rd};
use crate::schema::{k_height, k_state, HEIGHT, STATE};
use arcade_chain::abla::{ChainAbla, State};
use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256};
use arcade_store::Result;

/// STATE: the tip's ABLA row.
pub const ROW: &str = "abla";

/// The ABLA of a chain that has one (a cash chain with Bitcoin Cash Node's settings).
pub fn of(params: &ChainParams) -> Option<ChainAbla> {
    #[cfg(test)]
    if let Some(a) = TEST_ABLA.with(|t| t.get()) {
        return params.format.cash.then_some(a);
    }
    params.format.cash.then(|| arcade_chain::abla::for_key(params.key)).flatten()
}

#[cfg(test)]
thread_local! {
    /// A made-up chain's ABLA in tests (from block 1, a small floor).
    static TEST_ABLA: std::cell::Cell<Option<ChainAbla>> = const { std::cell::Cell::new(None) };
}

/// A block's serialized size (GetSerializeSize): header, transaction count, transactions, and whatever a format keeps
/// after them.
pub fn block_size(blk: &Block) -> u64 {
    let varint = |n: u64| match n {
        0..=0xfc => 1,
        0xfd..=0xffff => 3,
        0x1_0000..=0xffff_ffff => 5,
        _ => 9,
    };
    80 + blk.auxpow.as_ref().map_or(0, |a| a.raw.len() as u64)
        + varint(blk.txs.len() as u64)
        + blk.txs.iter().map(|t| t.raw.len() as u64).sum::<u64>()
        + blk.sig.as_ref().map_or(0, |g| varint(g.len() as u64) + g.len() as u64)
        + blk.extra.len() as u64
}

/// The row's value: height (BE), block id, state.
pub fn encode(height: u32, id: &Hash256, st: &State) -> Vec<u8> {
    let mut v = height.to_be_bytes().to_vec();
    v.extend_from_slice(&id.0);
    v.extend_from_slice(&st.encode());
    v
}

pub fn decode(v: &[u8]) -> Option<(u32, Hash256, State)> {
    let h = u32::from_be_bytes(v.get(..4)?.try_into().ok()?);
    let id = Hash256(v.get(4..36)?.try_into().ok()?);
    Some((h, id, State::decode(v.get(36..68)?)?))
}

/// The stored row of chain `c`.
pub fn row<R: Rd>(r: &R, c: u16) -> Result<Option<(u32, Hash256, State)>> {
    Ok(r.get(STATE, &k_state(c, ROW))?.and_then(|v| decode(&v)))
}

/// The state of the main chain's block at `to`, made from the stored blocks' sizes (`size_at` gives a height's, None
/// when its body isn't here). None when a size is missing or a state comes out invalid.
pub fn rebuild(ab: &ChainAbla, to: u32, mut size_at: impl FnMut(u32) -> Result<Option<u64>>) -> Result<Option<State>> {
    let mut st: Option<State> = None;
    for h in ab.from..=to {
        let Some(size) = size_at(h)? else { return Ok(None) };
        st = ab.state(h, st.as_ref(), size);
        if st.is_none_or(|s| !s.is_valid(&ab.config)) {
            return Ok(None);
        }
    }
    Ok(st)
}

/// The size of the main chain's stored block at `h` read in a transaction (None: no body here).
pub(crate) fn stored_size<R: Rd>(r: &R, c: u16, h: u32) -> Result<Option<u64>> {
    let Some(v) = r.get(HEIGHT, &k_height(c, h))? else { return Ok(None) };
    let b = u32::from_be_bytes(v[32..36].try_into().unwrap());
    Ok(raw_block_at(r, c, b)?.map(|raw| raw.len() as u64))
}

/// What connecting the block at `height` (on `prev`) needs: its limit (None: the parent's state can't be had here, so
/// the size isn't checked) and its own state (None below ABLA's first block, or unknown).
pub(crate) fn on_connect<R: Rd>(r: &R, params: &ChainParams, ab: &ChainAbla, blk: &Block, height: u32) -> Result<(Option<u64>, Option<State>)> {
    let c = params.chain_no;
    let parent = if ab.needs_parent(height) {
        match row(r, c)? {
            Some((h, id, st)) if h + 1 == height && id == blk.header.prev && st.is_valid(&ab.config) => Some(st),
            _ => rebuild(ab, height - 1, |h| stored_size(r, c, h))?,
        }
    } else {
        None
    };
    let limit = ab.limit(height, parent.as_ref());
    let size = block_size(blk);
    Ok((limit, if ab.needs_parent(height) && parent.is_none() { None } else { ab.state(height, parent.as_ref(), size) }))
}

impl crate::ChainDb {
    /// The tip's ABLA row of a chain: (height, block id, state).
    pub fn abla_row(&self, c: u16) -> Result<Option<(u32, Hash256, State)>> {
        self.store(c).read(|r| row(r, c))
    }

    /// The limit of every main-chain block from `from` to `to` (one per height; None where it can't be known here: a
    /// body missing at or after ABLA's first block), and the state at `to`, from the stored blocks (a sealed one
    /// through the sealed reader). For a chain without ABLA, None.
    pub fn abla_limits(&self, params: &ChainParams, from: u32, to: u32) -> Result<Option<(Vec<Option<u64>>, Option<State>)>> {
        let Some(ab) = of(params) else { return Ok(None) };
        let c = params.chain_no;
        let mut limits = Vec::with_capacity((to.saturating_sub(from) + 1) as usize);
        let mut st: Option<State> = None;
        let mut known = true;
        for h in from.min(ab.from)..=to {
            let limit = if known { ab.limit(h, st.as_ref()) } else { None };
            if h >= from {
                limits.push(limit);
            }
            if h < ab.from {
                continue;
            }
            let size = match self.hash_at(c, h)? {
                Some(id) => self.block_raw(c, &id)?.map(|r| r.len() as u64),
                None => None,
            };
            match size.filter(|_| known) {
                Some(s) => st = ab.state(h, st.as_ref(), s),
                None => {
                    known = false;
                    st = None;
                }
            }
        }
        Ok(Some((limits, st)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ChainDb;
    use arcade_chain::abla::Config;
    use arcade_chain::encode::write_varint;
    use arcade_chain::hash::merkle_root;
    use arcade_chain::{Header, Tx};

    /// A coinbase paying `outs` outputs of `len`-byte scripts.
    fn coinbase(nonce: u32, outs: usize, len: usize) -> Tx {
        let mut o = 1i32.to_le_bytes().to_vec();
        write_varint(&mut o, 1);
        o.extend_from_slice(&[0; 32]);
        o.extend_from_slice(&u32::MAX.to_le_bytes());
        write_varint(&mut o, 4);
        o.extend_from_slice(&nonce.to_le_bytes());
        o.extend_from_slice(&u32::MAX.to_le_bytes());
        write_varint(&mut o, outs as u64);
        for _ in 0..outs {
            o.extend_from_slice(&1u64.to_le_bytes());
            write_varint(&mut o, len as u64);
            o.extend(std::iter::repeat_n(0x51u8, len));
        }
        o.extend_from_slice(&0u32.to_le_bytes());
        Tx::parse(&o).unwrap()
    }

    fn block(prev: Hash256, cb: Tx, time: u32) -> Block {
        let header = Header { version: 1, prev, merkle_root: merkle_root(&[cb.txid]), time, bits: 0x207fffff, nonce: 0 };
        let mut raw = header.encode().to_vec();
        write_varint(&mut raw, 1);
        raw.extend_from_slice(&cb.raw);
        Block::parse(&raw).unwrap()
    }

    /// A made-up cash chain with an ABLA from block 1 over a floor of 18,968 bytes (the smallest valid ε0, 9,484, at
    /// the fastest allowed rates), its block rules enforced or watched.
    fn chain(g: &Block, enforced: bool) -> (&'static ChainParams, ChainAbla) {
        let mut p = arcade_chain::params::PEPECOIN_TEST.clone();
        p.value_rules = None;
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        p.format = arcade_chain::Format::BITCOIN_CASH;
        p.block_rules = p.block_rules.map(|b| arcade_chain::params::BlockRules { enforced, ..b });
        let mut config = Config { epsilon0: 9484, beta0: 9484, gamma_reciprocal: 9484, zeta_xb7: 256, theta_reciprocal: 9484, delta: 32, epsilon_max: 0, beta_max: 0 };
        config.set_max();
        assert!(config.is_valid());
        let ab = ChainAbla { from: 1, default_size: 18_968, config, schedule: Default::default() };
        TEST_ABLA.with(|t| t.set(Some(ab)));
        (Box::leak(Box::new(p)), ab)
    }

    /// The tip's row follows connects, disconnects (back to the parent's), a reopened store, and is made again from
    /// the blocks when missing; a block over its limit is refused where the rules are on and written down where watched.
    #[test]
    fn the_tip_s_state_follows_the_chain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chain.mdbx");
        let g = block(Hash256::ZERO, coinbase(0, 1, 25), 1);
        let (p, ab) = chain(&g, true);
        let c = p.chain_no;
        let db = ChainDb::open(&path).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        assert_eq!(db.abla_row(c).unwrap(), None, "no state for block 0 (ABLA from 1)");
        let b1 = block(g.hash(), coinbase(1, 1, 25), 2);
        let b2 = block(b1.hash(), coinbase(2, 5, 3000), 3);
        db.connect_blocks(p, &[b1.clone(), b2.clone()]).unwrap();
        let s1 = State::first(&ab.config, block_size(&b1), 600);
        let s2 = s1.next(&ab.config, block_size(&b2), 600);
        assert_eq!(db.abla_row(c).unwrap(), Some((2, b2.hash(), s2)));
        // A block on b2, then taken back: b2's row again.
        let b3 = block(b2.hash(), coinbase(3, 1, 25), 4);
        db.connect_blocks(p, &[b3.clone()]).unwrap();
        assert_eq!(db.abla_row(c).unwrap().map(|r| (r.0, r.1)), Some((3, b3.hash())));
        db.disconnect_tip(c).unwrap();
        assert_eq!(db.abla_row(c).unwrap(), Some((2, b2.hash(), s2)));
        // Over the limit (18,968 + what b2 moved): refused, nothing of it kept.
        let limit = ab.limit(3, Some(&s2)).unwrap();
        let big = block(b2.hash(), coinbase(4, 7, 3000), 5);
        assert!(block_size(&big) > limit && block_size(&big) < 2 * limit);
        let e = db.connect_blocks(p, &[big]).unwrap_err().to_string();
        assert!(e.contains("bad-blk-length"), "{e}");
        assert_eq!(db.abla_row(c).unwrap(), Some((2, b2.hash(), s2)));
        // Reopened: the same row, and the next block builds on it.
        drop(db);
        let db = ChainDb::open(&path).unwrap();
        assert_eq!(db.abla_row(c).unwrap(), Some((2, b2.hash(), s2)));
        let b3b = block(b2.hash(), coinbase(5, 2, 2000), 6);
        db.connect_blocks(p, &[b3b.clone()]).unwrap();
        let s3 = s2.next(&ab.config, block_size(&b3b), 600);
        assert_eq!(db.abla_row(c).unwrap(), Some((3, b3b.hash(), s3)));
        // Without the row (a chain connected before it was kept) the state is made again from the stored blocks.
        db.store(c).write(|w| w.del(STATE, &k_state(c, ROW)).map(|_| ())).unwrap();
        let b4 = block(b3b.hash(), coinbase(6, 1, 25), 7);
        db.connect_blocks(p, &[b4.clone()]).unwrap();
        assert_eq!(db.abla_row(c).unwrap(), Some((4, b4.hash(), s3.next(&ab.config, block_size(&b4), 600))));
        // The replay's limits are the ones connecting used.
        let (limits, end) = db.abla_limits(p, 1, 4).unwrap().unwrap();
        assert_eq!(limits, vec![Some(18_968), Some(s1.next_limit(&ab.config, 600, false)), Some(limit), Some(s3.next_limit(&ab.config, 600, false))]);
        assert_eq!(end, db.abla_row(c).unwrap().map(|r| r.2));
        drop(db);

        // Watched rules: the block is kept, its size written down as broken.
        let dir = tempfile::tempdir().unwrap();
        let (p, _) = chain(&g, false);
        let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        db.connect_blocks(p, &[g.clone(), b1.clone()]).unwrap();
        let big = block(b1.hash(), coinbase(7, 7, 3000), 8);
        db.connect_blocks(p, &[big.clone()]).unwrap();
        let w = db.rule_watch(c).unwrap().unwrap();
        assert!(w.first.iter().any(|(h, x, why)| *h == 2 && *x == big.hash() && why.contains("bad-blk-length")), "{:?}", w.first);
        TEST_ABLA.with(|t| t.set(None));
    }

    #[test]
    fn rows_round_trip_and_rebuild() {
        let st = State { block_size: 123, control: 16_000_000, elastic: 16_000_001, interval: 600 };
        let id = Hash256([7; 32]);
        assert_eq!(decode(&encode(9, &id, &st)), Some((9, id, st)));
        assert_eq!(decode(&encode(9, &id, &st)[..67]), None);
        let ab = arcade_chain::abla::for_key("bchchip").unwrap();
        // Full blocks from the first: the same state as stepping by hand.
        let mut s = ab.state(ab.from, None, 2_000_000).unwrap();
        for h in ab.from + 1..=ab.from + 50 {
            let l = ab.limit(h, Some(&s)).unwrap();
            s = ab.state(h, Some(&s), l).unwrap();
        }
        let mut by_hand = vec![2_000_000u64];
        let mut t = ab.state(ab.from, None, 2_000_000).unwrap();
        for h in ab.from + 1..=ab.from + 50 {
            let l = ab.limit(h, Some(&t)).unwrap();
            by_hand.push(l);
            t = ab.state(h, Some(&t), l).unwrap();
        }
        assert_eq!(rebuild(&ab, ab.from + 50, |h| Ok(Some(by_hand[(h - ab.from) as usize]))).unwrap(), Some(s));
        assert_eq!(rebuild(&ab, ab.from + 50, |h| Ok((h != ab.from + 7).then_some(1000))).unwrap(), None);
    }
}
