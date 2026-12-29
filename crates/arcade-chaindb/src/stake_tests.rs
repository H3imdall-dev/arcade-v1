//! crate::stake on a made-up staked chain: mined blocks paying one coin each to a test key,
//! then staked blocks, each staking the next coin, its time ground until the kernel meets the
//! target (with the staked value small, about one slot in four does).

use crate::db::ChainDb;
use crate::schema::*;
use crate::stake::*;
use crate::sync::{BlockSource, SyncError, Syncer};
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::kotia_pos as pos;
use arcade_chain::p2p::HeaderEntry;
use arcade_chain::params::{ChainParams, KOTIA_MAIN};
use arcade_chain::pow::{bits_from_target, PowAgain, PowAlgo, PowRule, POW_AGAIN_BIT};
use arcade_chain::{Block, Format, Hash256, Header, Tx};
use arcade_store::StoreError;
use secp256k1::{Message, PublicKey, SecretKey, SECP256K1};

const T0: u32 = 1_700_000_000;
const LAST_POW: u32 = 25;
/// Small enough that target * value stays under 2^256 at the PoS limit.
const VALUE: u64 = 1 << 18;
const FMT: Format = Format::POS_TIMED;

fn tx(time: u32, inputs: &[(Hash256, u32, Vec<u8>)], outputs: &[(u64, Vec<u8>)]) -> Tx {
    let mut o = Vec::new();
    o.extend_from_slice(&1i32.to_le_bytes());
    o.extend_from_slice(&time.to_le_bytes());
    write_varint(&mut o, inputs.len() as u64);
    for (txid, vout, ss) in inputs {
        o.extend_from_slice(&txid.0);
        o.extend_from_slice(&vout.to_le_bytes());
        write_varint(&mut o, ss.len() as u64);
        o.extend_from_slice(ss);
        o.extend_from_slice(&u32::MAX.to_le_bytes());
    }
    write_varint(&mut o, outputs.len() as u64);
    for (v, s) in outputs {
        o.extend_from_slice(&v.to_le_bytes());
        write_varint(&mut o, s.len() as u64);
        o.extend_from_slice(s);
    }
    o.extend_from_slice(&0u32.to_le_bytes());
    Tx::parse_with(&o, &FMT).unwrap()
}

fn coinbase(time: u32, tag: u32, outputs: &[(u64, Vec<u8>)]) -> Tx {
    tx(time, &[(Hash256::ZERO, u32::MAX, tag.to_le_bytes().to_vec())], outputs)
}

fn p2pk(pk: &PublicKey) -> Vec<u8> {
    let mut s = vec![33];
    s.extend_from_slice(&pk.serialize());
    s.push(0xac);
    s
}

fn make(prev: Hash256, time: u32, bits: u32, txs: Vec<Tx>, signer: Option<&SecretKey>) -> Block {
    make_v(7, prev, time, bits, txs, signer)
}

fn make_v(version: i32, prev: Hash256, time: u32, bits: u32, txs: Vec<Tx>, signer: Option<&SecretKey>) -> Block {
    let header = Header { version, prev, merkle_root: merkle_root(&txs.iter().map(|t| t.txid).collect::<Vec<_>>()), time, bits, nonce: 0 };
    let id = FMT.block_id(&header);
    let sig = signer.map(|k| SECP256K1.sign_ecdsa(&Message::from_digest(id.0), k).serialize_der().to_vec()).unwrap_or_default();
    let mut raw = header.encode().to_vec();
    write_varint(&mut raw, txs.len() as u64);
    for t in &txs {
        raw.extend_from_slice(&t.raw);
    }
    write_varint(&mut raw, sig.len() as u64);
    raw.extend_from_slice(&sig);
    Block::parse_with(&raw, &FMT).unwrap()
}

struct Chain {
    sk: SecretKey,
    blocks: Vec<Block>,
    /// The modifier after each block, worked out here as the staker does.
    mods: Vec<Hash256>,
    /// Mined coins: (txid, tx time).
    coins: Vec<(Hash256, u32)>,
    next_coin: usize,
}

impl Chain {
    fn new() -> Chain {
        let sk = SecretKey::from_slice(&[7u8; 32]).unwrap();
        let pk = PublicKey::from_secret_key(SECP256K1, &sk);
        let mut c = Chain { sk, blocks: Vec::new(), mods: Vec::new(), coins: Vec::new(), next_coin: 0 };
        for h in 0..=LAST_POW {
            let time = T0 + 120 * h;
            let cb = coinbase(time, h + 1, &[(VALUE, p2pk(&pk))]);
            let prev = c.blocks.last().map(|b| b.hash()).unwrap_or(Hash256::ZERO);
            if h > 0 {
                c.coins.push((cb.txid, time));
            }
            c.push(make(prev, time, 0x207fffff, vec![cb], None));
        }
        c
    }

    fn push(&mut self, b: Block) {
        let m = match self.mods.last() {
            None => Hash256::ZERO,
            Some(prev) => pos::next_modifier(prev, &kernel_of(&b)),
        };
        self.mods.push(m);
        self.blocks.push(b);
    }

    fn height(&self) -> u32 {
        self.blocks.len() as u32 - 1
    }

    /// The next staked block (staking the next coin), with `spoil` applied to its time and bits
    /// before it is signed.
    fn staked(&mut self, spoil: impl FnOnce(&mut u32, &mut u32)) -> Block {
        let h = self.height() + 1;
        let prev = self.blocks.last().unwrap();
        let ph = prev.header;
        // The retarget from the last two staked blocks, past any mined ones between.
        let last2: Vec<Header> = self.blocks[LAST_POW as usize + 1..].iter().rev().filter(|b| b.is_proof_of_stake()).take(2).map(|b| b.header).collect();
        let mut bits = match last2.as_slice() {
            [a, z] => pos::next_bits(a.bits, a.time, z.time),
            _ => bits_from_target(pos::pos_limit()),
        };
        let (txid, coin_time) = self.coins[self.next_coin];
        self.next_coin += 1;
        let modifier = *self.mods.last().unwrap();
        let mut t = (ph.time + 128) & !pos::STAKE_TIMESTAMP_MASK;
        while !pos::check_kernel(&modifier, bits, coin_time, &txid, 0, VALUE, t) {
            t += 16;
        }
        spoil(&mut t, &mut bits);
        let pk = PublicKey::from_secret_key(SECP256K1, &self.sk);
        let cb = coinbase(t, h + 1, &[(0, vec![])]);
        let cs = tx(t, &[(txid, 0, vec![])], &[(0, vec![]), (VALUE + pos::STAKE_SUBSIDY, p2pk(&pk))]);
        make(prev.hash(), t, bits, vec![cb, cs], Some(&self.sk))
    }
}

impl Chain {
    /// The next block mined (no coinstake) `secs` after the tip, with `version` and `bits`.
    fn mined(&self, version: i32, bits: u32, secs: u32) -> Block {
        let h = self.height() + 1;
        let prev = self.blocks.last().unwrap();
        let t = prev.header.time + secs;
        let pk = PublicKey::from_secret_key(SECP256K1, &self.sk);
        make_v(version, prev.hash(), t, bits, vec![coinbase(t, h + 1, &[(VALUE, p2pk(&pk))])], None)
    }

    /// The median time of the 11 blocks up to the tip.
    fn mtp(&self) -> u32 {
        let mut t: Vec<u32> = self.blocks.iter().rev().take(11).map(|b| b.header.time).collect();
        t.sort_unstable();
        t[t.len() / 2]
    }

    /// The retarget a mined block on top gets, from the last two mined blocks (the pause's last
    /// ones standing in).
    fn mined_bits(&self) -> u32 {
        let m: Vec<Header> = self.blocks.iter().rev().filter(|b| !b.is_proof_of_stake()).take(2).map(|b| b.header).collect();
        pos::next_bits(m[0].bits, m[0].time, m[1].time)
    }
}

/// [`params`] with mined blocks allowed again once the median time reaches `mtp`.
fn params_again(ch: &Chain, mtp: u32) -> &'static ChainParams {
    let mut p = params(&ch.blocks[0]).clone();
    let (last, before) = (ch.blocks[LAST_POW as usize].header, ch.blocks[LAST_POW as usize - 1].header);
    p.pow = PowRule::PowThenStake {
        algo: PowAlgo::Scrypt,
        last_pow_height: LAST_POW,
        pow_again: Some(PowAgain { mtp, last_mined: (last.bits, last.time), mined_before_time: before.time }),
    };
    Box::leak(Box::new(p))
}

fn params(g: &Block) -> &'static ChainParams {
    let mut p = KOTIA_MAIN.clone();
    p.value_rules = None;
    p.block_rules = None;
    p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
    p.genesis_header = "";
    p.checkpoints = &[];
    p.pow = PowRule::PowThenStake { algo: PowAlgo::Scrypt, last_pow_height: LAST_POW, pow_again: None };
    Box::leak(Box::new(p))
}

/// A chain with `n` good staked blocks, connected one at a time.
fn synced(n: u32) -> (tempfile::TempDir, ChainDb, Chain, &'static ChainParams) {
    let mut ch = Chain::new();
    let p = params(&ch.blocks[0]);
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    for b in &ch.blocks {
        db.connect_blocks(p, std::slice::from_ref(b)).unwrap();
    }
    for _ in 0..n {
        let b = ch.staked(|_, _| {});
        db.connect_blocks(p, std::slice::from_ref(&b)).unwrap();
        ch.push(b);
    }
    (dir, db, ch, p)
}

fn run_pass(db: &ChainDb, p: &ChainParams, max: u32) -> (StakeStatus, u32) {
    let mut steps = 0;
    loop {
        steps += 1;
        let s = db.stake_step(p, max, std::time::Duration::from_secs(5)).unwrap();
        if s.at == Some(s.tip) {
            return (s, steps);
        }
        assert!(steps < 1000);
    }
}

/// As a chain synced before the checks existed: no stake rows, no pass.
fn clear_rows(db: &ChainDb, c: u16) {
    db.store(c)
        .write(|w| {
            for (k, _) in w.scan_prefix(STAKE, &k_chain(c))? {
                w.del(STAKE, &k)?;
            }
            w.del(STATE, &k_state(c, PASS))?;
            w.del(STATE, &k_state(c, ON))?;
            Ok(())
        })
        .unwrap();
}

fn turn_on(db: &ChainDb, c: u16) {
    db.store(c).write(|w| w.put(STATE, &k_state(c, ON), b"1")).unwrap();
}

#[test]
fn staked_blocks_are_checked_as_they_connect() {
    let (_d, db, ch, p) = synced(12);
    let c = p.chain_no;
    for h in 0..=ch.height() {
        let r = db.stake_row_at(c, h).unwrap().unwrap();
        assert_eq!(r.modifier, ch.mods[h as usize], "modifier at {h}");
        assert_eq!(r.mark, if h > LAST_POW { MARK_OK } else { MARK_NONE }, "mark at {h}");
    }
    assert_eq!(db.stake_modifier_at(c, ch.height()).unwrap(), Some(*ch.mods.last().unwrap()));
    // Not on until the pass has looked: no confirmations.
    assert!(!db.stake_on(p).unwrap());
    let m = db.money_depth(p).unwrap();
    assert!(!m.confirms() && m.at(ch.height()) == 0);
    let (s, _) = run_pass(&db, p, 1000);
    assert!(s.on && s.why.is_none() && s.bad == 0, "{s:?}");
    let m = db.money_depth(p).unwrap();
    assert!(m.confirms());
    assert_eq!(m.at(ch.height()), 1);
    assert_eq!(m.at(ch.height() - 5), 6);
    assert_eq!(m.at(3), ch.height() - 2, "mined, under a checked staked stretch");
    assert_eq!(m.at(ch.height() + 1), 0);
}

#[test]
fn a_broken_stake_is_marked_until_on_then_invalid() {
    let (_d, db, mut ch, p) = synced(10);
    let c = p.chain_no;
    // Off: a block whose kernel misses (one slot later, still a good time) is kept, marked.
    let bad = loop {
        let (txid, ct) = ch.coins[ch.next_coin];
        let modifier = *ch.mods.last().unwrap();
        let b = ch.staked(|t, _| *t += 16);
        if !pos::check_kernel(&modifier, b.header.bits, ct, &txid, 0, VALUE, b.header.time) {
            break b;
        }
        // That slot met the target too: a good block; try again on top of it.
        db.connect_blocks(p, std::slice::from_ref(&b)).unwrap();
        ch.push(b);
        assert!(ch.next_coin < 20);
    };
    db.connect_blocks(p, std::slice::from_ref(&bad)).unwrap();
    assert_eq!(db.stake_row_at(c, ch.height() + 1).unwrap().unwrap().mark, MARK_BAD);
    ch.push(bad);
    // The gate stays shut while it is among the newest.
    let (s, _) = run_pass(&db, p, 1000);
    assert!(!s.on && s.bad == 1 && s.last_bad == Some(ch.height()), "{s:?}");
    assert!(s.why.unwrap().contains("broke a stake rule"));
    let good = ch.staked(|_, _| {});
    db.connect_blocks(p, std::slice::from_ref(&good)).unwrap();
    ch.push(good);
    // On (the gate would turn it on after GATE good blocks): the run stops at the broken block.
    turn_on(&db, c);
    let m = db.money_depth(p).unwrap();
    assert_eq!(m.at(ch.height()), 1);
    assert_eq!(m.at(ch.height() - 1), 0, "the broken block is in the run");
    // Now a broken stake is an invalid block.
    let (modifier, (txid, ct)) = (*ch.mods.last().unwrap(), ch.coins[ch.next_coin]);
    type Spoil = Box<dyn FnOnce(&mut u32, &mut u32)>;
    let miss: Spoil = Box::new(move |t, b| {
        *t += 16;
        while pos::check_kernel(&modifier, *b, ct, &txid, 0, VALUE, *t) {
            *t += 16;
        }
    });
    let spoils: Vec<(&str, Spoil)> = vec![("bits", Box::new(|_, b| *b -= 1)), ("time", Box::new(|t, _| *t += 1)), ("kernel", miss)];
    for (what, spoil) in spoils {
        let b = ch.staked(spoil);
        ch.next_coin -= 1;
        let r = db.connect_blocks(p, std::slice::from_ref(&b));
        assert!(matches!(r, Err(StoreError::InvalidBlock { .. })), "{what}: {r:?}");
    }
    // Signed by another key.
    let b = ch.staked(|_, _| {});
    ch.next_coin -= 1;
    let forged = make(b.header.prev, b.header.time, b.header.bits, b.txs.clone(), Some(&SecretKey::from_slice(&[9u8; 32]).unwrap()));
    assert!(matches!(db.connect_blocks(p, std::slice::from_ref(&forged)), Err(StoreError::InvalidBlock { .. })));
    // Mined, after the last proof-of-work height.
    let prev = ch.blocks.last().unwrap();
    let t = prev.header.time + 128;
    let mined = make(prev.hash(), t, 0x207fffff, vec![coinbase(t, 999, &[(1, vec![0x51])])], None);
    assert!(matches!(db.connect_blocks(p, std::slice::from_ref(&mined)), Err(StoreError::InvalidBlock { .. })));
    // The good one still connects, and counts.
    db.connect_blocks(p, std::slice::from_ref(&b)).unwrap();
    assert_eq!(db.stake_row_at(c, ch.height() + 1).unwrap().unwrap().mark, MARK_OK);
}

/// A chain synced before the checks existed has no rows: the pass works them out in steps, from
/// block 0 or from a seed below the staked stretch, and they match what connecting writes.
#[test]
fn the_pass_fills_in_a_chain_synced_before() {
    let (_d, db, ch, p) = synced(15);
    let c = p.chain_no;
    let rows: Vec<Row> = (0..=ch.height()).map(|h| db.stake_row_at(c, h).unwrap().unwrap()).collect();
    clear_rows(&db, c);
    let s = db.stake_status(p).unwrap();
    assert!(!s.on && s.at.is_none() && s.why.is_some());
    let (s, steps) = run_pass(&db, p, 4);
    assert!(s.on, "{s:?}");
    assert!(steps > 5, "resumable, a few blocks a step ({steps})");
    for h in 0..=ch.height() {
        assert_eq!(db.stake_row_at(c, h).unwrap().unwrap(), rows[h as usize], "row at {h}");
    }
    // From a seed: the modifier after the last mined block.
    clear_rows(&db, c);
    let hash = db.hash_at(c, LAST_POW).unwrap().unwrap();
    let next = db.hash_at(c, LAST_POW + 1).unwrap().unwrap();
    assert!(!db.stake_seed(p, LAST_POW + 1, &next, &rows[LAST_POW as usize + 1].modifier).unwrap(), "not inside the staked stretch");
    assert!(!db.stake_seed(p, LAST_POW, &Hash256([1; 32]), &rows[LAST_POW as usize].modifier).unwrap(), "not off the main chain");
    assert!(db.stake_seed(p, LAST_POW, &hash, &rows[LAST_POW as usize].modifier).unwrap());
    let (s, _) = run_pass(&db, p, 1000);
    assert!(s.on);
    assert!(db.stake_row_at(c, 3).unwrap().is_none(), "nothing worked out under the seed");
    for h in LAST_POW..=ch.height() {
        assert_eq!(db.stake_row_at(c, h).unwrap().unwrap(), rows[h as usize]);
    }
    // A wrong seed: every staked block fails, and the checks never go on (nothing is thrown out).
    clear_rows(&db, c);
    assert!(db.stake_seed(p, LAST_POW, &hash, &Hash256([5; 32])).unwrap());
    let (s, _) = run_pass(&db, p, 1000);
    assert!(!s.on && s.bad >= 10, "most miss (a wrong modifier still meets the test's easy target now and then): {s:?}");
    assert_eq!(db.tip(c).unwrap().unwrap().height, ch.height());
}

/// Rows written while connecting leave with their block; the pass follows the chain back.
#[test]
fn rows_follow_a_reorg() {
    let (_d, db, ch, p) = synced(6);
    let c = p.chain_no;
    run_pass(&db, p, 1000);
    let top = db.tip(c).unwrap().unwrap();
    assert!(db.stake_row(c, top.b).unwrap().is_some());
    db.disconnect_tip(c).unwrap();
    db.disconnect_tip(c).unwrap();
    assert!(db.stake_row(c, top.b).unwrap().is_none(), "undone with its block");
    let s = db.stake_step(p, 1000, std::time::Duration::from_secs(5)).unwrap();
    assert_eq!(s.at, Some(ch.height() - 2));
    assert!(s.on);
    // And connected again: checked again.
    db.connect_blocks(p, &ch.blocks[ch.height() as usize - 1..]).unwrap();
    assert_eq!(db.stake_row_at(c, ch.height()).unwrap().unwrap().mark, MARK_OK);
}

#[test]
fn block_signatures() {
    let mut ch = Chain::new();
    let b = ch.staked(|_, _| {});
    assert!(block_sig_ok(&b));
    let mut nosig = b.clone();
    nosig.sig = Some(vec![]);
    assert!(!block_sig_ok(&nosig));
    // The key in coinstake output 1, here as P2PK.
    assert_eq!(pos::block_signing_key(&b.txs[1].outputs[1].script_pubkey).map(|k| k.len()), Some(33));
}

/// Kotia 2.0.27 from 2027-01-01: after the pause, mined blocks again once the median time up to
/// the parent reaches the set time, each kind marked in its version and retargeted from the last
/// two of its kind; the stakers' retarget passes over mined blocks.
#[test]
fn mined_blocks_again_after_the_set_time() {
    let mut ch = Chain::new();
    // Twelve staked blocks; mining is allowed again on top of the eighth.
    let mut at = 0;
    for i in 0..12 {
        let b = ch.staked(|_, _| {});
        ch.push(b);
        if i == 7 {
            at = ch.mtp();
        }
    }
    let p = params_again(&ch, at);
    let c = p.chain_no;
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    // Up to the sixth staked block (the median time not there yet), then the checks on.
    let six = (LAST_POW + 6) as usize;
    for b in &ch.blocks[..=six] {
        db.connect_blocks(p, std::slice::from_ref(b)).unwrap();
    }
    turn_on(&db, c);
    let mined_v = 7 | POW_AGAIN_BIT;
    let invalid = |db: &ChainDb, b: &Block, what: &str| {
        let r = db.connect_blocks(p, std::slice::from_ref(b));
        assert!(matches!(r, Err(StoreError::InvalidBlock { .. })), "{what}: {r:?}");
    };
    // Too early: a mined block is refused, marked or not.
    let early = Chain { sk: ch.sk, blocks: ch.blocks[..=six].to_vec(), mods: ch.mods[..=six].to_vec(), coins: vec![], next_coin: 0 };
    invalid(&db, &early.mined(mined_v, early.mined_bits(), 60), "mined before the set time");
    // The rest of the staked blocks (a block with the bit before the set time is still staked).
    for b in &ch.blocks[six + 1..] {
        db.connect_blocks(p, std::slice::from_ref(b)).unwrap();
    }
    let ctx = db.stake_ctx(p, ch.height() + 1, true).unwrap();
    assert!(ctx.reactivated);
    let (last, before) = (ch.blocks[LAST_POW as usize].header, ch.blocks[LAST_POW as usize - 1].header);
    assert_eq!(ctx.base, Some((last.bits, last.time, before.time)), "the pause's last mined blocks stand in");

    // Now: unmarked, wrongly retargeted, or a staked block with the mark: refused.
    let bits = ch.mined_bits();
    invalid(&db, &ch.mined(7, bits, 60), "mined without the mark");
    invalid(&db, &ch.mined(mined_v, bits ^ 1, 60), "mined with other bits than the retarget's");
    let st = ch.staked(|_, _| {});
    let marked = make_v(mined_v, st.header.prev, st.header.time, st.header.bits, st.txs.clone(), Some(&ch.sk));
    invalid(&db, &marked, "staked with the mined mark");

    // A mined block, then a staked one retargeted past it, then a second mined one.
    let m1 = ch.mined(mined_v, bits, 60);
    db.connect_blocks(p, std::slice::from_ref(&m1)).unwrap();
    ch.push(m1.clone());
    assert_eq!(db.stake_row_at(c, ch.height()).unwrap().unwrap().mark, MARK_MINED);
    assert_eq!(db.stake_row_at(c, ch.height()).unwrap().unwrap().modifier, *ch.mods.last().unwrap());
    let s1 = ch.staked(|_, _| {});
    db.connect_blocks(p, std::slice::from_ref(&s1)).unwrap();
    ch.push(s1);
    assert_eq!(db.stake_row_at(c, ch.height()).unwrap().unwrap().mark, MARK_OK, "the stakers' retarget passes over the mined block");
    let ctx = db.stake_ctx(p, ch.height() + 1, true).unwrap();
    assert_eq!(ctx.base, Some((m1.header.bits, m1.header.time, last.time)));
    let m2 = ch.mined(mined_v, ch.mined_bits(), 30);
    db.connect_blocks(p, std::slice::from_ref(&m2)).unwrap();
    ch.push(m2);
    assert_eq!(db.stake_row_at(c, ch.height()).unwrap().unwrap().mark, MARK_MINED);
    // The pass over the same chain gives the same rows.
    let rows: Vec<Row> = (0..=ch.height()).map(|h| db.stake_row_at(c, h).unwrap().unwrap()).collect();
    clear_rows(&db, c);
    run_pass(&db, p, 7);
    for h in 0..=ch.height() {
        assert_eq!(db.stake_row_at(c, h).unwrap().unwrap(), rows[h as usize], "row at {h}");
    }
}

/// Without the rule (Kotia v2.4), a mined block after the pause stays refused, mark or not.
#[test]
fn without_the_rule_a_mined_block_after_the_pause_is_refused() {
    let (_d, db, ch, p) = synced(12);
    turn_on(&db, p.chain_no);
    for v in [7, 7 | POW_AGAIN_BIT] {
        let r = db.connect_blocks(p, std::slice::from_ref(&ch.mined(v, ch.mined_bits(), 60)));
        assert!(matches!(r, Err(StoreError::InvalidBlock { .. })), "version {v:x}: {r:?}");
    }
}

/// Blocks handed to the syncer as a peer would.
struct Src(Vec<Block>);

impl BlockSource for Src {
    fn get_headers(&mut self, locator: &[Hash256]) -> Result<Vec<HeaderEntry>, String> {
        let from = locator.iter().find_map(|l| self.0.iter().position(|b| b.hash() == *l)).map_or(0, |i| i + 1);
        Ok(self.0[from..].iter().map(|b| HeaderEntry { header: b.header, auxpow: None }).collect())
    }
    fn get_blocks(&mut self, hashes: &[Hash256]) -> Result<Vec<Vec<u8>>, String> {
        hashes.iter().map(|h| self.0.iter().find(|b| b.hash() == *h).map(|b| b.encode()).ok_or_else(|| format!("no block {h}"))).collect()
    }
    fn describe(&self) -> String {
        "test".into()
    }
}

fn sync(db: &ChainDb, p: &'static ChainParams, blocks: &[Block]) -> Result<(), SyncError> {
    let (s, mut src) = (Syncer::new(db, p), Src(blocks.to_vec()));
    while s.sync_headers_once(&mut src)? > 0 {}
    s.sync_blocks(&mut src, 1000, 50).map(|_| ())
}

const MINED_V: i32 = 0x2000_0000 | POW_AGAIN_BIT;
const KOT: u64 = 100_000_000;

impl Chain {
    fn copy(&self) -> Chain {
        Chain { sk: self.sk, blocks: self.blocks.clone(), mods: self.mods.clone(), coins: self.coins.clone(), next_coin: self.next_coin }
    }

    /// The next block mined with its work done (sha256d, see [`reopened`]), its coinbase paying `pays`, with `more` transactions.
    fn worked(&self, pays: u64, more: &[Tx]) -> Block {
        let prev = self.blocks.last().unwrap();
        let t = prev.header.time + 120;
        let mut txs = vec![coinbase(t, self.height() + 2, &[(pays, vec![0x51])])];
        txs.extend_from_slice(more);
        let mut b = make_v(MINED_V, prev.hash(), t, self.mined_bits(), txs, None);
        while !arcade_chain::pow::meets_target(&arcade_chain::pow::try_pow_hash(PowAlgo::Sha256d, &b.header.encode()).unwrap(), b.header.bits) {
            b.header.nonce += 1;
        }
        Block::parse_with(&b.encode(), &FMT).unwrap()
    }

    /// `kinds` on top: 'm' mined, 's' staked.
    fn grow(&mut self, kinds: &str) {
        for k in kinds.chars() {
            let b = if k == 'm' { self.worked(100 * KOT, &[]) } else { self.staked(|_, _| {}) };
            self.push(b);
        }
    }
}

/// Twelve staked blocks, mining allowed again on top of the eighth; the chain's rules, and those of a release that
/// didn't know mined blocks come again. (Their work is sha256d here: scrypt takes too long to do in a test.)
fn reopened() -> (Chain, &'static ChainParams, &'static ChainParams) {
    let mut ch = Chain::new();
    ch.grow("ssssssss");
    let at = ch.mtp();
    ch.grow("ssss");
    let mut new = params_again(&ch, at).clone();
    new.value_rules = KOTIA_MAIN.value_rules;
    let PowRule::PowThenStake { algo, .. } = &mut new.pow else { unreachable!() };
    *algo = PowAlgo::Sha256d;
    let mut old = new.clone();
    let PowRule::PowThenStake { pow_again, .. } = &mut old.pow else { unreachable!() };
    *pow_again = None;
    (ch, Box::leak(Box::new(new)), Box::leak(Box::new(old)))
}

/// A store holding `blocks`, connected one at a time.
fn holding(p: &ChainParams, blocks: &[Block], on: bool) -> (tempfile::TempDir, ChainDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    for b in blocks {
        db.connect_blocks(p, std::slice::from_ref(b)).unwrap();
    }
    if on {
        turn_on(&db, p.chain_no);
    }
    (dir, db)
}

fn tip(db: &ChainDb, p: &ChainParams) -> Hash256 {
    db.tip(p.chain_no).unwrap().unwrap().hash
}

fn forget_done(db: &ChainDb, c: u16) {
    db.set_state_text(c, "pow_again_checked", None).unwrap();
}

/// The branch with more staked blocks wins, however many mined ones the other has; mined blocks decide between
/// branches with as many. And confirmations count the staked ones alone.
#[test]
fn staked_blocks_outweigh_mined_ones() {
    let (ch, p, _) = reopened();
    let c = p.chain_no;
    let (_d, db) = holding(p, &ch.blocks, true);
    let (mut mined, mut staked) = (ch.copy(), ch.copy());
    mined.grow("mmmmm");
    staked.grow("ss");
    sync(&db, p, &mined.blocks).unwrap();
    assert_eq!(tip(&db, p), mined.blocks.last().unwrap().hash());
    let m = db.money_depth(p).unwrap();
    assert!(m.confirms(), "a mined tip doesn't stop money on the chain");
    assert_eq!((m.at(mined.height()), m.at(mined.height() - 4)), (0, 0), "under mined blocks alone");
    assert_eq!((m.at(ch.height()), m.at(ch.height() - 5)), (1, 6));
    assert_eq!(m.at(3), ch.height() - 2);
    // Two staked blocks against five mined ones.
    sync(&db, p, &staked.blocks).unwrap();
    assert_eq!(tip(&db, p), staked.blocks.last().unwrap().hash(), "the shorter, staked branch");
    mined.grow("mm");
    sync(&db, p, &mined.blocks).unwrap();
    assert_eq!(tip(&db, p), staked.blocks.last().unwrap().hash());
    // Mined and staked blocks in turn: the run holds, the staked ones count.
    staked.grow("msm");
    sync(&db, p, &staked.blocks).unwrap();
    assert_eq!(tip(&db, p), staked.blocks.last().unwrap().hash());
    let m = db.money_depth(p).unwrap();
    let top = staked.height();
    assert!(m.confirms());
    assert_eq!([0, 1, 2, 3, 4].map(|n| m.at(top - n)), [0, 1, 1, 2, 3]);
    assert_eq!(m.at(top - 1), 1, "asked again after a deeper look");
    // A block that broke a rule still ends the run.
    let bn = db.header(c, &staked.blocks[top as usize - 2].hash()).unwrap().unwrap().b;
    let row = db.stake_row(c, bn).unwrap().unwrap();
    db.store(c).write(|w| w.put(STAKE, &k_block(c, bn), &encode(&Row { mark: MARK_BAD, ..row }))).unwrap();
    let m = db.money_depth(p).unwrap();
    assert_eq!([1, 2, 3].map(|n| m.at(top - n)), [1, 0, 0]);
}

/// Up to the set time nothing changes: the same total work, stake rows and best header with the rule and without,
/// also for a staked block that happens to have the mark.
#[test]
fn before_the_set_time_nothing_changes() {
    let mut ch = Chain::new();
    ch.grow("ss");
    let base = ch.blocks.len();
    for i in 0..6 {
        let b = ch.staked(|_, _| {});
        ch.push(if i % 2 == 0 { make_v(b.header.version | POW_AGAIN_BIT, b.header.prev, b.header.time, b.header.bits, b.txs.clone(), Some(&ch.sk)) } else { b });
    }
    let (old, new) = (params(&ch.blocks[0]), params_again(&ch, ch.blocks.last().unwrap().header.time + 1));
    let got: Vec<_> = [old, new]
        .iter()
        .map(|p| {
            let (_d, db) = holding(p, &ch.blocks[..base], true);
            sync(&db, p, &ch.blocks).unwrap();
            assert_eq!(tip(&db, p), ch.blocks.last().unwrap().hash());
            let m = db.money_depth(p).unwrap();
            ch.blocks.iter().map(|b| {
                let r = db.header(p.chain_no, &b.hash()).unwrap().unwrap();
                (r.clone(), db.stake_row(p.chain_no, r.b).unwrap(), m.at(r.height))
            }).collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(got[0], got[1]);
    for h in base..ch.blocks.len() {
        let step = got[1][h].0.work.checked_sub(got[1][h - 1].0.work).unwrap();
        assert_eq!(step, old.min_work(), "each staked block the minimum, at {h}");
    }
}

/// Everything stored for `blocks`: headers (their status and total work) and stake rows.
fn stored(db: &ChainDb, p: &ChainParams, blocks: &[Block]) -> Vec<(u8, arcade_chain::pow::U256, Option<Row>)> {
    blocks.iter().map(|b| {
        let r = db.header(p.chain_no, &b.hash()).unwrap().unwrap();
        (r.status, r.work, db.stake_row(p.chain_no, r.b).unwrap())
    }).collect()
}

/// An arcade updated after the first mined block, its stake checks on: the older release marked that block invalid
/// with all built on it, and stopped. The new one goes on, as an arcade that had the rule all along.
#[test]
fn a_mined_block_an_older_release_refused_is_taken_after_the_update() {
    let (mut ch, new, old) = reopened();
    let c = new.chain_no;
    let (_d, db) = holding(old, &ch.blocks, true);
    let (_d2, fresh) = holding(new, &ch.blocks, true);
    let before = ch.blocks.last().unwrap().hash();
    ch.grow("msmsm");
    let r = sync(&db, old, &ch.blocks);
    assert!(matches!(r, Err(SyncError::InvalidBlock { .. })), "{r:?}");
    assert_eq!((tip(&db, old), db.best_header(c).unwrap()), (before, Some(before)), "stopped");
    sync(&fresh, new, &ch.blocks).unwrap();
    // The update.
    sync(&db, new, &ch.blocks).unwrap();
    assert_eq!(tip(&db, new), ch.blocks.last().unwrap().hash());
    assert_eq!(stored(&db, new, &ch.blocks), stored(&fresh, new, &ch.blocks));
    assert_eq!(db.stake_row_at(c, ch.height()).unwrap().unwrap().mark, MARK_MINED);
    // Run again (it was stopped before it was noted as done): nothing changes.
    forget_done(&db, c);
    db.pow_again_recheck(new).unwrap();
    assert_eq!(stored(&db, new, &ch.blocks), stored(&fresh, new, &ch.blocks));
    assert_eq!(db.best_header(c).unwrap(), Some(ch.blocks.last().unwrap().hash()));
    // Done is done: a mark made by this release stays.
    db.mark_invalid(new, &ch.blocks.last().unwrap().hash(), None).unwrap();
    db.pow_again_recheck(new).unwrap();
    assert_eq!(db.header(c, &ch.blocks.last().unwrap().hash()).unwrap().unwrap().status, crate::db::STATUS_INVALID);
}

/// The same with its checks not on: it followed the chain, with the mined blocks' rows marked bad and their headers
/// weighed like staked ones. A block that is bad under the new rule too stays so, before the set time and after.
#[test]
fn rows_and_weights_of_an_older_release_are_put_right() {
    let (mut ch, new, old) = reopened();
    let c = new.chain_no;
    let (_d, db) = holding(old, &ch.blocks, false);
    let (_d2, fresh) = holding(new, &ch.blocks, false);
    ch.grow("mmsms");
    sync(&db, old, &ch.blocks).unwrap();
    sync(&fresh, new, &ch.blocks).unwrap();
    let (s, _) = run_pass(&db, old, 1000);
    assert!(!s.on && s.bad >= 3, "{s:?}");
    assert_ne!(stored(&db, new, &ch.blocks), stored(&fresh, new, &ch.blocks));
    db.pow_again_recheck(new).unwrap();
    assert_eq!(stored(&db, new, &ch.blocks), stored(&fresh, new, &ch.blocks));
    let s = db.stake_status(new).unwrap();
    assert_eq!((s.bad, s.last_bad), (0, None));
    // Stopped halfway through the rows: the rest is done the next time.
    let h = ch.height() - 4;
    let bn = db.header(c, &ch.blocks[h as usize].hash()).unwrap().unwrap().b;
    let row = db.stake_row(c, bn).unwrap().unwrap();
    db.store(c).write(|w| w.put(STAKE, &k_block(c, bn), &encode(&Row { mark: MARK_BAD, ..row }))).unwrap();
    forget_done(&db, c);
    db.pow_again_recheck(new).unwrap();
    assert_eq!(stored(&db, new, &ch.blocks), stored(&fresh, new, &ch.blocks));
    assert!(run_pass(&db, new, 1000).0.on, "the checks go on");

    // One that pays out too much, taken by the older release: it stays marked.
    let (mut ch, new, old) = reopened();
    let (_d, db) = holding(old, &ch.blocks, false);
    let b = ch.worked(100 * KOT + 1, &[]);
    ch.push(b);
    ch.grow("s");
    sync(&db, old, &ch.blocks).unwrap();
    run_pass(&db, old, 1000);
    db.pow_again_recheck(new).unwrap();
    let marks = [1, 0].map(|n| db.stake_row_at(c, ch.height() - n).unwrap().unwrap().mark);
    assert_eq!(marks, [MARK_BAD, MARK_OK]);
    let s = db.stake_status(new).unwrap();
    assert_eq!((s.bad, s.last_bad), (1, Some(ch.height() - 1)));
}

/// A mined block pays at most 100 KOT and its fees, and none of its transactions more than it spends; and it
/// has no block signature: a copy with one is damaged, and the block itself still good.
#[test]
fn a_mined_block_pays_no_more_than_the_network_lets_it() {
    let (ch, p, _) = reopened();
    let c = p.chain_no;
    let coin = ch.coins[20].0;
    let t = ch.blocks.last().unwrap().header.time;
    let spend = |out: u64| tx(t, &[(coin, 0, vec![])], &[(out, vec![0x51])]);
    let full = 100 * KOT;
    let cases = [
        (full + 1, vec![], false),
        (full + 11, vec![spend(VALUE - 10)], false),
        (full, vec![spend(VALUE + 1)], false),
        (full + 10, vec![spend(VALUE - 10)], true),
    ];
    for on in [true, false] {
        for (pays, more, good) in &cases {
            let (_d, db) = holding(p, &ch.blocks, on);
            let r = db.connect_blocks(p, &[ch.worked(*pays, more)]);
            match (on, good) {
                (true, false) => assert!(matches!(r, Err(StoreError::InvalidBlock { .. })), "{pays}: {r:?}"),
                _ => {
                    r.unwrap();
                    let row = || db.stake_row_at(c, ch.height() + 1).unwrap().unwrap().mark;
                    assert_eq!(row(), if *good { MARK_MINED } else { MARK_BAD }, "{pays}");
                    let as_connected = row();
                    clear_rows(&db, c);
                    run_pass(&db, p, 1000);
                    assert_eq!(row(), as_connected, "the pass says the same");
                }
            }
        }
    }
    let (_d, db) = holding(p, &ch.blocks, true);
    let good = ch.worked(full, &[]);
    let mut raw = good.encode();
    assert_eq!(raw.pop(), Some(0));
    raw.extend_from_slice(&[3, 1, 2, 3]);
    let signed = Block::parse_with(&raw, &FMT).unwrap();
    assert_eq!(signed.hash(), good.hash());
    let r = sync(&db, p, &[&ch.blocks[..], &[signed]].concat());
    assert!(matches!(r, Err(SyncError::BadBlock { .. })), "{r:?}");
    assert_eq!(db.header(c, &good.hash()).unwrap().unwrap().status, crate::db::STATUS_HEADER);
    sync(&db, p, &[&ch.blocks[..], &[good.clone()]].concat()).unwrap();
    assert_eq!(tip(&db, p), good.hash());
}
