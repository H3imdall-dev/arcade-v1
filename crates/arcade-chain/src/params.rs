//! Per-chain parameters. A chain is data, not code.
//!
//! Sources (via the Arcade v1.0 session, 2026-11-07; see docs/compat/SPEC.md):
//! Pepecoin Core chainparams.cpp (master 4fb5a0cd93) and the GX10's live testnet node;
//! DigiByte Core v9.26.7; Kotia upstream (eleonoraandrea/kotiacash); the Python
//! arcade's config.py / rawchain.py. Live peers checked from this PC.

use crate::asert::{Anchor, Asert};
use crate::format::Format;
use crate::hash::Hash256;
use crate::header::Header;
use crate::pow::{meets_target, target_from_bits, try_pow_hash, work_from_bits, PowAgain, PowAlgo, PowRule, POW_AGAIN_BIT, U256};

/// Dogecoin 1.14's AuxPoW header rules, as Dogecoin, Pepecoin, Shibacoin, Luckycoin and Flopcoin
/// Core apply them (CheckAuxPowProofOfWork and ContextualCheckBlockHeader):
/// - before `start`, a block with the AuxPoW flag is refused (early-auxpow-block);
/// - from `start` on, a legacy block is refused (late-legacy-block);
/// - with `strict_chain_id`, a block that is not legacy must carry the chain's id
///   ([`ChainParams::auxpow_chain_id`]) in its version, at any height.
///
/// "Legacy" is these Cores' `IsLegacy()`: version 1, or version 2 with chain id 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuxpowRules {
    pub start: u32,
    pub strict_chain_id: bool,
}

/// The coin rules Core checks when it connects a block, for chains where they are known
/// exactly (taken from that chain's Core and run over its whole history): every input spends
/// a matured coin, a transaction pays out no more than it spends, no amount leaves
/// MoneyRange, and the coinbase pays at most the subsidy plus the fees. None = not checked.
#[derive(Clone, Copy, Debug)]
pub struct ValueRules {
    /// MAX_MONEY, in the chain's smallest unit.
    pub max_money: u64,
    /// The subsidy of the block at `height`, whose parent is `prev`.
    pub subsidy: fn(u32, &Hash256) -> u64,
    /// The blocks a coinbase made at `height` must wait before it can be spent.
    pub maturity: fn(u32) -> u32,
    /// The blocks a Litecoin MWEB peg-out (a HogEx output after the first) must wait (Litecoin
    /// PEGOUT_MATURITY, 6); 0 on chains without MWEB.
    pub pegout_maturity: u32,
    /// What else a chain asks of the coinbase, given its height and the block's subsidy (a
    /// development fund's outputs: Wojakcoin, Junkcoin); the reason when it fails.
    pub coinbase_rule: Option<fn(u32, &crate::tx::Tx, u64) -> Result<(), String>>,
    /// Proof of stake (Kotia): a block whose second transaction is a coinstake pays its staker at
    /// most this plus the block's fees (the coinstake's out less in), and its coinbase nothing.
    pub stake_reward: Option<fn(u32) -> u64>,
    /// Checked when a block is connected. False until a replay of the chain's whole history
    /// (chains.check_rules) found no real block breaking them; the replay checks them either way.
    pub enforced: bool,
}

/// [`Block::check`], except for the chain's genesis block: Core never checks that one (it is built
/// in), and some chains' genesis breaks rules every later block keeps (Luckycoin's coinbase script
/// is over 100 bytes). The genesis is known by its hash, checked against the params.
pub fn check_block_body(params: &ChainParams, b: &crate::block::Block) -> Result<(), crate::block::BlockError> {
    if b.hash() == params.genesis_hash() {
        return Ok(());
    }
    b.check_with(params.coinbase_script_max)?;
    if params.format.mweb {
        crate::mweb::check_block(b)?;
    }
    // Kotia: a mined block's signature is empty (main.cpp CheckBlockSignature). The block's id doesn't
    // cover it, so one that carries a signature is a damaged copy, not a bad block. Asked of the
    // blocks mined again alone (none is as old as the set time); the ones before are left as they were.
    if params.pow_again().is_some_and(|a| b.header.time > a.mtp) && !b.is_proof_of_stake() && b.sig.as_ref().is_some_and(|s| !s.is_empty()) {
        return Err(crate::block::BlockError::MinedSignature);
    }
    Ok(())
}

/// Script flags, as libbitcoinconsensus (and Core's interpreter) number them.
pub const SCRIPT_P2SH: u32 = 1 << 0;
pub const SCRIPT_DERSIG: u32 = 1 << 2;
pub const SCRIPT_NULLDUMMY: u32 = 1 << 4;
pub const SCRIPT_CHECKLOCKTIMEVERIFY: u32 = 1 << 9;
/// BIP112, and with it BIP68 sequence locks and BIP113 median-time lock times (Core turns all three
/// on with the CSV deployment).
pub const SCRIPT_CHECKSEQUENCEVERIFY: u32 = 1 << 10;
/// SegWit: witness scripts, and with it the block weight, witness signature operations and the
/// witness commitment rules.
pub const SCRIPT_WITNESS: u32 = 1 << 11;
/// Taproot (the check needs every coin the transaction spends).
pub const SCRIPT_TAPROOT: u32 = 1 << 17;

/// The rest of what Core checks when it connects a block, for chains where it is known exactly
/// (step 3): every input's script against the coin it spends, with the flags in force at that
/// height; the coinbase starting with the height (BIP34); the lowest block version (bad-version);
/// each transaction final at the block (lock time); and the size and signature-operation limits.
/// Scripts are checked above the chain's newest checkpoint (Core's "assume valid": V1 allows no
/// fork under it), or everywhere with ARCADE_VERIFY_ALL_SCRIPTS=1. None = not checked.
#[derive(Clone, Copy, Debug)]
pub struct BlockRules {
    /// Script flags for a block at `height`.
    pub script_flags: fn(u32) -> u32,
    /// From this height the coinbase script starts with the height (BIP34).
    pub bip34_height: u32,
    /// The lowest version a block at `height` may carry: its base version (nVersion % 256) on a
    /// chain with AuxPoW, the whole nVersion on the others (see [`rule_version`]).
    pub min_version: fn(u32) -> i32,
    /// Most bytes in a block, and in one transaction (witness data not counted).
    pub max_block_size: usize,
    /// Most block weight (base size x 3 + total size, Litecoin's MWEB part not counted).
    pub max_block_weight: usize,
    /// Most signature operations in a block, legacy plus P2SH redeem scripts; with SegWit, a quarter
    /// of the most signature-operation cost (legacy and P2SH count 4 each, witness ones 1).
    pub max_sigops: u32,
    /// 32 bytes a chain hashes ahead of each signature's message from `height` on (None: plain
    /// Bitcoin signature hashing). Luckycoin's "revival" CHAIN_ID, against replays across forks.
    pub sighash_prefix: fn(u32) -> Option<&'static [u8; 32]>,
    /// A chain's own version rule besides the floor (Bellscoin's base-version mask, Junkcoin's
    /// version bits), on the whole nVersion at a height; the reason when it fails.
    pub version_rule: Option<fn(u32, i32) -> Result<(), String>>,
    /// Whether the chain's scripts can be run here: by libbitcoinconsensus, or by arcade-bchvm on a Bitcoin Cash
    /// network (`format.cash`). Not Kotia's (its transactions carry a time, which its signatures hash too).
    pub scripts: bool,
    /// Checked when a block is connected (see [`ValueRules::enforced`]).
    pub enforced: bool,
}

/// No signature-hash prefix at any height.
pub fn no_sighash_prefix(_: u32) -> Option<&'static [u8; 32]> {
    None
}

/// The version a block's version floor is checked against: GetBaseVersion (nVersion %
/// VERSION_AUXPOW, C++ %, which Rust's matches) on chains with AuxPoW, the whole nVersion on the
/// others (Litecoin's and Bitcoin's bad-version).
pub fn rule_version(params: &ChainParams, version: i32) -> i32 {
    if params.format.auxpow { version % 256 } else { version }
}

/// `CPureBlockHeader::IsLegacy()` in the Dogecoin 1.14 family.
pub fn is_legacy(h: &Header) -> bool {
    h.version == 1 || (h.version == 2 && h.chain_id() == 0)
}

#[derive(Clone, Debug)]
pub struct ChainParams {
    /// Short key, as Arcade V1.0 names the coin everywhere people see it and in its own
    /// settings: the ticker in lowercase ("pep", "peptest", "doge", "dgb", "dgbtest", ...).
    pub key: &'static str,
    /// The chain's name on the arcade mesh and in protocol data (what the existing arcades
    /// call it: "test", "main", "doge", ...). Used only on the wire and for protocol rules.
    pub net: &'static str,
    /// Store chain number (2 bytes in every key). Assigned once, never reused.
    pub chain_no: u16,
    pub name: &'static str,
    pub magic: [u8; 4],
    pub p2p_port: u16,
    pub genesis: &'static str,
    /// Raw genesis header hex (80 bytes); empty = fetch the genesis block from a peer and
    /// check it against `genesis`.
    pub genesis_header: &'static str,
    pub format: Format,
    pub pow: PowRule,
    /// Apply the arcade's MAX_EASIER rule. Off for DigiByte and Kotia, as in the existing
    /// arcade (its DGB index halted on 2026-10-28 when the rule misfired on multi-algo: each
    /// algorithm keeps its own difficulty, so a block's parent may be far harder), and for
    /// Wojakcoin (its averaging window eases more than 4x per block). Where it is off, bits
    /// are not bounded by the parent: headers whose work isn't checked count only
    /// [`ChainParams::min_work`].
    pub max_easier: bool,
    pub pow_limit_bits: u32,
    /// A block at or below powLimit difficulty is always accepted (testnet rule).
    pub min_difficulty_blocks: bool,
    /// From this height a header's bits must be exactly the Digishield next work
    /// ([`crate::pepecoin::next_bits`], testnet min-difficulty rule included). None = only the
    /// MAX_EASIER step is checked. Set only where the rule was compared with every real header
    /// (arcade-chaindb examples/checkbits, or arcade-chain examples/rpcheaders against a node).
    pub digishield_from: Option<u32>,
    /// From its height on, a header's bits must be exactly the absolute ASERT target, counted from
    /// an anchor block on the header's own branch ([`crate::asert`], [`check_asert`]). None = no
    /// such rule.
    pub asert: Option<Asert>,
    /// AuxPoW chain id to check in merge-mined headers; None = not checked.
    pub auxpow_chain_id: Option<u32>,
    pub auxpow_strict_chain_id: bool,
    /// The header rules Dogecoin 1.14's AuxPoW code puts on every block of the chain (see
    /// [`AuxpowRules`]); None = not checked here (chains on other AuxPoW code: Bells, Junkcoin).
    pub auxpow_rules: Option<AuxpowRules>,
    /// Coin rules checked when a block is connected ([`ValueRules`]).
    pub value_rules: Option<ValueRules>,
    /// Scripts and the rest of Core's block rules ([`BlockRules`]).
    pub block_rules: Option<BlockRules>,
    pub bech32_hrp: Option<&'static str>,
    pub p2pkh_version: u8,
    pub p2sh_version: u8,
    pub wif_version: u8,
    /// The coin type in m/44'/<coin>'/... under ARCADE's first ("shared") path scheme: Dogecoin's 3 on every mainnet coin
    /// but Bitcoin (0), 1 on every test chain. Accounts made before the standard scheme keep deriving with it forever.
    pub bip44_coin_type: u32,
    /// The coin's registered SLIP-0044 coin type (the "standard" scheme other wallets use): new accounts derive with
    /// this one (arcade_wallet::keys::Paths). Test chains and regtests: 1.
    pub slip44_coin_type: u32,
    pub protocol_version: i32,
    pub dns_seeds: &'static [&'static str],
    pub fixed_peers: &'static [&'static str],
    pub checkpoints: &'static [(u32, &'static str)],
    pub coinbase_maturity: u32,
    /// Most bytes in a coinbase script (Core's bad-cb-length: 2 to 100; Junkcoin allows 110).
    pub coinbase_script_max: usize,
    /// The arcade's ledger index starts here (activation / index floor).
    pub index_start: u32,
    /// Init installs (`arcade chain add <key> --init`): the headers phase is done only once the
    /// best header chain has at least this much total work (big-endian hex, as Core prints
    /// nMinimumChainWork; empty = no floor). A guard against a few sources feeding a made-up
    /// low-work chain: they would have to out-work this. Set well below the real tip, so a new
    /// release never waits for work the network hasn't done yet.
    pub min_chain_work: &'static str,
    /// Init installs' trust floor: a release checkpoint (height, block hash) the header chain
    /// must contain before the headers phase is done, taken from two independent sources (our
    /// own nodes' chain data plus the coin's Core source or a public explorer; the sources are
    /// in a comment beside each). Headers at its height must be this block, and no fork may
    /// start under it, as with [`ChainParams::checkpoints`]; unlike those, scripts under it
    /// are still checked (it is not an "assume valid" point). None: init installs are refused.
    /// min_chain_work alone is weak on small merge-mined chains: a big scrypt pool can make
    /// their work cheaply; it can't make a chain through this block.
    pub init_checkpoint: Option<(u32, &'static str)>,
}

/// The part of an unchecked block's work that a block mined again after the pause counts
/// ([`ChainParams::header_work`]): about what Kotia's mined blocks weigh beside its staked ones.
pub const MINED_AGAIN_SHARE: u64 = 100_000;

impl ChainParams {
    pub fn genesis_hash(&self) -> Hash256 {
        Hash256::from_hex(self.genesis).expect("valid genesis hex")
    }

    pub fn genesis_header(&self) -> Option<Header> {
        if self.genesis_header.is_empty() {
            return None;
        }
        let raw: [u8; 80] = hex::decode(self.genesis_header)
            .expect("hex")
            .try_into()
            .expect("80 bytes");
        Some(Header::parse(&raw))
    }

    pub fn block_id(&self, h: &Header) -> Hash256 {
        self.format.block_id(h)
    }

    /// The work of a powLimit block: what a header counts when its work isn't checked.
    pub fn min_work(&self) -> U256 {
        work_from_bits(self.pow_limit_bits)
    }

    /// The work a header adds to its chain. Only a checked proof of work (the header's own, or
    /// an AuxPoW parent's, which the caller checks) counts what its bits claim. A header whose
    /// work isn't checked (DigiByte algorithms not implemented here, proof-of-stake blocks)
    /// counts as a powLimit block, never more than it claims: otherwise one made-up header with
    /// tiny bits would outweigh the whole chain.
    ///
    /// So on a chain of such blocks (Kotia after its last PoW height) every block weighs the
    /// same and the longest chain wins; see sync's UNVERIFIED_REORG_DEPTH for the limit on how
    /// deep such a chain may take the tip back.
    ///
    /// A block mined there again (`mined_again`, from [`Self::mined_again`]) counts 1/[`MINED_AGAIN_SHARE`]
    /// of that, at least 1, though its work is checked. Kotia weighs a block by its bits, and its
    /// staked blocks' bits are some 100,000 times harder than its mined ones'. So here as there
    /// the branch with more staked blocks wins, and mined ones only decide between equals.
    pub fn header_work(&self, bits: u32, check: PowCheck, height: u32, mined_again: bool) -> U256 {
        let claimed = work_from_bits(bits);
        if mined_again {
            return claimed.min(self.min_work().div_u64(MINED_AGAIN_SHARE)).max(U256([1, 0, 0, 0]));
        }
        let after_pause = self.staked_from().is_some_and(|f| height >= f);
        match check {
            PowCheck::Verified | PowCheck::AuxPow if !after_pause => claimed,
            _ => claimed.min(self.min_work()),
        }
    }

    /// Whether a header at `height` is of a block mined again after the pause ([`PowAgain`]): it has the mark, and
    /// mining was allowed again on its parent. `below` is the chain under it, parent first. Before
    /// that the mark means nothing. Headers are only stored on top of stored ones, back to block 0, so a sync of
    /// headers alone knows the median time too. Should fewer than it needs be there, the header's own time stands
    /// in: a block is always later than its parent's median time.
    pub fn mined_again(&self, h: &Header, height: u32, below: &[Header]) -> bool {
        let Some(again) = self.pow_again() else { return false };
        h.version & POW_AGAIN_BIT != 0
            && self.staked_from().is_some_and(|f| height >= f)
            && median_time_below(height, below).unwrap_or(h.time) >= again.mtp
    }

    /// Mined blocks again after the last proof-of-work height (Kotia from 2027-01-01): their rule,
    /// if the chain has one.
    pub fn pow_again(&self) -> Option<PowAgain> {
        match self.pow {
            PowRule::PowThenStake { pow_again, .. } => pow_again,
            _ => None,
        }
    }

    /// Whether a block's confirmations for money count the checked work above it rather than
    /// its depth (arcade_chaindb::proven). True where a header's bits are not tied to the
    /// chain's difficulty here (no MAX_EASIER step, no retarget check: DigiByte, Kotia,
    /// Wojakcoin) or some headers' work can't be checked at all (DigiByte's Groestl, Qubit and
    /// Odocrypt; Kotia's staked blocks): there a block at the minimum difficulty, or one whose
    /// work isn't checked, costs next to nothing to make, so a block on top proves nothing.
    /// Not the ARCADE chain: its blocks carry no work, and its own rules settle them.
    pub fn confirms_by_proven_work(&self) -> bool {
        let arcade = ARCADE_CHAINS.iter().any(|(c, _)| *c == self.chain_no);
        !arcade && ((!self.max_easier && self.digishield_from.is_none()) || !matches!(self.pow, PowRule::Single(_)))
    }

    /// Whether confirmations for money are counted here in blocks of the chain's usual work
    /// (arcade_chaindb::proven). Not on a test chain that has blocks of the least difficulty by its
    /// own rules, nor where [`Self::confirms_by_proven_work`] holds.
    pub fn confirms_by_usual_work(&self) -> bool {
        self.max_easier && self.digishield_from.is_none() && !self.min_difficulty_blocks && !self.confirms_by_proven_work()
    }

    /// The height from which every block is staked, not mined (Kotia after its last
    /// proof-of-work height). There a block's stake is checked as it connects
    /// (arcade_chaindb::stake: kernel, retarget, block signature, times), and confirmations
    /// count checked staked blocks instead of work (arcade_chaindb::proven).
    pub fn staked_from(&self) -> Option<u32> {
        match self.pow {
            PowRule::PowThenStake { last_pow_height, .. } => Some(last_pow_height.saturating_add(1)),
            _ => None,
        }
    }

    /// Confirmations the other side's lock in a swap needs on this chain before it counts:
    /// [`STAKE_LOCK_CONFIRMS`] on a staked chain (anybody holding a large share of the coin can
    /// make blocks without spending work, so recent blocks are cheaper to replace), else 1.
    pub fn lock_confirms(&self) -> u32 {
        if self.staked_from().is_some() { STAKE_LOCK_CONFIRMS } else { 1 }
    }

    /// The checkpoint hash at `height`, if there is one (the init checkpoint included).
    pub fn checkpoint_at(&self, height: u32) -> Option<Hash256> {
        self.checkpoints.iter().chain(self.init_checkpoint.iter()).find(|(h, _)| *h == height).map(|(_, x)| Hash256::from_hex(x).expect("valid checkpoint hex"))
    }

    /// For a chain with another's genesis and network magic (Bitcoin Cash chipnet and testnet4): the lowest checkpoint
    /// height where the two have different blocks, and this chain's block there. The two are one chain under it, so a
    /// peer's network is known only by whether it has this block (sync's same-network check).
    pub fn fork_pin(&self) -> Option<(u32, Hash256)> {
        ALL_CHAINS.iter()
            .filter(|o| o.chain_no != self.chain_no && o.genesis == self.genesis && o.magic == self.magic)
            .filter_map(|o| self.checkpoints.iter().filter(|(h, x)| o.checkpoints.iter().any(|(oh, ox)| oh == h && ox != x)).map(|(h, _)| *h).min())
            .min()
            .and_then(|h| self.checkpoint_at(h).map(|x| (h, x)))
    }

    /// [`ChainParams::min_chain_work`] as a number (zero = no floor).
    pub fn min_chain_work(&self) -> U256 {
        let mut b = [0u8; 32];
        match hex::decode(self.min_chain_work) {
            Ok(v) if v.len() == 32 => b.copy_from_slice(&v),
            _ => return U256::ZERO,
        }
        U256::from_be_bytes(&b)
    }

    /// The most bytes one block can take on the wire. On a SegWit chain without MWEB the weight
    /// limit bounds a block's whole serialized size (weight = base x 3 + total), plus room for
    /// an AuxPoW proof; elsewhere the protocol's message limit (blocks there may be bigger than
    /// their rules say: Litecoin's MWEB part is not counted, other chains' limits are not all
    /// known exactly).
    pub fn max_block_bytes(&self) -> usize {
        match self.block_rules {
            Some(r) if self.format.segwit && !self.format.mweb => (r.max_block_weight.max(r.max_block_size) + (1 << 20)).min(crate::p2p::MAX_MESSAGE),
            _ => crate::p2p::MAX_MESSAGE,
        }
    }

    /// Scripts at or under this height are taken as valid unless ARCADE_VERIFY_ALL_SCRIPTS=1
    /// (Core's "assume valid"): the newest of [`ChainParams::checkpoints`], since no fork may
    /// start under it. The init checkpoint is a fence against header spam only: scripts under
    /// it are checked as before it was set.
    pub fn assume_valid(&self) -> Option<u32> {
        self.checkpoints.iter().map(|(h, _)| *h).max()
    }

    /// The highest checkpoint height (the init checkpoint included) at or below `height`: no
    /// fork may start under it.
    pub fn last_checkpoint(&self, height: u32) -> Option<u32> {
        self.checkpoints.iter().chain(self.init_checkpoint.iter()).map(|(h, _)| *h).filter(|h| *h <= height).max()
    }

    /// The init checkpoint as (height, hash).
    pub fn init_floor(&self) -> Option<(u32, Hash256)> {
        self.init_checkpoint.map(|(h, x)| (h, Hash256::from_hex(x).expect("valid checkpoint hex")))
    }
}

/// How far ahead of our clock a header's time may be (MAX_FUTURE_BLOCK_TIME, two hours, as
/// in every chain here; Kotia's own limit for staked blocks is tighter, never looser).
pub const MAX_FUTURE_BLOCK_TIME: u32 = 2 * 60 * 60;

/// A header's time must be after the median of this many blocks before it.
pub const MEDIAN_TIME_SPAN: usize = 11;

/// The arcade's header-link rule (rawchain.py MAX_EASIER): a block's target may be at most
/// 4x its parent's; getting harder is never limited; on min-difficulty chains a block at or
/// under powLimit is always fine.
pub const MAX_EASIER: u64 = 4;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HeaderError {
    #[error("prev hash does not match parent")]
    BadLink,
    #[error("invalid bits")]
    BadBits,
    #[error("proof of work does not meet target")]
    BadPow,
    #[error("difficulty drops more than {MAX_EASIER}x from parent")]
    TooEasy,
    #[error("unknown mining algorithm in header version")]
    UnknownAlgo,
    #[error("not the checkpoint's block")]
    Checkpoint,
    #[error("time is not after the median of the last {MEDIAN_TIME_SPAN} blocks")]
    TimeTooOld,
    #[error("time is more than two hours ahead of our clock")]
    TimeTooNew,
    #[error("bits are not the chain's next difficulty")]
    BadDifficulty,
    #[error("legacy block after merge mining started (late-legacy-block)")]
    LateLegacy,
    #[error("merge-mined block before merge mining started (early-auxpow-block)")]
    EarlyAuxpow,
    #[error("block does not carry the chain's AuxPoW chain id (got {got}, expected {want})")]
    WrongChainId { got: u32, want: u32 },
    #[error("block version {got} is too old at this height (bad-version, at least {want})")]
    BadVersion { got: i32, want: i32 },
    #[error("{0} (bad-version)")]
    VersionRule(String),
}

/// The [`AuxpowRules`] for a header at `height` (nothing to check where the chain has none).
pub fn check_auxpow_rules(params: &ChainParams, h: &Header, height: u32) -> Result<(), HeaderError> {
    let Some(rules) = params.auxpow_rules else { return Ok(()) };
    let legacy = is_legacy(h);
    if rules.strict_chain_id && !legacy {
        if let Some(want) = params.auxpow_chain_id {
            if h.chain_id() != want {
                return Err(HeaderError::WrongChainId { got: h.chain_id(), want });
            }
        }
    }
    if height >= rules.start {
        if legacy {
            return Err(HeaderError::LateLegacy);
        }
    } else if h.is_auxpow() {
        return Err(HeaderError::EarlyAuxpow);
    }
    Ok(())
}

pub fn too_easy(params: &ChainParams, bits: u32, parent_bits: u32) -> bool {
    let (Some(t), Some(pt)) = (target_from_bits(bits), target_from_bits(parent_bits)) else {
        return true;
    };
    if params.min_difficulty_blocks {
        if let Some(limit) = target_from_bits(params.pow_limit_bits) {
            if t <= limit {
                return false;
            }
        }
    }
    // t > pt * 4  (saturating: if pt*4 overflows, nothing is too easy)
    let mut pt4 = pt;
    for _ in 0..2 {
        pt4 = match pt4.checked_add(pt4) {
            Some(x) => x,
            None => return false,
        };
    }
    t > pt4
}

/// Confirmations a swap lock needs on a staked chain (Martin 2026-11-22: 6 for Kotia).
pub const STAKE_LOCK_CONFIRMS: u32 = 6;

/// What a header check established about its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowCheck {
    /// The header's own PoW hash meets its target.
    Verified,
    /// Merge-mined: the caller must check the AuxPoW's parent header.
    AuxPow,
    /// Not checkable yet (some DigiByte algorithms, Kotia proof of stake):
    /// accepted with link and merkle proofs only, counting the minimum work
    /// ([`ChainParams::header_work`]).
    NotCheckable,
    /// Header misses its PoW target but the chain allows proof-of-stake blocks here:
    /// decided by [`check_block_work`] once the block is in hand.
    NeedsBlock,
}

/// Check a header at `height` against its parent: link, checkpoint, difficulty step and work.
pub fn check_header(
    params: &ChainParams,
    h: &Header,
    parent: &Header,
    height: u32,
) -> Result<PowCheck, HeaderError> {
    if h.prev != params.block_id(parent) {
        return Err(HeaderError::BadLink);
    }
    if let Some(cp) = params.checkpoint_at(height) {
        if params.block_id(h) != cp {
            return Err(HeaderError::Checkpoint);
        }
    }
    let t = target_from_bits(h.bits).ok_or(HeaderError::BadBits)?;
    if t == U256::ZERO {
        return Err(HeaderError::BadBits);
    }
    check_auxpow_rules(params, h, height)?;
    if let Some(br) = params.block_rules.filter(|b| b.enforced) {
        let (got, want) = (rule_version(params, h.version), (br.min_version)(height));
        if got < want {
            return Err(HeaderError::BadVersion { got, want });
        }
        if let Some(Err(why)) = br.version_rule.map(|f| f(height, h.version)) {
            return Err(HeaderError::VersionRule(why));
        }
    }
    let algo = params.pow.algo(h.version, height).ok_or(HeaderError::UnknownAlgo)?;
    if params.max_easier && too_easy(params, h.bits, parent.bits) {
        return Err(HeaderError::TooEasy);
    }
    if params.format.has_auxpow(h) {
        return Ok(PowCheck::AuxPow);
    }
    let Some(algo) = algo else { return Ok(PowCheck::NotCheckable) };
    let stake_possible = matches!(params.pow, PowRule::PowThenStake { .. });
    match try_pow_hash(algo, &h.encode()) {
        Some(ph) if meets_target(&ph, h.bits) => Ok(PowCheck::Verified),
        // Blackcoin-style chains mix PoS blocks in before the last PoW height, and a
        // header alone cannot say which it is.
        Some(_) if stake_possible => Ok(PowCheck::NeedsBlock),
        Some(_) => Err(HeaderError::BadPow),
        None => Ok(PowCheck::NotCheckable),
    }
}

/// The parent proof of work an AuxPoW header at `height` must carry: the chain's own work
/// algorithm there (merge mining shares the parent's work, so the parent is hashed the same
/// way: Scrypt for the Litecoin-mined chains). None where the chain has no work algorithm to
/// check at that height (proof of stake) or several (DigiByte, which has no AuxPoW).
pub fn auxpow_parent_algo(params: &ChainParams, h: &Header, height: u32) -> Option<PowAlgo> {
    match params.pow {
        PowRule::Single(a) => Some(a),
        PowRule::PowThenStake { .. } => params.pow.algo(h.version, height).flatten(),
        PowRule::DigiByte => None,
    }
}

/// An AuxPoW header's proof: the merged-mining proof commits to the header (`id`, its block id)
/// under the chain's id, and its parent's work (hashed with [`auxpow_parent_algo`]) meets the
/// header's own target. Every place that takes an AuxPoW header checks it here.
pub fn check_auxpow_proof(params: &ChainParams, h: &Header, id: Hash256, a: &crate::auxpow::AuxPow, height: u32) -> Result<(), String> {
    // Core checks the proof under the block's own chain id (CheckAuxPowProofOfWork passes
    // block.GetChainId()). Where the chain id isn't enforced (fStrictChainId false, e.g. Dogecoin
    // testnet) a block may carry another id: Dogecoin testnet 7,856,101 is merge-mined under id 1,
    // and its proof's index is the one for id 1, not 98.
    let chain_id = if params.auxpow_strict_chain_id { params.auxpow_chain_id.unwrap_or(h.chain_id()) } else { h.chain_id() };
    a.check(id, chain_id, params.auxpow_strict_chain_id).map_err(|x| x.to_string())?;
    let algo = auxpow_parent_algo(params, h, height).ok_or("AuxPoW on a chain without a single work algorithm here")?;
    let ph = try_pow_hash(algo, &a.parent.encode()).ok_or("AuxPoW parent: its work algorithm isn't implemented")?;
    if !meets_target(&ph, h.bits) {
        return Err("AuxPoW parent misses target".into());
    }
    Ok(())
}

/// The merged-mining proof a block's copy carries, on a chain whose block rules count its bytes: the block's id doesn't
/// cover it, so a copy may come with another than the header had. One that fails is a damaged copy, not a block that
/// breaks the rules.
pub fn check_copy_auxpow(params: &ChainParams, b: &crate::block::Block, height: u32) -> Result<(), String> {
    match &b.auxpow {
        Some(a) if params.block_rules.is_some_and(|r| r.enforced) => {
            // A coinbase's witness is one 32-byte value; the proof doesn't cover it, so more is something added to the copy.
            let added = |i: &crate::tx::TxIn| i.witness.len() > 1 || i.witness.iter().any(|w| w.len() != 32);
            if a.coinbase.inputs.iter().any(added) {
                return Err("its merged-mining proof carries bytes that are no part of it".into());
            }
            check_auxpow_proof(params, &b.header, b.hash(), a, height)
        }
        _ => Ok(()),
    }
}

/// Settle a [`PowCheck::NeedsBlock`] header with its block: a proof-of-stake block (second
/// transaction is a coinstake) passes as not checkable; anything else must meet its PoW.
pub fn check_block_work(params: &ChainParams, b: &crate::block::Block, height: u32)
    -> Result<PowCheck, HeaderError>
{
    if b.is_proof_of_stake() {
        return Ok(PowCheck::NotCheckable);
    }
    let algo = params.pow.algo(b.header.version, height).ok_or(HeaderError::UnknownAlgo)?;
    match algo.and_then(|a| try_pow_hash(a, &b.header.encode())) {
        Some(ph) if meets_target(&ph, b.header.bits) => Ok(PowCheck::Verified),
        Some(_) => Err(HeaderError::BadPow),
        None => Ok(PowCheck::NotCheckable),
    }
}

/// The median time of the last [`MEDIAN_TIME_SPAN`] blocks under a header at `height` (`below`, parent first).
/// None when they aren't all there (min(11, height) of them).
pub fn median_time_below(height: u32, below: &[Header]) -> Option<u32> {
    let need = MEDIAN_TIME_SPAN.min(height as usize);
    if need == 0 || below.len() < need {
        return None;
    }
    let mut times: Vec<u32> = below[..need].iter().map(|x| x.time).collect();
    times.sort_unstable();
    Some(times[need / 2])
}

/// The rules that look past the parent, or at the clock: the header's time must be after the
/// median of the last [`MEDIAN_TIME_SPAN`] blocks' times and at most [`MAX_FUTURE_BLOCK_TIME`]
/// ahead of `now` (unix seconds), and from `digishield_from` its bits must be exactly the next
/// difficulty. `below` is the chain under the header, parent first; a rule whose blocks aren't
/// all there is skipped (the median needs min(11, height) of them, the difficulty two).
pub fn check_context(params: &ChainParams, h: &Header, height: u32, below: &[Header], now: u64) -> Result<(), HeaderError> {
    if median_time_below(height, below).is_some_and(|t| h.time <= t) {
        return Err(HeaderError::TimeTooOld);
    }
    // Two hours; 12 minutes under Bitcoin Cash's faster blocks (crate::fastblocks::Schedule::max_time: chipnet).
    let latest = match crate::fastblocks::schedule(params.key) {
        s if s.active_at(height) => s.max_time(height, median_time_below(height, below).map(u64::from), now),
        _ => now + MAX_FUTURE_BLOCK_TIME as u64,
    };
    if h.time as u64 > latest {
        return Err(HeaderError::TimeTooNew);
    }
    if let (Some(from), [parent, grandparent, ..]) = (params.digishield_from, below) {
        if height >= from {
            let want = crate::pepecoin::next_bits(params, height.saturating_sub(1), parent.bits, parent.time, Some(grandparent.time), h.time);
            if h.bits != want {
                return Err(HeaderError::BadDifficulty);
            }
        }
    }
    Ok(())
}

/// The absolute ASERT rule ([`ChainParams::asert`]) for a header at `height` on `parent`: its bits
/// must be exactly the target counted from `anchor`, the anchor block on the header's own branch.
/// Without the anchor (a borrowed chain followed from above it) the bits are not compared: a good
/// block is never refused for it. Whoever holds the whole branch must pass the anchor.
pub fn check_asert(params: &ChainParams, h: &Header, height: u32, parent: &Header, anchor: Option<Anchor>) -> Result<(), HeaderError> {
    // Bitcoin Cash's faster blocks (crate::fastblocks, CHIP-2025-03), where a network has them on: the schedule in ticks.
    let sched = Some(crate::fastblocks::schedule(params.key)).filter(|s| s.last_slow.is_some());
    match (params.asert.filter(|r| height >= r.from), anchor) {
        // A testnet's min-difficulty block (Bitcoin Cash Node GetNextASERTWorkRequired): more than two spacings after its
        // parent (two of the block's own intervals under faster blocks), a block takes powLimit.
        (Some(rule), Some(_)) if params.min_difficulty_blocks
            && i64::from(h.time) > i64::from(parent.time) + sched.map_or(2 * rule.spacing, |s| s.min_difficulty_gap(height)) => {
            if h.bits == params.pow_limit_bits { Ok(()) } else { Err(HeaderError::BadDifficulty) }
        }
        (Some(rule), Some(a)) if h.bits != match sched {
            Some(s) => rule.next_bits_ticks(params.pow_limit_bits, a, height, parent.time, &s),
            None => rule.next_bits(params.pow_limit_bits, a, height, parent.time),
        } => Err(HeaderError::BadDifficulty),
        _ => Ok(()),
    }
}

/// Pepecoin's coin rules (Pepecoin Core 4fb5a0cd9: GetPepecoinBlockSubsidy with
/// fSimplifiedRewards, nCoinbaseMaturity 30 then 240 from Digishield, MAX_MONEY 10 billion).
pub const PEPECOIN_VALUE_RULES: ValueRules = ValueRules {
    max_money: crate::pepecoin::MAX_MONEY,
    subsidy: |h, _| crate::pepecoin::subsidy(h),
    maturity: crate::pepecoin::maturity,
    pegout_maturity: 0,
    coinbase_rule: None,
    stake_reward: None,
    enforced: true,
};

/// Pepecoin's block rules (Pepecoin Core 4fb5a0cd9): P2SH always; DERSIG, CHECKLOCKTIMEVERIFY,
/// BIP34 and block version 4 from 1,000 (BIP66Height = BIP65Height = BIP34Height); CSV and SegWit
/// never active; 1 MB and 20,000 sigops (MAX_BLOCK_SIGOPS_COST 80,000 / 4).
pub const PEPECOIN_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| SCRIPT_P2SH | if h >= 1000 { SCRIPT_DERSIG | SCRIPT_CHECKLOCKTIMEVERIFY } else { 0 },
    bip34_height: 1000,
    min_version: |h| if h >= 1000 { 4 } else { 0 },
    max_block_size: 1_000_000,
    max_block_weight: 4_000_000,
    max_sigops: 20_000,
    sighash_prefix: no_sighash_prefix,
    version_rule: None,
    scripts: true,
    enforced: true,
};

/// Pepecoin regtest: BIP66 at 1,251, BIP65 at 1,351, BIP34 never.
pub const PEPECOIN_REGTEST_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| SCRIPT_P2SH | if h >= 1251 { SCRIPT_DERSIG } else { 0 } | if h >= 1351 { SCRIPT_CHECKLOCKTIMEVERIFY } else { 0 },
    bip34_height: 100_000_000,
    min_version: |h| if h >= 1351 { 4 } else if h >= 1251 { 3 } else { 0 },
    max_block_size: 1_000_000,
    max_block_weight: 4_000_000,
    max_sigops: 20_000,
    sighash_prefix: no_sighash_prefix,
    version_rule: None,
    scripts: true,
    enforced: true,
};

/// Dogecoin's coin rules (Dogecoin Core 1.14: GetDogecoinBlockSubsidy, random before Digishield at
/// 145,000; maturity 30, then 240; MAX_MONEY 10 billion).
pub const DOGECOIN_VALUE_RULES: ValueRules = ValueRules {
    max_money: crate::dogecoin::MAX_MONEY,
    subsidy: crate::dogecoin::subsidy,
    maturity: crate::dogecoin::maturity,
    // Not yet: until the MiniPC's replay of Dogecoin's whole history finds no block breaking them.
    pegout_maturity: 0,
    coinbase_rule: None,
    stake_reward: None,
    enforced: false,
};

/// Dogecoin's block rules (Dogecoin Core 1.14): P2SH since launch; DERSIG, BIP34 and version 3
/// from 1,034,383 (BIP66Height = BIP34Height); CHECKLOCKTIMEVERIFY and version 4 from 3,464,751;
/// CSV's window closed (2017) before it could signal and SegWit never activates; 1 MB, 20,000 sigops.
pub const DOGECOIN_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| SCRIPT_P2SH | if h >= 1_034_383 { SCRIPT_DERSIG } else { 0 } | if h >= 3_464_751 { SCRIPT_CHECKLOCKTIMEVERIFY } else { 0 },
    bip34_height: 1_034_383,
    min_version: |h| if h >= 3_464_751 { 4 } else if h >= 1_034_383 { 3 } else { 0 },
    max_block_size: 1_000_000,
    max_block_weight: 4_000_000,
    max_sigops: 20_000,
    // Not yet: until the MiniPC's replay of Dogecoin's whole history finds no block breaking them.
    sighash_prefix: no_sighash_prefix,
    version_rule: None,
    scripts: true,
    enforced: false,
};

/// Bitcoin testnet4's block rules (Bitcoin Core 29 CTestNet4Params, BIP94): BIP34, BIP65, BIP66, CSV and SegWit from
/// block 1, Taproot always active; 1 MB base size, 4M weight. BIP94's timewarp rule (a period's first block no more than
/// 600 s before the last) is not checked here yet.
pub const BITCOIN_TEST4_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| {
        if h >= 1 {
            SCRIPT_P2SH | SCRIPT_DERSIG | SCRIPT_CHECKLOCKTIMEVERIFY | SCRIPT_CHECKSEQUENCEVERIFY | SCRIPT_WITNESS | SCRIPT_NULLDUMMY | SCRIPT_TAPROOT
        } else {
            0
        }
    },
    bip34_height: 1,
    min_version: |h| if h >= 1 { 4 } else { 0 },
    ..BITCOIN_BLOCK_RULES
};

/// Dogecoin testnet's block rules (Dogecoin Core 1.14 CTestNetParams): P2SH since launch; DERSIG, BIP34 and version 3
/// from 708,658 (BIP66Height = BIP34Height); CHECKLOCKTIMEVERIFY and version 4 from 1,854,705; 1 MB, 20,000 sigops.
pub const DOGECOIN_TEST_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| SCRIPT_P2SH | if h >= 708_658 { SCRIPT_DERSIG } else { 0 } | if h >= 1_854_705 { SCRIPT_CHECKLOCKTIMEVERIFY } else { 0 },
    bip34_height: 708_658,
    min_version: |h| if h >= 1_854_705 { 4 } else if h >= 708_658 { 3 } else { 0 },
    max_block_size: 1_000_000,
    max_block_weight: 4_000_000,
    max_sigops: 20_000,
    // Not yet: until a replay of the testnet's whole history finds no block breaking them.
    sighash_prefix: no_sighash_prefix,
    version_rule: None,
    scripts: true,
    enforced: false,
};

/// Flopcoin (Flopcoin Core 2.0, on Dogecoin's code): random rewards before Digishield at 145,
/// maturity 30 then 240; P2SH since launch, BIP34 from 100, DERSIG and version 3 from 101,
/// CHECKLOCKTIMEVERIFY and version 4 from V3ForkHeight 111,000; CSV's window closed before launch.
pub const FLOPCOIN_VALUE_RULES: ValueRules = ValueRules {
    max_money: crate::dogecoin::MAX_MONEY,
    subsidy: |h, prev| crate::dogecoin::subsidy_from(h, prev, 145, 100_000),
    maturity: |h| if h < 145 { 30 } else { 240 },
    // Not yet: until a replay of its whole history finds no block breaking them.
    pegout_maturity: 0,
    coinbase_rule: None,
    stake_reward: None,
    enforced: false,
};
pub const FLOPCOIN_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| SCRIPT_P2SH | if h >= 101 { SCRIPT_DERSIG } else { 0 } | if h >= 111_000 { SCRIPT_CHECKLOCKTIMEVERIFY } else { 0 },
    bip34_height: 100,
    min_version: |h| if h >= 111_000 { 4 } else if h >= 101 { 3 } else { 0 },
    max_block_size: 1_000_000,
    max_block_weight: 4_000_000,
    max_sigops: 20_000,
    sighash_prefix: no_sighash_prefix,
    version_rule: None,
    scripts: true,
    enforced: false,
};

/// Shibacoin (Shibacoin Core 1.2.1, on Dogecoin's code): the fixed schedule from block 0
/// (fSimplifiedRewards always), maturity 30 then 240 from Digishield at 1,000; P2SH since launch,
/// BIP34, DERSIG, CHECKLOCKTIMEVERIFY and version 4 from 1,000.
pub const SHIBACOIN_VALUE_RULES: ValueRules = ValueRules {
    max_money: crate::dogecoin::MAX_MONEY,
    subsidy: |h, prev| crate::dogecoin::subsidy_from(h, prev, 0, 100_000),
    maturity: |h| if h < 1000 { 30 } else { 240 },
    pegout_maturity: 0,
    coinbase_rule: None,
    stake_reward: None,
    enforced: false,
};
pub const SHIBACOIN_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| SCRIPT_P2SH | if h >= 1000 { SCRIPT_DERSIG | SCRIPT_CHECKLOCKTIMEVERIFY } else { 0 },
    bip34_height: 1000,
    min_version: |h| if h >= 1000 { 4 } else { 0 },
    max_block_size: 1_000_000,
    max_block_weight: 4_000_000,
    max_sigops: 20_000,
    sighash_prefix: no_sighash_prefix,
    version_rule: None,
    scripts: true,
    enforced: false,
};

/// Luckycoin (Luckycoin Core 5.0.1): see luckycoin.rs; MAX_MONEY 20 million, maturity 70; P2SH
/// since launch, BIP34, DERSIG, CHECKLOCKTIMEVERIFY and version 4 from 95,551; CSV and SegWit off;
/// signatures hash CHAIN_ID first from 276,500. Enforced: the whole history (1,179,864 blocks,
/// every script) replays with none broken.
pub const LUCKYCOIN_VALUE_RULES: ValueRules = ValueRules {
    max_money: crate::luckycoin::MAX_MONEY,
    subsidy: crate::luckycoin::subsidy,
    maturity: crate::luckycoin::maturity,
    pegout_maturity: 0,
    coinbase_rule: None,
    stake_reward: None,
    enforced: true,
};
pub const LUCKYCOIN_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| SCRIPT_P2SH | if h >= 95_551 { SCRIPT_DERSIG | SCRIPT_CHECKLOCKTIMEVERIFY } else { 0 },
    bip34_height: 95_551,
    min_version: |h| if h >= 95_551 { 4 } else { 0 },
    max_block_size: 1_000_000,
    max_block_weight: 4_000_000,
    max_sigops: 20_000,
    sighash_prefix: crate::luckycoin::sighash_prefix,
    version_rule: None,
    scripts: true,
    enforced: true,
};

/// Bitcoin Core (chainparams.cpp, validation.cpp): 50 BTC halving every 210,000 blocks, MAX_MONEY
/// 21 million, maturity 100. Rules by the heights they activated at: P2SH 173,805 (the first
/// block from BIP16's switch time), BIP34 227,931, DERSIG 363,725, CHECKLOCKTIMEVERIFY 388,381,
/// CSV 419,328, SegWit 481,824, Taproot 709,632. Core today applies P2SH, SegWit and Taproot
/// scripts from genesis (but for two exception blocks under those heights); history passes
/// either way, and the witness commitment rules start at SegWit's height in Core too. Versions:
/// at least 2, 3, 4 from BIP34, DERSIG, CHECKLOCKTIMEVERIFY (no version-bits floor, unlike
/// Litecoin's). Not checked: BIP30's duplicate-transaction rule (only two historical blocks).
pub const BITCOIN_VALUE_RULES: ValueRules = ValueRules {
    max_money: 21_000_000 * crate::bitcoin::COIN,
    subsidy: |h, _| crate::bitcoin::subsidy(h, 50 * crate::bitcoin::COIN, 210_000),
    maturity: |_| 100,
    pegout_maturity: 0,
    coinbase_rule: None,
    stake_reward: None,
    enforced: false,
};
pub const BITCOIN_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| {
        let mut f = 0;
        if h >= 173_805 { f |= SCRIPT_P2SH }
        if h >= 363_725 { f |= SCRIPT_DERSIG }
        if h >= 388_381 { f |= SCRIPT_CHECKLOCKTIMEVERIFY }
        if h >= 419_328 { f |= SCRIPT_CHECKSEQUENCEVERIFY }
        if h >= 481_824 { f |= SCRIPT_WITNESS | SCRIPT_NULLDUMMY }
        if h >= 709_632 { f |= SCRIPT_TAPROOT }
        f
    },
    bip34_height: 227_931,
    min_version: |h| match h {
        388_381.. => 4,
        363_725.. => 3,
        227_931.. => 2,
        _ => 0,
    },
    max_block_size: 1_000_000,
    max_block_weight: 4_000_000,
    max_sigops: 20_000,
    sighash_prefix: no_sighash_prefix,
    version_rule: None,
    scripts: true,
    enforced: false,
};

/// Bitcoin Cash's coin rules (Bitcoin Cash Node): Bitcoin's (50 BCH halving every 210,000, maturity 100, 21 million).
pub const BITCOIN_CASH_VALUE_RULES: ValueRules = ValueRules { subsidy: |h, _| crate::fastblocks::MAIN.subsidy(h), ..BITCOIN_VALUE_RULES };
/// Testnet4's and chipnet's: the same, each by its own faster-block schedule (off: Bitcoin's subsidy; chipnet's is on).
pub const BITCOIN_CASH_TEST4_VALUE_RULES: ValueRules = ValueRules { subsidy: |h, _| crate::fastblocks::TEST4.subsidy(h), ..BITCOIN_VALUE_RULES };
pub const BITCOIN_CASH_CHIP_VALUE_RULES: ValueRules = ValueRules { subsidy: |h, _| crate::fastblocks::CHIP.subsidy(h), ..BITCOIN_VALUE_RULES };

/// Bitcoin Cash's block rules (Bitcoin Cash Node 4d080a730): Bitcoin's history up to the split (P2SH, DERSIG,
/// CHECKLOCKTIMEVERIFY, CSV, BIP34 and the version floor at Bitcoin's heights), never SegWit. Its scripts (FORKID
/// signatures, Schnorr, CashTokens, its re-enabled and newer opcodes) are run by arcade-bchvm, not libbitcoinconsensus,
/// with Bitcoin Cash Node's own flags by height (arcade_bchvm::flags; `script_flags` here only says which of Bitcoin's
/// rules are on). Blocks up to 32,000,000 bytes: the mainnet floor of ABLA, its block size limit since May 2024. On a
/// cash chain the block size is checked against ABLA's limit instead (crate::abla, from each block's stored state), so
/// `max_block_size` is only its floor. Bitcoin Cash has no sigop limit of Bitcoin's kind (SigChecks, run with
/// the scripts), so none here. Its own rules without scripts (CTOR's order, transaction sizes and versions,
/// CashTokens) are in crate::bch, checked with these. Watched, not enforced, until a replay of the whole chain finds
/// no block breaking them.
pub const BITCOIN_CASH_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| (BITCOIN_BLOCK_RULES.script_flags)(h) & !(SCRIPT_WITNESS | SCRIPT_NULLDUMMY | SCRIPT_TAPROOT),
    max_block_size: 32_000_000,
    // No weight without SegWit (and none that would cap ABLA's sizes).
    max_block_weight: usize::MAX,
    max_sigops: u32::MAX,
    scripts: true,
    enforced: false,
    ..BITCOIN_BLOCK_RULES
};

/// Bitcoin Cash testnet4's block rules (CTestNet4Params): P2SH from 1, BIP34 2, CHECKLOCKTIMEVERIFY 3, DERSIG 4,
/// CSV 5; 2,000,000-byte blocks, fixed (its ABLA is fixed-size).
pub const BITCOIN_CASH_TEST4_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| {
        let mut f = 0;
        if h >= 1 { f |= SCRIPT_P2SH }
        if h >= 3 { f |= SCRIPT_CHECKLOCKTIMEVERIFY }
        if h >= 4 { f |= SCRIPT_DERSIG }
        if h >= 5 { f |= SCRIPT_CHECKSEQUENCEVERIFY }
        f
    },
    bip34_height: 2,
    min_version: |h| match h {
        3.. => 4,
        2 => 2,
        _ => 0,
    },
    max_block_size: 2_000_000,
    ..BITCOIN_CASH_BLOCK_RULES
};

/// Chipnet's block rules (CChipNetParams): testnet4's heights; 2,000,000 bytes is the floor of its ABLA, which grows.
pub const BITCOIN_CASH_CHIP_BLOCK_RULES: BlockRules = BlockRules { ..BITCOIN_CASH_TEST4_BLOCK_RULES };

/// WojakCore 1.21.4.0 (github.com/WojakCoinProj/wojakcore, Bitcoin Core 0.21): 100 WJK halving
/// every 210,000, maturity 20, MAX_MONEY 21 million (per value; the supply is larger), a
/// development fund in blocks 180,001 to 1,500,000. P2SH at every height and nothing else: no
/// DERSIG, CHECKLOCKTIMEVERIFY, CSV or SegWit ever; BIP34 and version 2 from block 1.
pub const WOJAKCOIN_VALUE_RULES: ValueRules = ValueRules {
    max_money: 21_000_000 * crate::altcoins::COIN,
    subsidy: |h, _| crate::altcoins::wojakcoin_subsidy(h),
    maturity: |_| 20,
    pegout_maturity: 0,
    coinbase_rule: Some(crate::altcoins::wojakcoin_coinbase),
    stake_reward: None,
    enforced: false,
};
pub const WOJAKCOIN_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |_| SCRIPT_P2SH,
    bip34_height: 0,
    min_version: |_| 2,
    version_rule: None,
    scripts: true,
    ..BITCOIN_BLOCK_RULES
};

/// Bellscoin, Bells Core 3.0.0 (github.com/Nintondo/bellscoinV3, Bitcoin Core 26): rewards drawn
/// by height (altcoins.rs), maturity 30, MAX_MONEY 500 million. BIP34, DERSIG,
/// CHECKLOCKTIMEVERIFY and CSV from 40,240; SegWit (and NULLDUMMY) from 144,000. Core 26 runs P2SH,
/// SegWit and Taproot scripts from genesis; here P2SH from genesis and Taproot with SegWit
/// (nothing earlier can spend a witness program). No version floor; its own version rule after
/// 144,000.
pub const BELLSCOIN_VALUE_RULES: ValueRules = ValueRules {
    max_money: 500_000_000 * crate::altcoins::COIN,
    subsidy: |h, _| crate::altcoins::bellscoin_subsidy(h),
    maturity: |_| 30,
    pegout_maturity: 0,
    coinbase_rule: None,
    stake_reward: None,
    enforced: false,
};
pub const BELLSCOIN_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| {
        let mut f = SCRIPT_P2SH;
        if h >= 40_240 { f |= SCRIPT_DERSIG | SCRIPT_CHECKLOCKTIMEVERIFY | SCRIPT_CHECKSEQUENCEVERIFY }
        if h >= 144_000 { f |= SCRIPT_WITNESS | SCRIPT_NULLDUMMY | SCRIPT_TAPROOT }
        f
    },
    bip34_height: 40_240,
    min_version: |_| 0,
    version_rule: Some(crate::altcoins::bellscoin_version),
    scripts: true,
    ..BITCOIN_BLOCK_RULES
};

/// Junkcoin Core 4.0.3.1 (github.com/Junkcoin-Foundation/junkcoin-core, Litecoin 0.21.4): a reward
/// table with draws by height, a 20% development fund in 365,001 to 3,547,800, maturity 70, MWEB
/// peg-outs 6, MAX_MONEY 54 million. BIP34, DERSIG, CHECKLOCKTIMEVERIFY from 8,460; CSV and SegWit
/// 1,145,000; Taproot 1,155,000; MWEB 1,165,000; coinbase scripts up to 110 bytes. Not run here:
/// the opcodes it re-enables from 1,155,000 (OP_CAT, OP_MUL and the rest), which
/// libbitcoinconsensus doesn't have: a script using one fails the check here.
pub const JUNKCOIN_VALUE_RULES: ValueRules = ValueRules {
    max_money: 54_000_000 * crate::altcoins::COIN,
    subsidy: |h, _| crate::altcoins::junkcoin_subsidy(h),
    maturity: |_| 70,
    pegout_maturity: 6,
    coinbase_rule: Some(crate::altcoins::junkcoin_coinbase),
    stake_reward: None,
    enforced: false,
};
pub const JUNKCOIN_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| {
        let mut f = SCRIPT_P2SH;
        if h >= 8_460 { f |= SCRIPT_DERSIG | SCRIPT_CHECKLOCKTIMEVERIFY }
        if h >= 1_145_000 { f |= SCRIPT_CHECKSEQUENCEVERIFY | SCRIPT_WITNESS | SCRIPT_NULLDUMMY }
        if h >= 1_155_000 { f |= SCRIPT_TAPROOT }
        f
    },
    bip34_height: 8_460,
    min_version: |_| 0,
    version_rule: Some(crate::altcoins::junkcoin_version),
    scripts: true,
    ..BITCOIN_BLOCK_RULES
};

/// DigiByte Core 9.26.6 (github.com/DigiByte-Core/digibyte, Bitcoin Core 26.2): the reward eras of
/// altcoins.rs, maturity 8 for coins made below 145,000 then 100, MAX_MONEY 21 billion. BIP34,
/// DERSIG, CHECKLOCKTIMEVERIFY, CSV, SegWit and version 4 from 4,394,880; Taproot from 21,168,000
/// (Core 26 runs P2SH/SegWit/Taproot scripts from genesis; history passes either way); from
/// 23,808,000 only the algorithms still mined. Not checked: DigiDollar (live from 23,869,440: its
/// oracle bundles, mint/redeem rules and tapscript opcodes, which stay OP_SUCCESS here).
pub const DIGIBYTE_VALUE_RULES: ValueRules = ValueRules {
    max_money: 21_000_000_000 * crate::altcoins::COIN,
    subsidy: |h, _| crate::altcoins::digibyte_subsidy(h, &crate::altcoins::DGB_MAIN),
    maturity: |h| if h < 145_000 { 8 } else { 100 },
    pegout_maturity: 0,
    coinbase_rule: None,
    stake_reward: None,
    enforced: false,
};
pub const DIGIBYTE_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| {
        let mut f = SCRIPT_P2SH;
        if h >= 4_394_880 { f |= SCRIPT_DERSIG | SCRIPT_CHECKLOCKTIMEVERIFY | SCRIPT_CHECKSEQUENCEVERIFY | SCRIPT_WITNESS | SCRIPT_NULLDUMMY }
        if h >= 21_168_000 { f |= SCRIPT_TAPROOT }
        f
    },
    bip34_height: 4_394_880,
    min_version: |h| if h >= 4_394_880 { 4 } else { 0 },
    version_rule: Some(crate::altcoins::digibyte_version),
    scripts: true,
    ..BITCOIN_BLOCK_RULES
};
/// DigiByte testnet: the same rules with its compressed eras; every soft fork from block 1
/// (SegWit and Taproot from genesis); no algorithm rule here.
pub const DIGIBYTE_TEST_VALUE_RULES: ValueRules = ValueRules {
    subsidy: |h, _| crate::altcoins::digibyte_subsidy(h, &crate::altcoins::DGB_TEST),
    ..DIGIBYTE_VALUE_RULES
};
pub const DIGIBYTE_TEST_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |_| SCRIPT_P2SH | SCRIPT_DERSIG | SCRIPT_CHECKLOCKTIMEVERIFY | SCRIPT_CHECKSEQUENCEVERIFY | SCRIPT_WITNESS | SCRIPT_NULLDUMMY | SCRIPT_TAPROOT,
    bip34_height: 1,
    min_version: |_| 4,
    version_rule: None,
    ..DIGIBYTE_BLOCK_RULES
};

/// Kotia 1.0.0 (github.com/eleonoraandrea/kotiacash, Blackcoin 2.13): proof of work pays 100,000
/// KOT in block 1 then 100; proof of stake 20 plus the block's fees to the staker; MAX_MONEY
/// i64::MAX; version 7 (whole nVersion) and BIP34 from block 1. Not checked: scripts (its
/// transactions carry a time, which its signatures hash), transaction times, the stake kernel
/// and the block signature.
pub const KOTIA_VALUE_RULES: ValueRules = ValueRules {
    max_money: i64::MAX as u64,
    subsidy: |h, _| crate::altcoins::kotia_pow_subsidy(h),
    maturity: |_| 20,
    pegout_maturity: 0,
    coinbase_rule: None,
    stake_reward: Some(|_| 20 * crate::altcoins::COIN),
    enforced: false,
};
pub const KOTIA_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |_| 0,
    bip34_height: 1,
    min_version: |_| 7,
    max_block_weight: 4_000_000,
    version_rule: None,
    scripts: false,
    ..BITCOIN_BLOCK_RULES
};

/// Litecoin Core 0.21 (chainparams.cpp, validation.cpp GetBlockScriptFlags and
/// ContextualCheckBlockHeader): 50 LTC halving every 840,000 blocks, MAX_MONEY 84 million,
/// maturity 100, MWEB peg-outs 6. Mainnet: P2SH from 218,579, BIP34 710,000, DERSIG 811,879,
/// CHECKLOCKTIMEVERIFY 918,684, CSV and SegWit 1,201,536 (with them versions from 0x20000000);
/// Taproot and MWEB are BIP9 deployments, active from 2,257,920 and 2,265,984 (counted from
/// the real headers' signals, examples/bip9scan).
pub const LITECOIN_VALUE_RULES: ValueRules = ValueRules {
    max_money: 84_000_000 * crate::bitcoin::COIN,
    subsidy: |h, _| crate::bitcoin::subsidy(h, 50 * crate::bitcoin::COIN, 840_000),
    maturity: |_| 100,
    pegout_maturity: 6,
    coinbase_rule: None,
    stake_reward: None,
    enforced: false,
};
pub const LITECOIN_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| {
        let mut f = 0;
        if h >= 218_579 { f |= SCRIPT_P2SH }
        if h >= 811_879 { f |= SCRIPT_DERSIG }
        if h >= 918_684 { f |= SCRIPT_CHECKLOCKTIMEVERIFY }
        if h >= 1_201_536 { f |= SCRIPT_CHECKSEQUENCEVERIFY | SCRIPT_WITNESS | SCRIPT_NULLDUMMY }
        if h >= 2_257_920 { f |= SCRIPT_TAPROOT }
        f
    },
    bip34_height: 710_000,
    min_version: |h| match h {
        1_201_536.. => 0x2000_0000,
        918_684.. => 4,
        811_879.. => 3,
        710_000.. => 2,
        _ => 0,
    },
    max_block_size: 1_000_000,
    max_block_weight: 4_000_000,
    max_sigops: 20_000,
    sighash_prefix: no_sighash_prefix,
    version_rule: None,
    scripts: true,
    enforced: false,
};
/// Litecoin testnet 4: P2SH always, BIP34, DERSIG and CHECKLOCKTIMEVERIFY from 76, CSV and
/// SegWit from 6,048; Taproot from 2,241,792 and MWEB from 2,215,584 (bip9scan).
pub const LITECOIN_TEST_BLOCK_RULES: BlockRules = BlockRules {
    script_flags: |h| {
        let mut f = SCRIPT_P2SH;
        if h >= 76 { f |= SCRIPT_DERSIG | SCRIPT_CHECKLOCKTIMEVERIFY }
        if h >= 6_048 { f |= SCRIPT_CHECKSEQUENCEVERIFY | SCRIPT_WITNESS | SCRIPT_NULLDUMMY }
        if h >= 2_241_792 { f |= SCRIPT_TAPROOT }
        f
    },
    bip34_height: 76,
    min_version: |h| match h {
        6_048.. => 0x2000_0000,
        76.. => 4,
        _ => 0,
    },
    ..LITECOIN_BLOCK_RULES
};

/// Pepecoin regtest: halving every 150 blocks, maturity 60.
pub const PEPECOIN_REGTEST_VALUE_RULES: ValueRules = ValueRules {
    max_money: crate::pepecoin::MAX_MONEY,
    subsidy: |h, _| crate::pepecoin::subsidy_every(h, 150),
    maturity: |_| 60,
    pegout_maturity: 0,
    coinbase_rule: None,
    stake_reward: None,
    enforced: true,
};

pub static PEPECOIN_TEST: ChainParams = ChainParams {
    key: "peptest",
    net: "test",
    chain_no: 1,
    name: "Pepecoin testnet",
    magic: [0xfe, 0xc1, 0xdb, 0xcc],
    p2p_port: 44874,
    genesis: "f9f4ea4ae7f6ea4c55040ede2019ba0a53e262f46ec9bce3dcda2cb11f96fc52",
    genesis_header: "0100000000000000000000000000000000000000000000000000000000000000000000001265bca4002feac94c0c06971f12aa8b2c82fb3e93244690d5cb399aa51b2ad2dc1daf65f0ff0f1e940d0000",
    format: Format::AUXPOW,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: true,
    // examples/checkbits: the rule gives the bits of every testnet block from 2 to 1,561,558.
    digishield_from: Some(2),
    asert: None,
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    // Pepecoin Core chainparams.cpp: auxpowConsensus from 42,000; testnet fStrictChainId false.
    auxpow_rules: Some(AuxpowRules { start: 42000, strict_chain_id: false }),
    value_rules: Some(PEPECOIN_VALUE_RULES),
    block_rules: Some(PEPECOIN_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 0x71,
    p2sh_version: 0xc4,
    wif_version: 0xf1,
    bip44_coin_type: 1,
    slip44_coin_type: 1,
    protocol_version: 70016,
    dns_seeds: &["seeds-testnet.pepecoin.org", "seeds-testnet.pepeblocks.com"],
    fixed_peers: &[
        "3.216.226.159:44874",
        "34.198.62.248:44874",
        "195.201.39.118:44874",
        "52.55.155.188:44874",
        "135.181.168.83:44874",
        "207.244.232.43:44874",
        "147.124.204.26:44874",
    ],
    checkpoints: &[
        (0, "f9f4ea4ae7f6ea4c55040ede2019ba0a53e262f46ec9bce3dcda2cb11f96fc52"),
        (42001, "1b111a1eb8cb3e35d0aa6b89a06245574a78ce65996e5f2932f0df17027a5cd1"),
        (1_500_000, "283de0ba36bdb5ff9902a8a11119097f8546104f63efc9dade795e95cb4c242b"),
    ],
    coinbase_maturity: 240,
    coinbase_script_max: 100,
    index_start: 1_496_133,
    // Pepecoin Core chainparams.cpp (pepecoinppc/pepecoin master 4fb5a0cd) testnet nMinimumChainWork (block 87,222).
    min_chain_work: "00000000000000000000000000000000000000000000000000004813725c089e",
    // Block 1,570,000 (checked 2026-11-22): our node 2 arcade and the pepecoind testnet nodes on
    // node 2 and node 3, and testnet.pepeblocks.com.
    init_checkpoint: Some((1_570_000, "74eb44737b57df19897887edac529fc1611d1cf794aa2e62468f51b5daa42522")),
};

pub static PEPECOIN_MAIN: ChainParams = ChainParams {
    key: "pep",
    net: "main",
    chain_no: 2,
    name: "Pepecoin",
    magic: [0xc0, 0xa0, 0xf0, 0xe0],
    p2p_port: 33874,
    genesis: "37981c0c48b8d48965376c8a42ece9a0838daadb93ff975cb091f57f8c2a5faa",
    genesis_header: "",
    format: Format::AUXPOW,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: false,
    // Same rule as the testnet. examples/rpcheaders against a Pepecoin Core node: the rule
    // gives the bits of every mainnet header from 1 to 1,288,000.
    digishield_from: Some(2),
    asert: None,
    auxpow_chain_id: Some(0x3f),
    auxpow_strict_chain_id: true,
    // Pepecoin Core chainparams.cpp: auxpowConsensus from 42,000; mainnet fStrictChainId true (chain id 63).
    auxpow_rules: Some(AuxpowRules { start: 42000, strict_chain_id: true }),
    value_rules: Some(PEPECOIN_VALUE_RULES),
    block_rules: Some(PEPECOIN_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 56,
    p2sh_version: 22,
    wif_version: 0x9e,
    bip44_coin_type: 3,
    slip44_coin_type: 3434,
    protocol_version: 70016,
    // From Pepecoin Core (pepecoinppc/pepecoin master, chainparams.cpp and chainparamsseeds.h)
    // and the nodes Strawberry's pepecoind was connected to on 2026-11-09. No user-agent rule:
    // Pepecoin Core only sanitizes subver (live nodes say /pepetoshi:1.1.0/).
    dns_seeds: &["seeds.pepecoin.org", "seeds.pepeblocks.com"],
    fixed_peers: &[
        "168.119.88.177:33874",
        "213.197.35.243:33874",
        "93.198.179.79:33874",
        "3.216.226.159:33874",
        "207.244.232.43:33874",
        "128.140.5.29:33874",
        "144.76.222.140:33874",
        "213.181.115.153:33874",
        "64.227.69.247:33874",
        "3.73.126.174:33874",
    ],
    checkpoints: &[
        (1_208_000, "77348329cbd64c5c62f663a644177d4740e9a2e8d38de923319d6e2beb39d54f"),
        (1_280_000, "5de45799be38cb26f73876f645f7c4db1f062b897b55186885e0a2a83d15b7df"),
    ],
    coinbase_maturity: 240,
    coinbase_script_max: 100,
    index_start: 1_208_000,
    // Pepecoin Core chainparams.cpp (pepecoinppc/pepecoin master 4fb5a0cd) nMinimumChainWork (block 327,239).
    min_chain_work: "0000000000000000000000000000000000000000000000fbc373728599248648",
    // Block 1,300,000 (checked 2026-11-22): our pepecoind nodes on node 2 and node 3, and two
    // explorers (pepeblocks.com, pepeplorer.com).
    init_checkpoint: Some((1_300_000, "369eabb46bdb2ee0ed241c5313c675f7f0501e05ff90b6ec039dde18b23c69c2")),
};

pub static DIGIBYTE_MAIN: ChainParams = ChainParams {
    key: "dgb",
    net: "dgb",
    chain_no: 3,
    name: "DigiByte",
    magic: [0xfa, 0xc3, 0xb6, 0xda],
    p2p_port: 12024,
    genesis: "7497ea1b465eb39f1c8f507bc877078fe016d6fcb6dfad3a64c98dcc6e1e8496",
    genesis_header: "010000000000000000000000000000000000000000000000000000000000000000000000ad0f7d7518fc1e90ed28bd0e444ccd8e24d94688355705ed2142006b49d9dd726a62d052f0ff0f1e24592500",
    format: Format::BITCOIN,
    pow: PowRule::DigiByte,
    max_easier: false,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(DIGIBYTE_VALUE_RULES),
    block_rules: Some(DIGIBYTE_BLOCK_RULES),
    bech32_hrp: Some("dgb"),
    p2pkh_version: 30,
    p2sh_version: 63,
    wif_version: 128,
    bip44_coin_type: 3,
    slip44_coin_type: 20,
    protocol_version: 70019,
    dns_seeds: &[
        "seed.digibyte.io",
        "seed.diginode.tools",
        "seed.digibyte.link",
        "seed.aroundtheblock.app",
        "seed.tuyul.cc",
    ],
    fixed_peers: &[],
    checkpoints: &[
        (24_450_000, "6354bf0c6d0b308c00b20b9e70e3555041439f94288fe05b7277b30cd4c59b2a"),
        (24_530_000, "00000000000000069e962e840f14abf41a4fbaaeebd01d9b7815c01635b33409"),
    ],
    coinbase_maturity: 100,
    coinbase_script_max: 100,
    index_start: 24_450_000,
    min_chain_work: "",
    // Block 24,500,000 (checked 2026-11-29): the ARCADE network's DigiByte block, and two explorers
    // (chainz.cryptoid.info, digiexplorer.info).
    init_checkpoint: Some((24_500_000, "2a73146e6f0557518534c09a76d21be144fb1aa27db51c91eed20bd1ddeefb51")),
};

/// DigiByte testnet26 ("DigiDollar Reset"): DigiDollar active from height 600.
pub static DIGIBYTE_TEST: ChainParams = ChainParams {
    key: "dgbtest",
    net: "dgbtest",
    chain_no: 4,
    name: "DigiByte testnet26",
    magic: [0xfe, 0xc6, 0xb9, 0xe7],
    p2p_port: 12033,
    genesis: "0c9af936f28f7bd0e90c8f6235399063a026ed267bb53da398313b5d7aa55d82",
    genesis_header: "",
    format: Format::BITCOIN,
    pow: PowRule::DigiByte,
    max_easier: false,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: true,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(DIGIBYTE_TEST_VALUE_RULES),
    block_rules: Some(DIGIBYTE_TEST_BLOCK_RULES),
    bech32_hrp: Some("dgbt"),
    p2pkh_version: 126,
    p2sh_version: 140,
    wif_version: 254,
    bip44_coin_type: 1,
    slip44_coin_type: 1,
    protocol_version: 70019,
    dns_seeds: &[
        "testnetseed.digibyte.io",
        "testnetseed.digibyte.link",
        "testnetseed.digibyte.services",
    ],
    fixed_peers: &[],
    checkpoints: &[],
    coinbase_maturity: 100,
    coinbase_script_max: 100,
    index_start: 595_000,
    min_chain_work: "",
    init_checkpoint: None,
};

/// Kotia: Blackcoin-style PoS on Bitcoin 0.14. Scrypt PoW to block 1,000,000, then PoS.
pub static KOTIA_MAIN: ChainParams = ChainParams {
    key: "kot",
    net: "kot",
    chain_no: 5,
    name: "Kotia",
    magic: [0x3d, 0xb5, 0x80, 0x00],
    p2p_port: 46174,
    genesis: "000008e4586479cd9dc5832b262414a60f152381e371cf7940ffe9f5aa4b80a0",
    genesis_header: "01000000000000000000000000000000000000000000000000000000000000000000000013154d160a2cca0221b412d99a34545d9ab4c457c81b8d1c1ca526be311c70f0c0af8261ffff0f1e030f0000",
    format: Format::POS_TIMED,
    // Mined blocks again from 2027-01-01 00:01 UTC (Kotia 2.0.27, chainparams.cpp
    // nScryptReactivationTime). The last mined blocks before the pause: 999,999 (bits 1c044523)
    // and 999,997 (checked on the chain, 2026-12-29).
    pow: PowRule::PowThenStake {
        algo: PowAlgo::Scrypt,
        last_pow_height: 1_000_000,
        pow_again: Some(PowAgain { mtp: 1_798_761_660, last_mined: (0x1c04_4523, 1_717_185_620), mined_before_time: 1_717_185_555 }),
    },
    max_easier: false,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(KOTIA_VALUE_RULES),
    block_rules: Some(KOTIA_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 46,
    p2sh_version: 45,
    wif_version: 173,
    bip44_coin_type: 3,
    // Kotia wallets derive at m/44'/10'/0'/0/0 (Martin 2026-12-25); 3 here until v0.1.246 (keys::tells_scheme).
    slip44_coin_type: 10,
    protocol_version: 70013,
    // Kotia Core v2.4 (eleonoraandrea/kotiacash) lists node1, node2 and secondnode.kotia.cash;
    // node2 resolves to Cloudflare proxy addresses that carry no P2P, and node1 and secondnode
    // are the same single node. So also the nodes that served a whole V1.0 sync from block 0
    // on 2026-11-09 (one of them an arcade's).
    dns_seeds: &["node1.kotia.cash", "secondnode.kotia.cash"],
    fixed_peers: &["94.156.144.178:46174", "156.67.28.112:46174", "[2a02:c207:2367:7616::1]:46174"],
    checkpoints: &[],
    coinbase_maturity: 20,
    coinbase_script_max: 100,
    index_start: 1_530_000,
    min_chain_work: "",
    init_checkpoint: None,
};

/// Flopcoin: a Dogecoin 1.14 fork. AuxPoW required from 110,000 (chain id 0xA3, strict).
pub static FLOPCOIN_MAIN: ChainParams = ChainParams {
    key: "flop",
    net: "flop",
    chain_no: 6,
    name: "Flopcoin",
    magic: [0xfa, 0xbf, 0xb5, 0xda], // since the v2.0.0.0 fork at 125,000 (was c0c0c0c0)
    p2p_port: 32552,
    genesis: "1f1037762db00882d3353b8d9dcfd52fc93cbc2d694c62f1ecd6a209cf9d30d0",
    genesis_header: "0100000000000000000000000000000000000000000000000000000000000000000000006159e26e6bcfbb78b4308944c811ef090579427d0fc0a3788a70e241974546d677e15167f0ff0f1e089b0000",
    format: Format::AUXPOW,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: Some(0xa3),
    auxpow_strict_chain_id: true,
    // Flopcoin Core chainparams.cpp: auxpowConsensus from AUXPOWHeight 110,000; fStrictChainId true (chain id 163).
    auxpow_rules: Some(AuxpowRules { start: 110000, strict_chain_id: true }),
    value_rules: Some(FLOPCOIN_VALUE_RULES),
    block_rules: Some(FLOPCOIN_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 35,
    p2sh_version: 22,
    wif_version: 158,
    bip44_coin_type: 3,
    slip44_coin_type: 3,
    protocol_version: 70016,
    dns_seeds: &["seed.flopcoin.net", "seed2.flopcoin.net"],
    fixed_peers: &["216.45.61.204:32552", "204.12.227.26:32552", "23.95.140.13:32552"],
    checkpoints: &[],
    coinbase_maturity: 240,
    coinbase_script_max: 100,
    index_start: 914_000,
    // Flopcoin Core chainparams.cpp (Flopcoin/Flopcoin master 6d9df5b3) nMinimumChainWork (block 111,006).
    min_chain_work: "0000000000000000000000000000000000000000000000002cc6be9a704f58da",
    // Block 930,000 (checked 2026-11-22): our flopcoind node on node 3, and explorer.flopcoin.net.
    init_checkpoint: Some((930_000, "a6b8d3d3ca292012cea9982dac3735d4df78c935f21ba559a95d095c9bb64440")),
};

/// Litecoin: scrypt, SegWit, Taproot, MWEB (extension block after the HogEx tx).
pub static LITECOIN_MAIN: ChainParams = ChainParams {
    key: "ltc",
    net: "ltc",
    chain_no: 7,
    name: "Litecoin",
    magic: [0xfb, 0xc0, 0xb6, 0xdb],
    p2p_port: 9333,
    genesis: "12a765e31ffd4059bada1e25190f6e98c99d9714d334efa41a195a7e7e04bfe2",
    genesis_header: "010000000000000000000000000000000000000000000000000000000000000000000000d9ced4ed1130f7b7faad9be25323ffafa33232a17c3edf6cfd97bee6bafbdd97b9aa8e4ef0ff0f1ecd513f7c",
    format: Format::LITECOIN,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(LITECOIN_VALUE_RULES),
    block_rules: Some(LITECOIN_BLOCK_RULES),
    bech32_hrp: Some("ltc"),
    p2pkh_version: 48,
    p2sh_version: 50, // legacy 5 ("3...") also decodes
    wif_version: 176,
    bip44_coin_type: 3,
    slip44_coin_type: 2,
    protocol_version: 70017,
    dns_seeds: &["seed-a.litecoin.loshan.co.uk", "dnsseed.thrasher.io", "dnsseed.ltcpool.org", "dnsseed.koin-project.com"],
    fixed_peers: &[],
    checkpoints: &[
        (3_000_000, "ed232cbb31d5b922042e309b15a53168e437ff66467322435080f51d6fdd45fd"),
    ],
    coinbase_maturity: 100,
    coinbase_script_max: 100,
    index_start: 3_197_300,
    min_chain_work: "",
    // Block 3,200,000 (checked 2026-11-29): litecoind on node 2, litecoinspace.org, and the ARCADE
    // network's Litecoin block.
    init_checkpoint: Some((3_200_000, "b2c2ff3b394e816b66a919381307493de8fc8ab0b2ee45f22047f936480e46eb")),
};

pub static LITECOIN_TEST: ChainParams = ChainParams {
    key: "ltctest",
    net: "ltctest",
    chain_no: 8,
    name: "Litecoin testnet4",
    magic: [0xfd, 0xd2, 0xc8, 0xf1],
    p2p_port: 19335,
    genesis: "4966625a4b2851d9fdee139e56211a0d88575f59ed816ff5e6a63deb4e3e29a0",
    genesis_header: "010000000000000000000000000000000000000000000000000000000000000000000000d9ced4ed1130f7b7faad9be25323ffafa33232a17c3edf6cfd97bee6bafbdd97f60ba158f0ff0f1ee1790400",
    format: Format::LITECOIN,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: true,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(LITECOIN_VALUE_RULES),
    block_rules: Some(LITECOIN_TEST_BLOCK_RULES),
    bech32_hrp: Some("tltc"),
    p2pkh_version: 111,
    p2sh_version: 58, // legacy 196 ("2...") also decodes
    wif_version: 239,
    bip44_coin_type: 1,
    slip44_coin_type: 1,
    protocol_version: 70017,
    dns_seeds: &["seed-b.litecoin.loshan.co.uk", "dnsseed-testnet.thrasher.io"],
    fixed_peers: &[],
    checkpoints: &[
        (3_200_000, "86169ba8283d09ffde76c21880fe7e22ea294411016f22ca2593295712176fad"),
    ],
    coinbase_maturity: 100,
    coinbase_script_max: 100,
    index_start: 4_926_300,
    min_chain_work: "",
    // Block 5,000,000 (checked 2026-11-29): the block files of litecoind testnet on node 2, and
    // litecoinspace.org/testnet.
    init_checkpoint: Some((5_000_000, "cc07c92362a12de7231c13903ac26c7d95048e2657bb643659bb91f497729298")),
};

/// Dogecoin: scrypt, merge-mined (AuxPoW chain id 0x62) from 371,337.
pub static DOGECOIN_MAIN: ChainParams = ChainParams {
    key: "doge",
    net: "doge",
    chain_no: 9,
    name: "Dogecoin",
    magic: [0xc0, 0xc0, 0xc0, 0xc0],
    p2p_port: 22556,
    genesis: "1a91e3dace36e2be3bf030a65679fe821aa1d6ef92e7c9902eb318182c355691",
    genesis_header: "",
    format: Format::AUXPOW,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: false,
    // Digishield (the same next_bits) from block 145,001 (Dogecoin Core: parent height
    // 145,000); before that a different retarget. Not yet compared with the real headers:
    // Some(145_001) once examples/rpcheaders has walked from there clean.
    digishield_from: None,
    asert: None,
    auxpow_chain_id: Some(0x62),
    auxpow_strict_chain_id: true,
    // Dogecoin Core chainparams.cpp: auxpowConsensus from 371,337; fStrictChainId true (chain id 98).
    auxpow_rules: Some(AuxpowRules { start: 371337, strict_chain_id: true }),
    value_rules: Some(DOGECOIN_VALUE_RULES),
    block_rules: Some(DOGECOIN_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 30,
    p2sh_version: 22,
    wif_version: 158,
    bip44_coin_type: 3,
    slip44_coin_type: 3,
    protocol_version: 70015,
    dns_seeds: &["seed.multidoge.org", "seed2.multidoge.org"],
    // Live Dogecoin Core 1.14.x nodes (2026-11-07), as Core ships chainparamsseeds.h.
    fixed_peers: &[
        "88.98.198.90:22556", "64.31.61.150:22556", "162.222.203.151:22556", "91.134.83.248:22556",
        "74.139.78.63:22556", "217.115.120.70:22556", "144.76.234.216:22556", "80.211.154.104:22556",
        "13.228.138.193:22556", "135.181.56.49:22556", "47.241.177.51:22556",
    ],
    checkpoints: &[
        (6_400_000, "d9248a55b06dfa46841ae7fdff2d918c5c1d1434eaa60ba9cca27455903dd393"),
    ],
    coinbase_maturity: 240,
    coinbase_script_max: 100,
    index_start: 6_415_000,
    // Dogecoin Core chainparams.cpp (master e7c95815; 1.14-maint the same) nMinimumChainWork (block 5,050,000).
    min_chain_work: "000000000000000000000000000000000000000000000e993d2aa86cf246a49b",
    // Block 4,800,000 (checked 2026-11-22): our node 2 arcade's Dogecoin headers, and two explorers
    // (blockchair.com, blockcypher.com).
    init_checkpoint: Some((4_800_000, "a1e58e27594bbc04f9c021c9f73771852260fce5e09e86071d34c74a8a116d01")),
};

/// Dogecoin testnet (Dogecoin Core 1.14.9 chainparams.cpp, CTestNetParams). Its eras: a 4-hour retarget with
/// min-difficulty blocks to 144,999; Digishield from 145,000; Digishield with the min-difficulty rule (a block more than
/// two minutes after its parent may be at powLimit) from 157,500; AuxPoW (chain id 98, not strict) from 158,100. The
/// min-difficulty rule is why the chain is so long: about 68.1 million blocks on 2026-12-08, by its peers' version
/// messages, and why a CPU can mine it. Coin rules are mainnet's (the same eras and halvings in Core).
pub static DOGECOIN_TEST: ChainParams = ChainParams {
    key: "dogetest",
    net: "dogetest",
    chain_no: 16,
    name: "Dogecoin testnet",
    magic: [0xfc, 0xc1, 0xb7, 0xdc],
    p2p_port: 44556,
    genesis: "bb0a78264637406b6360aad926284d544d7049f45189db5664f3c4d07350559e",
    // CreateGenesisBlock(1391503289, 997879, 0x1e0ffff0, 1, 88 * COIN): merkle root 5b2a3f53…; hashes to `genesis`.
    genesis_header: "010000000000000000000000000000000000000000000000000000000000000000000000696ad20e2dd4365c7459b4a4a5af743d5e92c6da3229e6532cd605f6533f2a5bb9a7f052f0ff0f1ef7390f00",
    format: Format::AUXPOW,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: true,
    // The Digishield rule (with the testnet min-difficulty step) holds from 157,500, but it isn't set until it has been
    // compared with every real header there (examples/checkbits), as on mainnet: only the MAX_EASIER step is checked.
    digishield_from: None,
    asert: None,
    auxpow_chain_id: Some(0x62),
    auxpow_strict_chain_id: false,
    // Dogecoin Core testnet: auxpowConsensus from 158,100; fStrictChainId false.
    auxpow_rules: Some(AuxpowRules { start: 158_100, strict_chain_id: false }),
    value_rules: Some(DOGECOIN_VALUE_RULES),
    block_rules: Some(DOGECOIN_TEST_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 113,
    p2sh_version: 196,
    wif_version: 241,
    bip44_coin_type: 1,
    slip44_coin_type: 1,
    protocol_version: 70015,
    dns_seeds: &["testseed.jrn.me.uk"],
    // Dogecoin Core 1.14.9 testnet nodes that answered on 2026-12-08 (from testseed.jrn.me.uk).
    fixed_peers: &[
        "107.6.112.101:44556", "107.6.94.219:44556", "135.181.168.83:44556", "185.232.70.226:44556",
        "209.126.12.41:44556", "34.219.210.202:44556",
    ],
    // Dogecoin Core 1.14.9 checkpointData (testnet).
    checkpoints: &[
        (0, "bb0a78264637406b6360aad926284d544d7049f45189db5664f3c4d07350559e"),
        (1_000_000, "1fe4d44ea4d1edb031f52f0d7c635db8190dc871a190654c41d2450086b8ef0e"),
        (2_000_000, "d6acde73e1b42fc17f29dcc76f63946d378ae1bd4eafab44d801a25be784103c"),
        (3_976_284, "af23c3e750bb4f2ce091235f006e7e4e2af453d4c866282e7870471dcfeb4382"),
        (5_900_000, "199bea6a442310589cbb50a193a30b097c228bd5a0f21af21e4e53dd57c382d3"),
    ],
    coinbase_maturity: 240,
    coinbase_script_max: 100,
    // Indexes (inscriptions, names, launches) from here: the chain's own history is mostly empty min-difficulty blocks.
    index_start: 68_100_000,
    // Dogecoin Core 1.14.9 testnet nMinimumChainWork (block 5,900,000).
    min_chain_work: "00000000000000000000000000000000000000000000000000540f2f62ff9a26",
    // Block 5,900,000: Dogecoin Core 1.14.9's checkpoint and defaultAssumeValid, and five live testnet peers
    // (2026-12-08) whose headers after it start from it.
    init_checkpoint: Some((5_900_000, "199bea6a442310589cbb50a193a30b097c228bd5a0f21af21e4e53dd57c382d3")),
};

/// Bitcoin: sha256d, SegWit, Taproot; difficulty retargets every 2016 blocks (at most 4x).
pub static BITCOIN_MAIN: ChainParams = ChainParams {
    key: "btc",
    net: "btc",
    chain_no: 10,
    name: "Bitcoin",
    magic: [0xf9, 0xbe, 0xb4, 0xd9],
    p2p_port: 8333,
    genesis: "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f",
    genesis_header: "0100000000000000000000000000000000000000000000000000000000000000000000003ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a29ab5f49ffff001d1dac2b7c",
    format: Format::BITCOIN,
    pow: PowRule::Single(PowAlgo::Sha256d),
    max_easier: true,
    pow_limit_bits: 0x1d00ffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(BITCOIN_VALUE_RULES),
    block_rules: Some(BITCOIN_BLOCK_RULES),
    bech32_hrp: Some("bc"),
    p2pkh_version: 0,
    p2sh_version: 5,
    wif_version: 128,
    bip44_coin_type: 0,
    slip44_coin_type: 0,
    protocol_version: 70016,
    dns_seeds: &[
        "seed.bitcoin.sipa.be", "dnsseed.bluematt.me", "seed.bitcoin.jonasschnelli.ch", "seed.btc.petertodd.net",
        "seed.bitcoin.sprovoost.nl", "dnsseed.emzy.de", "seed.bitcoin.wiz.biz",
    ],
    fixed_peers: &[],
    checkpoints: &[],
    coinbase_maturity: 100,
    coinbase_script_max: 100,
    index_start: 970_000,
    // Bitcoin Core 22.0's nMinimumChainWork: the total work up to block 691,719 (mid-2021,
    // over 200,000 blocks under today's tip). Deliberately old: it only has to be far more work
    // than anyone could make up, and an old value never holds back a real install.
    min_chain_work: "00000000000000000000000000000000000000001fa4663bbbe19f82de910280",
    // Block 691,719: the block min_chain_work above ends at (Core 22.0's nMinimumChainWork and
    // defaultAssumeValid; hash checked against two block explorers). No header fork may start
    // under it, so a made-up branch can't spread over the low-difficulty years. Scripts are still
    // checked everywhere (assume_valid).
    init_checkpoint: Some((691_719, "00000000000000000008a89e854d57e5667df88f1cdef6fde2fbca1de5b639ad")),
};

/// Bitcoin testnet4 (BIP94; Bitcoin Core 28+ `-testnet4`): sha256d, min-difficulty blocks after 20 minutes. About 166,000
/// blocks (2026-12-08), far smaller than the old testnet3.
pub static BITCOIN_TEST: ChainParams = ChainParams {
    key: "btctest",
    net: "btctest",
    chain_no: 17,
    name: "Bitcoin testnet4",
    magic: [0x1c, 0x16, 0x3f, 0x28],
    p2p_port: 48333,
    genesis: "00000000da84f2bafbbc53dee25a72ae507ff4914b867c565be350b0da8bf043",
    genesis_header: "0100000000000000000000000000000000000000000000000000000000000000000000004e7b2b9128fe0291db0693af2ae418b767e657cd407e80cb1434221eaea7a07a046f3566ffff001dbb0c7817",
    format: Format::BITCOIN,
    pow: PowRule::Single(PowAlgo::Sha256d),
    max_easier: true,
    pow_limit_bits: 0x1d00ffff,
    min_difficulty_blocks: true,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(BITCOIN_VALUE_RULES),
    block_rules: Some(BITCOIN_TEST4_BLOCK_RULES),
    bech32_hrp: Some("tb"),
    p2pkh_version: 111,
    p2sh_version: 196,
    wif_version: 239,
    bip44_coin_type: 1,
    slip44_coin_type: 1,
    protocol_version: 70016,
    dns_seeds: &["seed.testnet4.bitcoin.sprovoost.nl", "seed.testnet4.wiz.biz"],
    fixed_peers: &[],
    // Block 100,000 and 160,000: the same from three testnet4 peers (headers synced from genesis, links and proof of
    // work checked) and mempool.space/testnet4, 2026-12-08.
    checkpoints: &[
        (100_000, "0000000000524911745ab6eee9348bca9843c2c2b1b27eada246e3dc2f80b6b1"),
        (160_000, "00000000000000008a2afdde1a0989dda3244912eaf994be05c952685e6bf5fd"),
    ],
    coinbase_maturity: 100,
    coinbase_script_max: 100,
    index_start: 160_000,
    // Bitcoin Core 29's nMinimumChainWork for testnet4 (the work up to its defaultAssumeValid, block 72,600).
    min_chain_work: "0000000000000000000000000000000000000000000001d6dce8651b6094e4c1",
    init_checkpoint: Some((160_000, "00000000000000008a2afdde1a0989dda3244912eaf994be05c952685e6bf5fd")),
};

/// Wojakcoin: a Bitcoin Core 0.21 fork with sha256d, 120 s blocks, no AuxPoW and no active
/// SegWit. Difficulty: 3-block retarget below 1,000, then a 24-block averaging window
/// (pow.cpp GetNextWorkRequiredV2) that can ease far more than 4x per block, so the easier-than-
/// parent limit is off (proof of work is still checked against each header's bits). From 271,000
/// (WojakCore 1.21.4.0) absolute ASERT with a 3-hour half-life, whose bits are checked exactly.
pub static WOJAKCOIN_MAIN: ChainParams = ChainParams {
    key: "wjk",
    net: "wjk",
    chain_no: 11,
    name: "Wojakcoin",
    magic: [0x6f, 0x8d, 0xa5, 0x79],
    p2p_port: 20759,
    genesis: "000000004536a4f8fa9d88f0001ca9f9825f8d9fd3ba6383a2f030c0427bf085",
    genesis_header: "0100000000000000000000000000000000000000000000000000000000000000000000001a798b6eef464db807d1aac4beb08a463cdd8863b202523cbfa0523225b8942d2a808259ffff001d0b87a14a",
    format: Format::BITCOIN,
    pow: PowRule::Single(PowAlgo::Sha256d),
    max_easier: false,
    pow_limit_bits: 0x1d00ffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: Some(Asert { from: 271_000, spacing: 120, half_life: 3 * 60 * 60 }),
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(WOJAKCOIN_VALUE_RULES),
    block_rules: Some(WOJAKCOIN_BLOCK_RULES),
    bech32_hrp: Some("wj"),
    p2pkh_version: 73,
    p2sh_version: 5,
    wif_version: 201,
    // The existing arcades derive every mainnet add-on on coin type 3.
    bip44_coin_type: 3,
    slip44_coin_type: 20760,
    protocol_version: 70016,
    dns_seeds: &["wojak-seed.s3na.xyz"],
    fixed_peers: &[
        "207.244.232.43:20759", "103.133.25.201:20759", "159.223.90.59:20759", "31.58.58.167:20759",
        "51.15.16.47:20759", "85.215.252.249:20759", "157.173.198.7:20759", "185.9.254.151:20759", "192.99.169.83:20759",
    ],
    checkpoints: &[
        (500, "000000000000000e9e48539d842e3bc080a8e9821335665883957cb47903a87f"),
        (600, "0000000000000010394cccce3cfd3379c10a2b27a360c52890cbbd02f1a27110"),
        // From WojakCore 1.21.4.0, each the same on explorer.wojakcoin.cash and
        // explorer.wojakcoin2017.xyz (2026-12-27). 268,000 is also its defaultAssumeValid.
        (100_000, "0000000000000027a13109a1701440b5701a8ca12740ed005b91841b4394d995"),
        (180_000, "0000000000000026ac4d12936bd0277b1cb54bd3d455e0f10cf6c33e4f7dfdd1"),
        (210_000, "000000000000000a23c431f3b50c48791ae70589bff9dae47591da24adbe5964"),
        (250_000, "0000000000000036eb4cb826b48ee3c2fc2b6febf38289f6220498c6fb6f203f"),
        (268_000, "000000000000003d09e8f7a592b08364a911049ae87b131361dab410a65a09b3"),
    ],
    coinbase_maturity: 20,
    coinbase_script_max: 100,
    index_start: 228_000,
    // WojakCore 1.21.4.0's nMinimumChainWork: the work up to block 268,000, the same summed here from the
    // network's headers (2026-12-27).
    min_chain_work: "0000000000000000000000000000000000000000000013a9248ecfd0af671e1c",
    // Block 240,000 (checked 2026-11-29): the ARCADE network's Wojakcoin block, and the explorers
    // explorer.wojakcoin.cash and explorer.wojakcoin2017.xyz.
    init_checkpoint: Some((240_000, "0000000000000042128b183fa385bde9207574ce87dba038dd1026c54fd3f53c")),
};

/// Shibacoin (SHIC): a Scrypt chain built from Dogecoin Core like Pepecoin, merge-mined with AuxPoW from block
/// 24,000 (chain id 74, strict). From Shibacoin Core 1.2.1 (github.com/shibacoinppc/shibacoin master,
/// chainparams.cpp, chainparamsseeds.h, version.h), 2026-11-11; the genesis header below hashes to its genesis.
pub static SHIBACOIN_MAIN: ChainParams = ChainParams {
    key: "shic",
    net: "shic",
    chain_no: 12,
    name: "Shibacoin",
    magic: [0xb0, 0xc0, 0xe0, 0xf0],
    p2p_port: 33864,
    genesis: "ff271edcc83f7d71e7a4e4b0a43b386a188e1470a28671cdbdc47e900118ac7f",
    genesis_header: "010000000000000000000000000000000000000000000000000000000000000000000000450f8ab5cade1c53c2ef36d655076fd0a114378cc54678073b966dff820459e40c845f67f0ff0f1ef9890100",
    format: Format::AUXPOW,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: Some(0x4a),
    auxpow_strict_chain_id: true,
    // Shibacoin Core chainparams.cpp: auxpowConsensus from 24,000; fStrictChainId true (chain id 74).
    auxpow_rules: Some(AuxpowRules { start: 24000, strict_chain_id: true }),
    value_rules: Some(SHIBACOIN_VALUE_RULES),
    block_rules: Some(SHIBACOIN_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 63,
    p2sh_version: 22,
    wif_version: 158,
    bip44_coin_type: 3,
    slip44_coin_type: 4474,
    protocol_version: 70016,
    dns_seeds: &["seeds.shibacoinshic.org", "seednodes.shibacoinshic.org"],
    fixed_peers: &[
        // Answering 2026-11-11 (the ThinkPad's check; the earlier list's 45.x/64.x/108.x/149.x
        // hosts were gone): what seeds.shibacoinshic.org and seednodes.shibacoinshic.org gave.
        "109.123.245.37:33864",
        "161.97.106.45:33864",
        "173.249.4.210:33864",
        "157.173.201.78:33864",
    ],
    checkpoints: &[
        (0, "ff271edcc83f7d71e7a4e4b0a43b386a188e1470a28671cdbdc47e900118ac7f"),
        (100, "4c5ad0c33d31bdbdb6f353231bfd95916ff380c648e6c3ff0a07513a34f7965b"),
        (1000, "1678b9c5af79d2d42264ba6ca6a0c94cd748ee0172b616b912aac0b62b7565ed"),
        (20000, "2035d66dd969aa8ba3342e45dc949f032ddd5cca934a4d5f9c209958bcf455c6"),
        (24000, "c771781bb5c79f53d17fcf4f541289e154cae38e4e4f4419ef1fa4c4c8be1d0e"),
        (25800, "91e9d5d9c4ac1f236c1baf5f62fc8a96cfc0e844ae4739516ea53e0d6bb78f46"),
    ],
    coinbase_maturity: 240,
    coinbase_script_max: 100,
    index_start: 0,
    min_chain_work: "",
    // Block 950,000 (checked 2026-11-29): the ARCADE network's Shibacoin block, and the explorer
    // explorer.shibacoinshic.org.
    init_checkpoint: Some((950_000, "e4f85fb78051db0c0e7288b275e77862f20cfa2f525d69a7fc97e44bacfedecd")),
};

/// Bellscoin (BEL), Bells 3: Scrypt, AuxPoW (chain id 16, strict) and SegWit both from block 144,000, bech32 "bel".
/// From Bells Core (github.com/Nintondo/bellscoinV3 master, src/kernel/chainparams.cpp, chainparamsseeds.h,
/// node/protocol_version.h, consensus/consensus.h), 2026-11-11; the genesis header below hashes to its genesis.
/// It kept Dogecoin's magic (c0c0c0c0); its port and genesis tell the two apart.
pub static BELLSCOIN_MAIN: ChainParams = ChainParams {
    key: "bel",
    net: "bel",
    chain_no: 13,
    name: "Bellscoin",
    magic: [0xc0, 0xc0, 0xc0, 0xc0],
    p2p_port: 19919,
    genesis: "e5be24df57c43a82d15c2f06bda961296948f8f8eb48501bed1efb929afe0698",
    genesis_header: "010000000000000000000000000000000000000000000000000000000000000000000000696ad20e2dd4365c7459b4a4a5af743d5e92c6da3229e6532cd605f6533f2a5b1aae7652f0ff0f1ec1ad0000",
    format: Format::AUXPOW_SEGWIT,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: Some(16),
    auxpow_strict_chain_id: true,
    auxpow_rules: None,
    value_rules: Some(BELLSCOIN_VALUE_RULES),
    block_rules: Some(BELLSCOIN_BLOCK_RULES),
    bech32_hrp: Some("bel"),
    p2pkh_version: 25,
    p2sh_version: 30,
    wif_version: 153,
    bip44_coin_type: 3,
    slip44_coin_type: 762,
    protocol_version: 70016,
    dns_seeds: &["bdnsseeder.quark.blue"],
    fixed_peers: &[
        "65.21.180.169:19919",
        "5.161.184.103:19919",
        "23.162.56.39:19919",
        "135.181.31.54:19919",
        "162.55.243.23:19919",
        "3.66.245.44:19919",
    ],
    checkpoints: &[
        (0, "e5be24df57c43a82d15c2f06bda961296948f8f8eb48501bed1efb929afe0698"),
        (1000, "35668ee4f0fc1334849813c8a8e583814e9b22bfe5dc5a2bd2ded2b3aeec6643"),
        (10000, "2c05ea6918e28ca2d216c6518940c8782c09bebfe705d792155465662e275351"),
        (20000, "e705ee3c0097e6466155f8eea44a813f4f3e0774f1336ab20da1e7076dcc36d9"),
        (30000, "22b2474f45c8d29f31e9caeb6bcccc68f583e2d40afb782e10ad19b63ff47f84"),
        (40000, "50c259c50c5c2ab235f2ceb45da49f7c046f0411667c00d81cb8165f2b843ea1"),
    ],
    coinbase_maturity: 30,
    // The original arcade's Bellscoin floor (config.py BEL_MAINNET_FLOOR).
    coinbase_script_max: 100,
    index_start: 1_289_000,
    min_chain_work: "",
    init_checkpoint: None,
};

/// Luckycoin (LKY), Luckycoin Core 5.0.1 on Dogecoin 1.14's code: Scrypt, Digishield from 69,360, AuxPoW chain id 0x2013
/// (strict) from block 176,000, no SegWit. From github.com/LuckycoinFoundation/Luckycoin master (chainparams.cpp,
/// version.h), 2026-11-11; the genesis header below hashes to its genesis. It kept Litecoin's magic (fbc0b6db);
/// its port and genesis tell them apart. 5.0.1 refuses 4.0.x nodes: protocol 70015.
pub static LUCKYCOIN_MAIN: ChainParams = ChainParams {
    key: "lky",
    net: "lky",
    chain_no: 14,
    name: "Luckycoin",
    magic: [0xfb, 0xc0, 0xb6, 0xdb],
    p2p_port: 9917,
    genesis: "9b7bce58999062b63bfb18586813c42491fa32f4591d8d3043cb4fa9e551541b",
    genesis_header: "010000000000000000000000000000000000000000000000000000000000000000000000f9abf8b1949a6a5c2362247fe78164d0041613381d3eab3e1e6e5638d0ef806f10559c51f0ff0f1e3841ac00",
    format: Format::AUXPOW,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: Some(0x2013),
    auxpow_strict_chain_id: true,
    // Luckycoin Core chainparams.cpp: auxpowConsensus from 176,000; fStrictChainId true (chain id 0x2013).
    auxpow_rules: Some(AuxpowRules { start: 176000, strict_chain_id: true }),
    value_rules: Some(LUCKYCOIN_VALUE_RULES),
    block_rules: Some(LUCKYCOIN_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 47,
    p2sh_version: 5,
    wif_version: 175,
    bip44_coin_type: 3,
    slip44_coin_type: 790,
    protocol_version: 70015,
    dns_seeds: &["mainnet.luckycoinfoundation.org"],
    fixed_peers: &["149.102.135.48:9917", "5.161.255.153:9917", "207.180.249.242:9917", "91.99.78.148:9917"],
    checkpoints: &[
        (0, "9b7bce58999062b63bfb18586813c42491fa32f4591d8d3043cb4fa9e551541b"),
        (6452, "e502fdfb3a35ee853ccd4a68433b1f9bbe3295c7d453fbcc484d06a766971475"),
        (69240, "07d2b42e1898d59594b10f26fdc76d4f970a10b4b330237012f48eb489c8d744"),
        (172330, "8458c3eeda44dc11352edad04e0eb69ae898c69c0dded3b3903b37f5bf352555"),
        (320000, "3da52a29c4a7528d7624a4a74d659c08fbc7808cd4c217d152ba5981fc318b68"),
        (640000, "99e1d5c9283b9b70c2ff3dec80aa1b9517822c789b4dcbf2b984c395e99d487d"),
        (720000, "12b47acc054fd204faa8924a2243f1b4a1c208c717ac0c9333f581860269d8aa"),
    ],
    coinbase_maturity: 70,
    // The original arcade's Luckycoin floor (config.py LKY_MAINNET_FLOOR).
    coinbase_script_max: 100,
    index_start: 1_153_000,
    // Luckycoin Core chainparams.cpp (LuckycoinFoundation/luckycoin master 8b1fa2b5) nMinimumChainWork (block 620,035).
    min_chain_work: "000000000000000000000000000000000000000000000c6764d4993a848f6f28",
    // Block 1,180,000 (checked 2026-11-22): our luckycoind node on node 2, and luckyscan.org.
    init_checkpoint: Some((1_180_000, "ca47eb6ef6ef050a5dbb122ef434afd800cfae15c1f535f9cd720dfc483e0f65")),
};

/// Junkcoin (JKC), Junkcoin Core 4.0.3.1 on Litecoin 0.21's code: Scrypt, AuxPoW chain id 0x2020 (strict) from block
/// 173,000, SegWit from 1,145,000, Taproot from 1,155,000, MWEB from 1,165,000. From
/// github.com/Junkcoin-Foundation/junkcoin-core master (chainparams.cpp, version.h), 2026-11-11; the genesis header
/// below hashes to its genesis. It kept Litecoin's magic (fbc0b6db), as Luckycoin did; its port and genesis tell them
/// apart. Protocol 70015 (not Litecoin's 70017).
pub static JUNKCOIN_MAIN: ChainParams = ChainParams {
    key: "jkc",
    net: "jkc",
    chain_no: 15,
    name: "Junkcoin",
    magic: [0xfb, 0xc0, 0xb6, 0xdb],
    p2p_port: 9771,
    genesis: "a2effa738145e377e08a61d76179c21703e13e48910b30a2a87f0dfe794b64c6",
    genesis_header: "010000000000000000000000000000000000000000000000000000000000000000000000c8dba1acb85826f819cbb65d83122cb96cf76be95025e11f91074327b024e13d10c78051f0ff0f1ea167af06",
    format: Format::AUXPOW_MWEB,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x1e0fffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: Some(0x2020),
    auxpow_strict_chain_id: true,
    auxpow_rules: None,
    value_rules: Some(JUNKCOIN_VALUE_RULES),
    block_rules: Some(JUNKCOIN_BLOCK_RULES),
    bech32_hrp: Some("jc"),
    p2pkh_version: 16,
    p2sh_version: 5,
    wif_version: 144,
    bip44_coin_type: 3,
    slip44_coin_type: 2013,
    protocol_version: 70015,
    dns_seeds: &["mainnet.junk-coin.com", "junk-seed.s3na.xyz", "jkc-seed.junkiewally.xyz"],
    fixed_peers: &["204.12.227.26:9771", "3.212.41.153:9771", "3.66.245.44:9771", "8.218.231.1:9771"],
    checkpoints: &[
        (0, "a2effa738145e377e08a61d76179c21703e13e48910b30a2a87f0dfe794b64c6"),
        (6452, "506562c2172d9f10e86d2b467ed3bb7b9eba40148d18d1e660c1ff692604f3fc"),
        (69240, "c34f5d113fe92f3206ef8855caf51cd6252286e3381b253bbc1237211198c22b"),
        (168312, "deea2bcecb1146ae9cd74d67b29b4d0161e9bb63beb9022ca10f3625dda6c0e6"),
        (172000, "6208026838cd18d3f401f3c5c2305105a3aafeb63164827d3e341f356cb3529a"),
        // Synced live 2026-11-11 through SegWit, Taproot and MWEB; equal to explorer.junk-coin.com.
        (1145000, "db41f2d85032d8318f5c6b19ee6917570b1dd4213110cce51aeb2fb4ceaf6154"),
        (1165000, "82ecdb2d2704b95a9d7b647a38897b366af74abc7f677374e3d82feb2caeedee"),
        (1200000, "e93c0573552bd263d6ed8419272cc6a3aa9383a90b593a026c5ff4f9355ae0b1"),
    ],
    coinbase_maturity: 70,
    // No original-arcade floor: indexes start near the tip when it was added (2026-11-11, tip 1,215,059).
    coinbase_script_max: 110,
    index_start: 1_215_000,
    min_chain_work: "",
    // Block 1,220,000 (checked 2026-11-29): the ARCADE network's Junkcoin block, and the explorers
    // explorer.junk-coin.com and jkc-explorer.dedoo.xyz.
    init_checkpoint: Some((1_220_000, "9ff745e96addd69254422adfc3950621b2e74f0d0efab1b86988eaa76086355e")),
};

/// Pepecoin regtest, for the consensus harness (tests/regtest): V1 and a real Pepecoin Core in
/// -regtest are given the same blocks and must end on the same tip. Not in [`ALL_CHAINS`]: no
/// arcade ever offers it. From Pepecoin Core chainparams.cpp (CRegTestParams, 4fb5a0cd9):
/// powLimit 0x207fffff with no retargeting, AuxPoW (chain id 63, strict) from block 20,
/// coinbase maturity 60.
pub static PEPECOIN_REGTEST: ChainParams = ChainParams {
    key: "pepregtest",
    net: "regtest",
    chain_no: 900,
    name: "Pepecoin regtest",
    magic: [0xfa, 0xbf, 0xb5, 0xda],
    p2p_port: 18444,
    genesis: "770975b0f98319520694563de107ff94fd501c0d1c16f3a405868faf36b51c28",
    // Fetched from the source and checked against `genesis`.
    genesis_header: "",
    format: Format::AUXPOW,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x207fffff,
    min_difficulty_blocks: true,
    // fPowNoRetargeting: every block keeps powLimit; not the Digishield rule.
    digishield_from: None,
    asert: None,
    auxpow_chain_id: Some(0x3f),
    auxpow_strict_chain_id: true,
    auxpow_rules: Some(AuxpowRules { start: 20, strict_chain_id: true }),
    value_rules: Some(PEPECOIN_REGTEST_VALUE_RULES),
    block_rules: Some(PEPECOIN_REGTEST_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 111,
    p2sh_version: 196,
    wif_version: 239,
    bip44_coin_type: 1,
    slip44_coin_type: 1,
    protocol_version: 70016,
    dns_seeds: &[],
    fixed_peers: &[],
    checkpoints: &[(0, "770975b0f98319520694563de107ff94fd501c0d1c16f3a405868faf36b51c28")],
    coinbase_maturity: 60,
    coinbase_script_max: 100,
    index_start: 0,
    min_chain_work: "",
    init_checkpoint: None,
};

/// Litecoin regtest, for the SegWit-era consensus harness (tests/regtest/ltcnet.py), as
/// PEPECOIN_REGTEST is for the Dogecoin-era one. Not in [`ALL_CHAINS`]. From Litecoin Core
/// chainparams.cpp (CRegTestParams, 0.21.5): powLimit 0x207fffff with no retargeting, halving
/// every 150 blocks; P2SH and SegWit from genesis, Taproot always active, CSV from 432, BIP34 500,
/// DERSIG 1,251, CHECKLOCKTIMEVERIFY 1,351. MWEB is a time-started BIP9 deployment there.
pub static LITECOIN_REGTEST: ChainParams = ChainParams {
    key: "ltcregtest",
    net: "regtest",
    chain_no: 901,
    name: "Litecoin regtest",
    magic: [0xfa, 0xbf, 0xb5, 0xda],
    p2p_port: 19444,
    genesis: "530827f38f93b43ed12af0b3ad25a288dc02ed74d6d7857862df51fc56c416f9",
    genesis_header: "010000000000000000000000000000000000000000000000000000000000000000000000d9ced4ed1130f7b7faad9be25323ffafa33232a17c3edf6cfd97bee6bafbdd97dae5494dffff7f2000000000",
    format: Format::LITECOIN,
    pow: PowRule::Single(PowAlgo::Scrypt),
    max_easier: true,
    pow_limit_bits: 0x207fffff,
    min_difficulty_blocks: true,
    digishield_from: None,
    asert: None,
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(ValueRules {
        subsidy: |h, _| crate::bitcoin::subsidy(h, 50 * crate::bitcoin::COIN, 150),
        enforced: true,
        ..LITECOIN_VALUE_RULES
    }),
    block_rules: Some(BlockRules {
        script_flags: |h| {
            let mut f = SCRIPT_P2SH | SCRIPT_WITNESS | SCRIPT_NULLDUMMY | SCRIPT_TAPROOT;
            if h >= 432 { f |= SCRIPT_CHECKSEQUENCEVERIFY }
            if h >= 1_251 { f |= SCRIPT_DERSIG }
            if h >= 1_351 { f |= SCRIPT_CHECKLOCKTIMEVERIFY }
            f
        },
        bip34_height: 500,
        min_version: |_| 0x2000_0000,
        enforced: true,
        ..LITECOIN_BLOCK_RULES
    }),
    bech32_hrp: Some("rltc"),
    p2pkh_version: 111,
    p2sh_version: 58,
    wif_version: 239,
    bip44_coin_type: 1,
    slip44_coin_type: 1,
    protocol_version: 70017,
    dns_seeds: &[],
    fixed_peers: &[],
    checkpoints: &[(0, "530827f38f93b43ed12af0b3ad25a288dc02ed74d6d7857862df51fc56c416f9")],
    coinbase_maturity: 100,
    coinbase_script_max: 100,
    index_start: 0,
    min_chain_work: "",
    init_checkpoint: None,
};

/// The regtest chains of the consensus harnesses, by key.
pub fn regtest_by_key(key: &str) -> Option<&'static ChainParams> {
    [&PEPECOIN_REGTEST, &LITECOIN_REGTEST].into_iter().find(|p| p.key == key)
}

/// Bitcoin Cash (Bitcoin Cash Node 4d080a730, 2026-12-27): Bitcoin's chain to block 478,558, its own since
/// (August 2017). sha256d; difficulty by ASERT (aserti3-2d, half life 2 days) from block 661,648, its anchor block
/// 661,647; before it the emergency and cw-144 rules, not checked here (the checkpoints hold that history).
/// Not yet here: ABLA, the script rules, fast first sync (no init_checkpoint until a block of it is taken from our own
/// mainnet sync and a second source; the init build itself spends as CTOR needs, outputs first).
pub static BITCOIN_CASH_MAIN: ChainParams = ChainParams {
    key: "bch",
    net: "bch",
    chain_no: 19,
    name: "Bitcoin Cash",
    magic: [0xe3, 0xe1, 0xf3, 0xe8],
    p2p_port: 8333,
    genesis: "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f",
    genesis_header: "0100000000000000000000000000000000000000000000000000000000000000000000003ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a29ab5f49ffff001d1dac2b7c",
    format: Format::BITCOIN_CASH,
    pow: PowRule::Single(PowAlgo::Sha256d),
    max_easier: true,
    pow_limit_bits: 0x1d00ffff,
    min_difficulty_blocks: false,
    digishield_from: None,
    asert: Some(crate::asert::Asert { from: 661_648, spacing: 600, half_life: 2 * 24 * 60 * 60 }),
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(BITCOIN_CASH_VALUE_RULES),
    block_rules: Some(BITCOIN_CASH_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 0,
    p2sh_version: 5,
    wif_version: 128,
    bip44_coin_type: 145,
    slip44_coin_type: 145,
    protocol_version: 70016,
    dns_seeds: &[
        "seed.flowee.cash", "seed-bch.bitcoinforks.org", "btccash-seeder.bitcoinunlimited.info", "seed.bchd.cash",
        "seed.bch.loping.net", "bchseed.c3-soft.com", "bch.bitjson.com",
    ],
    fixed_peers: &[],
    // Bitcoin Cash Node's checkpointData, with the block after each upgrade.
    checkpoints: &[
        (0, "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f"),
        (11_111, "0000000069e244f73d78e8fd29ba2fd2ed618bd6fa2ee92559f542fdb26e7c1d"),
        (33_333, "000000002dd5588a74784eaa7ab0507a18ad16a236e7b1ce69f00d7ddfb5d0a6"),
        (74_000, "0000000000573993a3c9e41ce34471c079dcf5f52a0e824a81e7f953b8661a20"),
        (105_000, "00000000000291ce28027faea320c8d2b054b2e0fe44a773f3eefb151d6bdc97"),
        (134_444, "00000000000005b12ffd4cd315cd34ffd4a594f430ac814c91184a0d42d2b0fe"),
        (168_000, "000000000000099e61ea72015e79632f216fe6cb33d7899acb35b75c8303b763"),
        (193_000, "000000000000059f452a5f7340de6682a977387c17010ff6e6c3bd83ca8b1317"),
        (210_000, "000000000000048b95347e83192f69cf0366076336c639f9b7228e9ba171342e"),
        (216_116, "00000000000001b4f4b433e81ee46494af945cf96014816a4e2370f11b23df4e"),
        (225_430, "00000000000001c108384350f74090433e7fcf79a606b8e797f065b130575932"),
        (250_000, "000000000000003887df1f29024b06fc2200b55f8af8f35453d7be294df2d214"),
        (279_000, "0000000000000001ae8c72a0b0c301f67e3afca10e819efa9041e458e9bd7e40"),
        (295_000, "00000000000000004d9b4ef50f0f9d686fd69db2e03af35a100370c64632a983"),
        (478_559, "000000000000000000651ef99cb9fcbe0dadde1d424bd9f15ff20136191a5eec"),
        (504_032, "00000000000000000343e9875012f2062554c8752929892c82a0c0743ac7dcfd"),
        (530_359, "0000000000000000011ada8bd08f46074f44a8f155396f43e38acf9501c49103"),
        (556_767, "0000000000000000004626ff6e3b936941d341c5932ece4357eeccac44e6d56c"),
        (582_680, "000000000000000001b4b8e36aec7d4f9671a47872cb9a74dc16ca398c7dcc18"),
        (609_136, "000000000000000000b48bb207faac5ac655c313e41ac909322eaa694f5bc5b1"),
        (635_259, "00000000000000000033dfef1fc2d6a5d5520b078c55193a9bf498c5b27530f7"),
        (661_648, "0000000000000000029e471c41818d24b8b74c911071c4ef0b4a0509f9b5a8ce"),
        (682_900, "0000000000000000018b0a60a00ca53b69b213a8515e5eedbf8a207f0355fe42"),
        (699_484, "0000000000000000030192242425926218184a609a63efee615b7586d7f3972b"),
        (714_881, "000000000000000004cd628ee64c058183e780bc31143ff00680ea8af51fa0ff"),
        (740_238, "000000000000000002afc6fbd302f01f8cf4533f4b45207abc61d9f4297bf969"),
        (741_245, "000000000000000001c46d1d0f35df726bfb3e84cdc396d9edd9e2f8414191cd"),
        (768_220, "0000000000000000012f9d67fc9304253bdf204b65782816cbbc64913398e25b"),
        (773_784, "0000000000000000045cc0dbdd5cbbb86f7f63596e699ac5a11b2d41c65c6993"),
        (792_773, "000000000000000002fc0cdadaef1857bbd2936d37ea94f80ba3db4a5e8353e8"),
        (845_891, "0000000000000000017012058e7b67032926f1f20f96d1a2cd66abff9aaf8244"),
        (853_417, "000000000000000001c97a4c91c7a85d5f56a7ecd119f21abffdc6987a1be792"),
        (873_239, "000000000000000000e28c75f4b398b3ac410755d18ef9314b770c3d08cb130e"),
        (878_660, "000000000000000000c166d5661c13195722ae6fbee90f0ab2407ae60b71c2e6"),
        (898_374, "00000000000000000157a0a3dcdc80f1acd809648d238c1e893b26247091b3b4"),
        (901_000, "000000000000000001eda4b93cfe9bc790906f2358fc5643ff335da5e7bbae5d"),
        (932_228, "0000000000000000005a48a20e13f038be389952014373478b6a6a90d40e4680"),
        (951_145, "000000000000000000f64dbed68370486f945097ba90b17e30d7bf5c43df7a60"),
        (960_710, "00000000000000000275ee55c04aa109347c9ee0b5bb4617837df3044f7e1be5"),
        (970_892, "000000000000000000e76270e57f4ebbd2b282db46a1695984935126c0a68cd8"),
    ],
    coinbase_maturity: 100,
    coinbase_script_max: 100,
    // CashTokens from block 792,773 (May 2023).
    index_start: 792_773,
    // Bitcoin Cash Node's MAINNET_MINIMUM_CHAIN_WORK (chainparamsconstants.h).
    min_chain_work: "0000000000000000000000000000000000000000030fd678912166474fe93f14",
    init_checkpoint: None,
};

/// Bitcoin Cash testnet4 (Bitcoin Cash Node CTestNet4Params, `-testnet4`): sha256d, 2 MB blocks, min-difficulty blocks
/// after 20 minutes, ASERT (half life 1 hour) from block 16,845. About 330,000 blocks. Chipnet starts from the same
/// genesis with the same network magic (port 48333) and splits off later: a peer is told apart by its block at
/// 115,252 (checkpoint below).
pub static BITCOIN_CASH_TEST: ChainParams = ChainParams {
    key: "bchtest",
    net: "bchtest",
    chain_no: 18,
    name: "Bitcoin Cash testnet4",
    magic: [0xe2, 0xb7, 0xda, 0xaf],
    p2p_port: 28333,
    genesis: "000000001dd410c49a788668ce26751718cc797474d3152a5fc073dd44fd9f7b",
    genesis_header: "0100000000000000000000000000000000000000000000000000000000000000000000003ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4af1a93c5fffff001d01d3cd06",
    format: Format::BITCOIN_CASH,
    pow: PowRule::Single(PowAlgo::Sha256d),
    max_easier: true,
    pow_limit_bits: 0x1d00ffff,
    min_difficulty_blocks: true,
    digishield_from: None,
    asert: Some(crate::asert::Asert { from: 16_845, spacing: 600, half_life: 60 * 60 }),
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(BITCOIN_CASH_TEST4_VALUE_RULES),
    block_rules: Some(BITCOIN_CASH_TEST4_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 111,
    p2sh_version: 196,
    wif_version: 239,
    bip44_coin_type: 1,
    slip44_coin_type: 1,
    protocol_version: 70016,
    dns_seeds: &["testnet4-seed-bch.toom.im", "seed.tbch4.loping.net", "testnet4-seed.flowee.cash", "testnet4.bitjson.com"],
    fixed_peers: &[],
    // Bitcoin Cash Node's checkpointData (testnet4).
    checkpoints: &[
        (0, "000000001dd410c49a788668ce26751718cc797474d3152a5fc073dd44fd9f7b"),
        (5_000, "000000009f092d074574a216faec682040a853c4f079c33dfd2c3ef1fd8108c4"),
        (16_845, "00000000fb325b8f34fe80c96a5f708a08699a68bbab82dba4474d86bd743077"),
        (38_000, "000000000015197537e59f339e3b1bbf81a66f691bd3d7aa08560fc7bf5113fb"),
        (54_700, "00000000009af4379d87f17d0f172ee4769b48839a5a3a3e81d69da4322518b8"),
        (68_117, "0000000000a2c2fc11a3b72adbd10a3f02a1f8745da55a85321523043639829a"),
        (95_465, "00000000a77206a2265cabc47cc2c34706ba1c5e5a5743ac6681b83d43c91a01"),
        (115_252, "00000000ae25e85d9e22cd6c8d72c2f5d4b0222289d801b7f633aeae3f8c6367"),
        (121_428, "00000000002cf277337c504f7ce708cce851d5d20cad2936fedf3be95a9ca5eb"),
        (128_070, "00000000044f34642fa3d91e34678737cc10a821a4696f50c187091c3df480c2"),
        (148_044, "0000000008d96c4423ac92aa200af82819339435251736b08babde1ecaf8a5b6"),
        (200_741, "0000000007d8ccbb767c269551dd81c520463066bec8654a18f4106aa53dc816"),
        (206_379, "000000001d44ca6c351af579f81703c0a175d1d4554db70ae7b7f7df2919eaf9"),
        (226_116, "000000008416a726dd957835add86d7166ef331b74f2f2ca38928dcd56484f8e"),
        (232_000, "0000000018ef632fc8a77dd4ff6a6e29ad2c7af405af63247c6f28a051b1b817"),
        (253_319, "00000000004605937a919cf6f636b68e8137b5cb0226ddbc9e00f386ef02999b"),
        (277_407, "00000000fd6af07e5c4618de0cc36796f9470620eb4610584d9011b9f41d3400"),
        (305_848, "00000000601bf68f9927154cf55557b1c08245b4d415658d1cbcd1eb4502dabc"),
        (313_651, "000000005c58d20403191a778c51206eca7552629c1e390313e786d2c388d0fb"),
        (325_709, "00000000000097a6ca206aa88b45a2158eea1a9ab8a49aed8f4b193d558e74b4"),
    ],
    coinbase_maturity: 100,
    coinbase_script_max: 100,
    // CashTokens from block 148,044.
    index_start: 148_044,
    // Bitcoin Cash Node's TESTNET4_MINIMUM_CHAIN_WORK.
    min_chain_work: "000000000000000000000000000000000000000000000000bd5a1b5bda45b5da",
    // Init installs' floor (2026-12-31): Bitcoin Cash Node's newest testnet4 checkpoint (chainparams.cpp, 4d080a730),
    // the same block at that height in our own full testnet4 sync (the mini, 338,996 blocks from a Bitcoin Cash Node
    // 29.2.0 peer, 0 broken rules).
    init_checkpoint: Some((325_709, "00000000000097a6ca206aa88b45a2158eea1a9ab8a49aed8f4b193d558e74b4")),
};

/// Bitcoin Cash chipnet (Bitcoin Cash Node CChipNetParams, `-chipnet`): the network where each May's upgrade runs six
/// months early. Testnet4 up to block 115,251, with the same genesis and network magic (port 48333): it split off at
/// 115,252, whose block is a checkpoint here and on testnet4, so each refuses the other's headers from there on (and
/// [`ChainParams::fork_pin`] tells a peer of the other apart at once). sha256d, min-difficulty blocks after 20 minutes,
/// ASERT (half life 1 hour) from 16,845, ABLA over 2 MB from 174,519 (crate::abla).
pub static BITCOIN_CASH_CHIP: ChainParams = ChainParams {
    key: "bchchip",
    net: "bchchip",
    chain_no: 20,
    name: "Bitcoin Cash chipnet",
    magic: [0xe2, 0xb7, 0xda, 0xaf],
    p2p_port: 48333,
    genesis: "000000001dd410c49a788668ce26751718cc797474d3152a5fc073dd44fd9f7b",
    genesis_header: "0100000000000000000000000000000000000000000000000000000000000000000000003ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4af1a93c5fffff001d01d3cd06",
    format: Format::BITCOIN_CASH,
    pow: PowRule::Single(PowAlgo::Sha256d),
    max_easier: true,
    pow_limit_bits: 0x1d00ffff,
    min_difficulty_blocks: true,
    digishield_from: None,
    asert: Some(crate::asert::Asert { from: 16_845, spacing: 600, half_life: 60 * 60 }),
    auxpow_chain_id: None,
    auxpow_strict_chain_id: false,
    auxpow_rules: None,
    value_rules: Some(BITCOIN_CASH_CHIP_VALUE_RULES),
    block_rules: Some(BITCOIN_CASH_CHIP_BLOCK_RULES),
    bech32_hrp: None,
    p2pkh_version: 111,
    p2sh_version: 196,
    wif_version: 239,
    bip44_coin_type: 1,
    slip44_coin_type: 1,
    protocol_version: 70016,
    dns_seeds: &["chipnet.bitjson.com", "seed.cbch.loping.net"],
    fixed_peers: &[],
    // Bitcoin Cash Node's checkpointData (chipnet); the first five are testnet4's.
    checkpoints: &[
        (0, "000000001dd410c49a788668ce26751718cc797474d3152a5fc073dd44fd9f7b"),
        (5_000, "000000009f092d074574a216faec682040a853c4f079c33dfd2c3ef1fd8108c4"),
        (16_845, "00000000fb325b8f34fe80c96a5f708a08699a68bbab82dba4474d86bd743077"),
        (38_000, "000000000015197537e59f339e3b1bbf81a66f691bd3d7aa08560fc7bf5113fb"),
        (54_700, "00000000009af4379d87f17d0f172ee4769b48839a5a3a3e81d69da4322518b8"),
        (68_117, "0000000000a2c2fc11a3b72adbd10a3f02a1f8745da55a85321523043639829a"),
        (95_465, "00000000a77206a2265cabc47cc2c34706ba1c5e5a5743ac6681b83d43c91a01"),
        (115_252, "00000000040ba9641ba98a37b2e5ceead38e4e2930ac8f145c8094f94c708727"),
        (115_510, "000000006ad16ee5ee579bc3712b6f15cdf0a7f25a694e1979616794b73c5122"),
        (121_957, "0000000056087dee73fb66178ca70da89dfd0be098b1a63cf6fe93934cd04c78"),
        (122_396, "000000000363cd56e49a46684cec1d99854c4aae662a6faee0df4c9a49dc8a33"),
        (128_042, "0000000010e506eeb528dd8238947c6fcdf8d752ece66517eea778650600edae"),
        (148_000, "000000009788ecce39b046caab3cf0f72e8c5409df23454679dbdcae2bd4dded"),
        (178_140, "000000003c37cc0372a5b9ccacca921786bbfc699722fc41e9fdbb1de4146ef1"),
        (206_364, "00000000146a073b9d4e172adbee5252014a8b4d75c56cce36858311565ae251"),
        (228_000, "00000000144b00db5736b33bd572b3a3a52aa9b4c26ba59fc212aeb68a9b7a20"),
        (232_000, "0000000017d92f88ed2c81885c57f999184860a042250510be06b3edd12e0dc5"),
        (255_000, "000000008654e310c090d6846459500c3a6531044fa9339865865575375db624"),
        (284_827, "000000007af65a6e8853f858b3f2a8e7edabe41e6264410276705b324267d7d8"),
        (313_653, "0000000046cfd2f762f82a2dd2594e84e824789c43c3f7f1d12050cde3f8b8e7"),
        (325_627, "000000002bb8a32bd6b1022e5370b10e7dc139770d626e1a0911e6b596cf3069"),
    ],
    coinbase_maturity: 100,
    coinbase_script_max: 100,
    // CashTokens from block 121,957.
    index_start: 121_957,
    // Bitcoin Cash Node's CHIPNET_MINIMUM_CHAIN_WORK.
    min_chain_work: "0000000000000000000000000000000000000000000000007a3195391c4408f2",
    init_checkpoint: None,
};

pub static ALL_CHAINS: &[&ChainParams] =
    &[
        &PEPECOIN_TEST,
        &PEPECOIN_MAIN,
        &DOGECOIN_MAIN,
        &DOGECOIN_TEST,
        &DIGIBYTE_MAIN,
        &DIGIBYTE_TEST,
        &KOTIA_MAIN,
        &FLOPCOIN_MAIN,
        &LITECOIN_MAIN,
        &LITECOIN_TEST,
        &BITCOIN_MAIN,
        &BITCOIN_TEST,
        &WOJAKCOIN_MAIN,
        &SHIBACOIN_MAIN,
        &BELLSCOIN_MAIN,
        &LUCKYCOIN_MAIN,
        &JUNKCOIN_MAIN,
        &BITCOIN_CASH_TEST,
        &BITCOIN_CASH_MAIN,
        &BITCOIN_CASH_CHIP,
    ];

/// The ARCADE chain's two networks (crates/arcade-arc): chain number and key. They are not in
/// [`ALL_CHAINS`]: nothing about them is followed over a coin's P2P network, and the service
/// that runs one makes its parameters when it starts (its block 0 comes from its settings).
/// The coins count up from 1; these numbers are far from theirs, so a new coin never meets one.
pub const ARCADE_CHAINS: &[(u16, &str)] = &[(1000, "arc"), (1001, "arctest")];

/// A chain by its mesh name (what the existing arcades call it).
impl ChainParams {
    /// The user agent sent in the P2P version message. Flopcoin Core 2.0 drops any peer whose
    /// user agent isn't "/Floptoshi:X.Y.Z/" (1.3 or later) right after the handshake
    /// (net_processing.cpp IsCompatibleVersion, from its V3 fork at 111,000).
    pub fn user_agent(&self) -> &'static str {
        match self.key {
            "flop" => "/Floptoshi:2.0.0/",
            // Junkcoin Core 4 (net_processing.cpp) drops a peer whose user agent holds neither "JKC:3.1.1" nor
            // "JunkcoinCore:4." (it shares Litecoin's magic and keeps Litecoin nodes out); a BIP14 comment says it.
            "jkc" => "/arcade:1.0.0(JunkcoinCore:4.0.3 compatible)/",
            _ => "/arcade:1.0.0/",
        }
    }
}

pub fn by_net(net: &str) -> Option<&'static ChainParams> {
    ALL_CHAINS.iter().copied().find(|p| p.net == net)
}

/// CONSENSUS: the height (of that chain) each chain's ord index records packs from, by chain key (crate docs of
/// `arcade_ledger::ordpack`, which reads it as `PACKS_FROM`). Here so the ARCADE network's catalog rules
/// (`arcade_arc`) and the ord index name the same heights. Every height is a whole ord segment's first (a multiple of
/// 10,000): a segment is either all per-inscription or all packed.
///
/// Dogecoin from 5,780,000 (ARCADE rules version 9). Every other chain with an ord index from ARCADE rules version 12
/// ([`ord_packs_rules`]), placed 2026-12-21 so that nothing the ARCADE testnet lists or waits on changes form:
/// - Bitcoin-kind ord (Taproot envelopes: Litecoin, Bitcoin, their testnets, Junkcoin) and Dogecoin's testnet, where no
///   ord segment is listed or waiting: from the first segment of their ord index, so the piles inscribed so far are
///   packed too (Litecoin's ord journals ran to about 12.5 MB a block past block 2,930,000, nearly all of it moves of
///   a few coins carrying tens of thousands of inscriptions each). An arcade that indexed one of them past its height
///   with an older release seals no ord segment of it from there until it rebuilds that ord index ([`crate`] docs of
///   `arcade_ledger::ord::packed_rows_ok`).
/// - The other scriptSig-ord chains, whose ord indexes are built and listed: from the first segment past about two
///   weeks beyond the tip of that day, so no arcade has to rebuild anything (Bellscoin: from its tip as last seen, about
///   1,370,000 on that day).
pub const ORD_PACKS_FROM: &[(&str, u32)] = &[
    ("doge", 5_780_000),
    // Bitcoin-kind and Dogecoin's testnet: from the start of their ord index.
    ("ltc", 2_420_000),
    ("ltctest", 2_740_000),
    ("btc", 760_000),
    ("btctest", 160_000),
    ("jkc", 1_150_000),
    ("dogetest", 68_100_000),
    // The rest: ahead of the tip (2026-12-21: pep 1,344,603; peptest 1,601,119; dgb 24,777,730; dgbtest 833,860;
    // flop 979,888; shic 1,007,874; wjk 266,168; 2026-12-23: lky 1,234,921).
    ("pep", 1_370_000),
    ("peptest", 1_630_000),
    ("dgb", 24_860_000),
    ("dgbtest", 920_000),
    ("flop", 1_010_000),
    ("shic", 1_030_000),
    ("wjk", 290_000),
    ("lky", 1_260_000),
    ("bel", 1_400_000),
];

/// The height chain `key`'s ord index records packs from, if scheduled ([`ORD_PACKS_FROM`]).
pub fn ord_packs_from(key: &str) -> Option<u32> {
    ORD_PACKS_FROM.iter().find(|(k, _)| *k == key).map(|(_, h)| *h)
}

/// CONSENSUS: the ARCADE rules version from which the catalog lists chain `key`'s packed ord segments (those from
/// [`ord_packs_from`]): 9 for Dogecoin, 12 for every chain packs were scheduled on with it.
pub fn ord_packs_rules(key: &str) -> u32 {
    if key == "doge" { 9 } else { 12 }
}

/// A chain by its key, any capitalisation ("DOGE", "PEPtest"); the old mesh names
/// ("test", "main") are accepted too, for settings saved before the rename.
pub fn by_key(key: &str) -> Option<&'static ChainParams> {
    let k = key.to_ascii_lowercase();
    if let Some(p) = ALL_CHAINS.iter().copied().find(|p| p.key == k) {
        return Some(p);
    }
    by_net(&k)
}

#[allow(dead_code)]
fn by_key_exact(key: &str) -> Option<&'static ChainParams> {
    ALL_CHAINS.iter().copied().find(|p| p.key == key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pow::{bits_from_target, pow_hash};

    /// Every chain's two coin types: the shared scheme (Dogecoin's 3 on mainnet coins but Bitcoin) that accounts made
    /// before the standard scheme keep, and the registered SLIP-0044 number new accounts use. Test chains: 1 both ways.
    #[test]
    fn dogecoin_testnet_is_core_s_testnet() {
        // Dogecoin Core 1.14.9 CTestNetParams: addresses start with "n" (113), WIF 241, P2SH 196; port 44556; merge-mined
        // with chain id 98 (not strict) from 158,100; checkpoints and the init floor at Core's 5,900,000.
        let p = by_key("dogetest").unwrap();
        assert_eq!((p.p2pkh_version, p.p2sh_version, p.wif_version, p.p2p_port), (113, 196, 241, 44556));
        assert_eq!(p.genesis_header().unwrap().hash(), p.genesis_hash());
        assert_eq!((p.auxpow_chain_id, p.auxpow_strict_chain_id), (Some(98), false));
        assert_eq!(p.auxpow_rules.as_ref().map(|r| r.start), Some(158_100));
        assert_eq!(p.init_checkpoint.map(|c| c.0), Some(5_900_000));
        assert!(p.checkpoints.iter().any(|c| *c == p.init_checkpoint.unwrap()));
        assert!(p.min_difficulty_blocks && p.bip44_coin_type == 1);
        assert!(ALL_CHAINS.iter().filter(|c| c.chain_no == p.chain_no).count() == 1);
    }

    #[test]
    fn dogecoin_testnet_auxpow_under_the_block_s_own_chain_id() {
        // Dogecoin testnet 7,856,101 (headers message entry, as a peer sends it): merge-mined under chain id 1, not 98.
        // fStrictChainId is false there, so Core checks the proof under the block's own id; its chain index (1) is the
        // one for id 1. Checking it under 98 (index 0) stopped every arcade's header sync at 7,856,100.
        let p = by_key("dogetest").unwrap();
        let raw = hex::decode(include_str!("../testdata/dogetest-7856101.hex").trim()).unwrap();
        let e = &crate::p2p::parse_headers(&[&[1u8][..], &raw].concat(), &p.format).unwrap()[0];
        let id = e.header.hash();
        assert_eq!(id.to_string(), "d345c81f7e43c37a995c6a048d759b61ae2e7960c2efe396ab1b246549bedabb");
        assert_eq!(e.header.chain_id(), 1);
        let aux = e.auxpow.as_ref().expect("an AuxPoW header");
        assert!(aux.check(id, 98, false).is_err(), "under 98 the index doesn't match");
        assert!(aux.check(id, 1, false).is_ok());
        check_auxpow_proof(p, &e.header, id, aux, 7_856_101).unwrap();
    }

    #[test]
    fn a_copy_s_own_auxpow_is_checked_where_its_size_counts() {
        let p = by_key("dogetest").unwrap();
        let raw = hex::decode(include_str!("../testdata/dogetest-7856101.hex").trim()).unwrap();
        let e = crate::p2p::parse_headers(&[&[1u8][..], &raw].concat(), &p.format).unwrap().remove(0);
        let ruled = ChainParams { block_rules: by_key("pep").unwrap().block_rules, ..p.clone() };
        assert!(ruled.block_rules.is_some_and(|r| r.enforced));
        let mut b = crate::block::Block { id: e.header.hash(), header: e.header, auxpow: e.auxpow.clone(), txs: Vec::new(), sig: None, extra: Vec::new() };
        check_copy_auxpow(&ruled, &b, 7_856_101).unwrap();
        // A witness of any size leaves the parent coinbase's id, and so the proof, as it was.
        for (witness, fine) in [(vec![vec![0; 32]], true), (vec![vec![0; 4_000_000]], false), (vec![vec![0; 32]; 2], false)] {
            b.auxpow.as_mut().unwrap().coinbase.inputs[0].witness = witness;
            assert_eq!(check_copy_auxpow(&ruled, &b, 7_856_101).is_ok(), fine);
        }
        b.auxpow.as_mut().unwrap().coinbase.inputs[0].witness.clear();
        // Another parent coinbase under the same block id.
        let a = b.auxpow.as_mut().unwrap();
        a.coinbase.txid = Hash256([5; 32]);
        assert!(check_copy_auxpow(&ruled, &b, 7_856_101).is_err());
        assert!(check_copy_auxpow(p, &b, 7_856_101).is_ok(), "its size counts for nothing there");
    }

    #[test]
    fn bitcoin_testnet4_is_core_s_testnet4() {
        // Bitcoin Core 29 CTestNet4Params: magic 1c163f28, port 48333, "m"/"n" addresses (111), P2SH 196, WIF 239, tb1;
        // genesis 00000000da84f2ba…; the init floor at 160,000 is one of its checkpoints.
        let p = by_key("btctest").unwrap();
        assert_eq!((p.p2pkh_version, p.p2sh_version, p.wif_version, p.p2p_port, p.bech32_hrp), (111, 196, 239, 48333, Some("tb")));
        assert_eq!(p.genesis_header().unwrap().hash(), p.genesis_hash());
        assert!(p.checkpoints.iter().any(|c| *c == p.init_checkpoint.unwrap()));
        assert!(p.min_difficulty_blocks && p.bip44_coin_type == 1 && p.auxpow_chain_id.is_none());
        let r = p.block_rules.as_ref().unwrap();
        assert_eq!((r.bip34_height, (r.min_version)(1), (r.script_flags)(1) & SCRIPT_TAPROOT != 0), (1, 4, true));
        assert!(ALL_CHAINS.iter().filter(|c| c.chain_no == p.chain_no).count() == 1);
    }

    #[test]
    fn coin_types_of_both_path_schemes() {
        let want: &[(&str, u32, u32)] = &[
            ("peptest", 1, 1), ("pep", 3, 3434), ("doge", 3, 3), ("dogetest", 1, 1), ("dgb", 3, 20), ("dgbtest", 1, 1), ("kot", 3, 10),
            ("flop", 3, 3), ("ltc", 3, 2), ("ltctest", 1, 1), ("btc", 0, 0), ("btctest", 1, 1), ("wjk", 3, 20760), ("shic", 3, 4474),
            ("bel", 3, 762), ("lky", 3, 790), ("jkc", 3, 2013), ("bchtest", 1, 1), ("bch", 145, 145), ("bchchip", 1, 1),
        ];
        for p in ALL_CHAINS {
            let (_, shared, standard) = want.iter().find(|w| w.0 == p.key).unwrap_or_else(|| panic!("{} has no pinned coin types", p.key));
            assert_eq!((p.bip44_coin_type, p.slip44_coin_type), (*shared, *standard), "{}", p.key);
        }
        assert_eq!(want.len(), ALL_CHAINS.len());
        for p in [&PEPECOIN_REGTEST, &LITECOIN_REGTEST] {
            assert_eq!((p.bip44_coin_type, p.slip44_coin_type), (1, 1), "{}", p.key);
        }
    }

    /// Dogecoin 1.14's AuxPoW header rules, on Pepecoin mainnet (merge mining from 42,000,
    /// strict chain id 63) and testnet (not strict).
    #[test]
    fn auxpow_parents_are_hashed_with_the_chains_own_algorithm() {
        let h = Header::parse(&[0u8; 80]);
        for p in ALL_CHAINS.iter().filter(|p| p.format.auxpow) {
            // Every AuxPoW chain here is merge-mined under Litecoin: Scrypt, taken from its params.
            assert_eq!(auxpow_parent_algo(p, &h, 1_000_000), Some(PowAlgo::Scrypt), "{}", p.key);
        }
        assert_eq!(auxpow_parent_algo(&DIGIBYTE_MAIN, &h, 1), None);
        // A sha256d chain with AuxPoW would hash its parents with sha256d.
        let mut q = PEPECOIN_MAIN.clone();
        q.pow = PowRule::Single(PowAlgo::Sha256d);
        assert_eq!(auxpow_parent_algo(&q, &h, 1), Some(PowAlgo::Sha256d));
        // Past Kotia-style proof of work there is no parent work to check.
        q.pow = PowRule::PowThenStake { algo: PowAlgo::Scrypt, last_pow_height: 10, pow_again: None };
        assert_eq!(auxpow_parent_algo(&q, &h, 10), Some(PowAlgo::Scrypt));
        assert_eq!(auxpow_parent_algo(&q, &h, 11), None);
    }

    #[test]
    fn auxpow_header_rules() {
        let h = |version: i32| Header { version, prev: Hash256::ZERO, merkle_root: Hash256::ZERO, time: 0, bits: 0, nonce: 0 };
        let (main, test) = (&PEPECOIN_MAIN, &PEPECOIN_TEST);
        let aux = (0x3f << 16) | 0x104;
        assert_eq!(check_auxpow_rules(main, &h(aux), 42_000), Ok(()));
        assert_eq!(check_auxpow_rules(main, &h(aux), 41_999), Err(HeaderError::EarlyAuxpow));
        assert_eq!(check_auxpow_rules(main, &h(1), 41_999), Ok(()));
        assert_eq!(check_auxpow_rules(main, &h(1), 42_000), Err(HeaderError::LateLegacy));
        // Version 2 with chain id 0 is legacy too (IsLegacy).
        assert_eq!(check_auxpow_rules(main, &h(2), 42_000), Err(HeaderError::LateLegacy));
        // Not merge-mined but carrying our chain id: fine after the start.
        assert_eq!(check_auxpow_rules(main, &h((0x3f << 16) | 4), 50_000), Ok(()));
        // Another chain's id: refused on strict mainnet, at any height; testnet doesn't check.
        assert_eq!(check_auxpow_rules(main, &h((0x40 << 16) | 0x104), 50_000), Err(HeaderError::WrongChainId { got: 0x40, want: 0x3f }));
        assert_eq!(check_auxpow_rules(main, &h((0x40 << 16) | 4), 10), Err(HeaderError::WrongChainId { got: 0x40, want: 0x3f }));
        assert_eq!(check_auxpow_rules(test, &h((0x40 << 16) | 0x104), 50_000), Ok(()));
        // A chain without these rules checks nothing.
        assert_eq!(check_auxpow_rules(&BITCOIN_MAIN, &h(1), 900_000), Ok(()));
    }

    /// Every chain must have somewhere to find P2P nodes: a DNS seed or a fixed node (Pepecoin
    /// mainnet once had neither, so it could only follow through other arcades' Core nodes).
    #[test]
    fn every_chain_can_find_p2p_peers() {
        for p in ALL_CHAINS {
            assert!(!p.dns_seeds.is_empty() || !p.fixed_peers.is_empty(), "{} has no DNS seeds and no fixed peers", p.name);
            for a in p.fixed_peers {
                let port = a.rsplit(':').next().and_then(|x| x.parse::<u16>().ok());
                assert_eq!(port, Some(p.p2p_port), "{}: fixed peer {a} isn't on the chain's P2P port", p.name);
                // A LAN or loopback box must never ship as a fixed peer.
                let ip: std::net::SocketAddr = a.parse().unwrap_or_else(|_| panic!("{}: fixed peer {a} isn't ip:port", p.name));
                let private = match ip.ip() {
                    std::net::IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(),
                    std::net::IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00 || (v.segments()[0] & 0xffc0) == 0xfe80,
                };
                assert!(!private, "{}: fixed peer {a} is a private address", p.name);
            }
        }
    }

    #[test]
    fn the_arcade_chain_shares_no_number_or_key_with_a_coin() {
        for (c, key) in ARCADE_CHAINS {
            assert!(ALL_CHAINS.iter().all(|p| p.chain_no != *c && p.key != *key && p.net != *key));
        }
    }

    #[test]
    fn genesis_headers_hash_to_genesis() {
        for p in ALL_CHAINS {
            if let Some(g) = p.genesis_header() {
                assert_eq!(p.block_id(&g), p.genesis_hash(), "{}", p.name);
            }
        }
    }

    #[test]
    fn chain_numbers_and_keys_are_unique() {
        for (i, a) in ALL_CHAINS.iter().enumerate() {
            for b in &ALL_CHAINS[i + 1..] {
                assert_ne!(a.chain_no, b.chain_no);
                assert_ne!(a.key, b.key);
                // Bitcoin Cash is Bitcoin's chain to block 478,558, so its genesis is Bitcoin's (its magic isn't); chipnet is
                // testnet4's to 115,251 (genesis and magic both: a checkpoint after the split tells them apart, fork_pin).
                let mut pair = [a.key, b.key];
                pair.sort();
                if !matches!(pair, ["bch", "btc"] | ["bchchip", "bchtest"]) {
                    assert_ne!(a.genesis, b.genesis, "{} and {}", a.name, b.name);
                }
                // Shared magics are only the forks that kept their parent's (Bellscoin Dogecoin's; Luckycoin and Junkcoin Litecoin's): a
                // connection already knows its chain, and a peer of the other never leads back to this chain's genesis.
                if a.magic == b.magic {
                    let mut pair = [a.key, b.key];
                    pair.sort();
                    assert!(matches!(pair, ["bel", "doge"] | ["lky", "ltc"] | ["jkc", "ltc"] | ["jkc", "lky"] | ["bchchip", "bchtest"]), "{} and {} share a magic", a.name, b.name);
                }
            }
        }
    }

    #[test]
    fn pepecoin_testnet_genesis() {
        let p = &PEPECOIN_TEST;
        let g = p.genesis_header().unwrap();
        assert_eq!(
            g.merkle_root.to_hex(),
            "d22a1ba59a39cbd5904624933efb822c8baa121f97060c4cc9ea2f00a4bc6512"
        );
        assert_eq!((g.time, g.nonce, g.bits, g.version), (1705975260, 3476, 0x1e0ffff0, 1));
        assert!(meets_target(&pow_hash(PowAlgo::Scrypt, &g.encode()), g.bits));
    }

    #[test]
    fn kotia_genesis_is_scrypt_id() {
        let g = KOTIA_MAIN.genesis_header().unwrap();
        assert_ne!(g.hash(), KOTIA_MAIN.genesis_hash(), "sha256d is NOT the id for v1 headers");
        assert_eq!(KOTIA_MAIN.block_id(&g), KOTIA_MAIN.genesis_hash());
    }

    /// Real DigiByte mainnet block 24,450,197 (sha256d algo) from the arcade's fixtures.
    #[test]
    fn digibyte_sha256d_fixture() {
        let raw: [u8; 80] = hex::decode("02a2f925994a1c8add99de9e8c12e798e70a2fab949b5d7a171f45b8cfd859c686ef944bec972620b6fcd7d2ab8c9fce88664ba4f5dc0c0c157249c95e5dca0f3e04c3788cd1de6ac73704199684e683").unwrap().try_into().unwrap();
        let h = Header::parse(&raw);
        assert_eq!(
            h.hash().to_hex(),
            "0000000000000000200889082393a1a2cfce39c18f23f7218e8a27ab25d080d6"
        );
        assert_eq!(DIGIBYTE_MAIN.pow.algo(h.version, 24_450_197), Some(Some(PowAlgo::Sha256d)));
        assert!(meets_target(&pow_hash(PowAlgo::Sha256d, &raw), h.bits));
    }

    #[test]
    fn max_easier_rule() {
        let p = &PEPECOIN_MAIN; // no min-difficulty exemption
        let parent = 0x1c0fffff;
        let t = target_from_bits(parent).unwrap();
        let x4 = bits_from_target(
            t.checked_add(t).unwrap().checked_add(t).unwrap().checked_add(t).unwrap(),
        );
        assert!(!too_easy(p, x4, parent), "exactly 4x easier is allowed");
        assert!(too_easy(p, 0x1d0fffff, parent), "256x easier is not");
        assert!(!too_easy(p, 0x1b0fffff, parent), "harder is always fine");
        assert!(!too_easy(&PEPECOIN_TEST, 0x1e0fffff, 0x1b0fffff), "testnet powLimit is fine");
    }

    /// Kotia: mined again from 2027-01-01 00:01 UTC (2.0.27's nScryptReactivationTime). After the
    /// pause only a header with the mined mark is hashed, and every block there weighs the same.
    #[test]
    fn kotia_mined_again_after_the_pause() {
        use crate::pow::{work_from_bits, POW_AGAIN_BIT};
        let one = U256([1, 0, 0, 0]);
        let p = &KOTIA_MAIN;
        let a = p.pow_again().unwrap();
        assert_eq!(a.mtp, 1_798_761_660);
        assert_eq!(a.last_mined, (0x1c04_4523, 1_717_185_620));
        assert_eq!(a.mined_before_time, 1_717_185_555);
        assert_eq!(p.pow.algo(0x2000_0000, 1_000_000), Some(Some(PowAlgo::Scrypt)));
        assert_eq!(p.pow.algo(0x2000_0000, 1_000_001), Some(None), "staked");
        assert_eq!(p.pow.algo(0x2000_0000 | POW_AGAIN_BIT, 1_000_001), Some(Some(PowAlgo::Scrypt)), "marked mined: hashed");
        let mut v24 = p.clone();
        v24.pow = PowRule::PowThenStake { algo: PowAlgo::Scrypt, last_pow_height: 1_000_000, pow_again: None };
        assert_eq!(v24.pow.algo(0x2000_0000 | POW_AGAIN_BIT, 1_000_001), Some(None), "without the rule the bit means nothing");
        // Weights: by the bits up to the pause, the minimum after it, checked or not; a block mined
        // again a 100,000th of that.
        let bits = 0x1c04_4523;
        assert_eq!(p.header_work(bits, PowCheck::Verified, 1_000_000, false), work_from_bits(bits));
        assert_eq!(p.header_work(bits, PowCheck::Verified, 1_000_001, false), p.min_work());
        assert_eq!(p.header_work(bits, PowCheck::NotCheckable, 1_000_001, false), p.min_work());
        for check in [PowCheck::Verified, PowCheck::NeedsBlock] {
            let w = p.header_work(bits, check, 1_000_001, true);
            assert_eq!(w, p.min_work().div_u64(MINED_AGAIN_SHARE));
            assert!(w > one && w.mul_u64(90_000).unwrap() < p.min_work(), "tens of thousands of them weigh less than a staked block");
        }
        let easy = ChainParams { pow_limit_bits: 0x207fffff, ..p.clone() };
        assert_eq!(easy.header_work(bits, PowCheck::Verified, 1_000_001, true), one, "never nothing");
        // Which blocks those are: marked, after the pause, and only once the median time is there.
        let h = |version, time| Header { version, prev: Hash256::ZERO, merkle_root: Hash256::ZERO, time, bits, nonce: 0 };
        let (marked, plain) = (0x2000_0000 | POW_AGAIN_BIT, 0x2000_0000);
        let at = [h(plain, a.mtp); 11];
        let mut before = at;
        before[5..].fill(h(plain, a.mtp - 1));
        assert!(p.mined_again(&h(marked, a.mtp + 60), 1_000_001, &at));
        assert!(!p.mined_again(&h(plain, a.mtp + 60), 1_000_001, &at), "staked");
        assert!(!p.mined_again(&h(marked, a.mtp + 60), 1_000_000, &at), "up to the pause");
        assert!(!p.mined_again(&h(marked, a.mtp + 60), 1_000_001, &before), "the median time is not there: the mark means nothing");
        assert!(!v24.mined_again(&h(marked, a.mtp + 60), 1_000_001, &at));
        // Too few headers under it: its own time.
        assert!(p.mined_again(&h(marked, a.mtp), 1_000_001, &at[..3]));
        assert!(!p.mined_again(&h(marked, a.mtp - 1), 1_000_001, &at[..3]));
    }

    /// A header whose work isn't checked counts a powLimit block's work, whatever its bits
    /// claim; a checked one counts its bits (the real DigiByte sha256d fixture).
    #[test]
    fn unchecked_work_counts_the_minimum() {
        use crate::pow::work_from_bits;
        let p = &DIGIBYTE_MAIN;
        let tiny = 0x0300_0001; // target 1: claims nearly 2^256 work
        assert_eq!(p.header_work(tiny, PowCheck::NotCheckable, 0, false), p.min_work());
        assert_eq!(p.header_work(tiny, PowCheck::NeedsBlock, 0, false), p.min_work());
        assert_eq!(p.header_work(tiny, PowCheck::Verified, 0, false), work_from_bits(tiny));
        // Never more than the header claims.
        assert_eq!(p.header_work(0x207fffff, PowCheck::NotCheckable, 0, false), work_from_bits(0x207fffff));
        let raw: [u8; 80] = hex::decode("02a2f925994a1c8add99de9e8c12e798e70a2fab949b5d7a171f45b8cfd859c686ef944bec972620b6fcd7d2ab8c9fce88664ba4f5dc0c0c157249c95e5dca0f3e04c3788cd1de6ac73704199684e683").unwrap().try_into().unwrap();
        let h = Header::parse(&raw);
        assert!(meets_target(&pow_hash(PowAlgo::Sha256d, &raw), h.bits));
        assert_eq!(p.header_work(h.bits, PowCheck::Verified, 0, false), work_from_bits(h.bits));
        assert!(p.header_work(h.bits, PowCheck::Verified, 0, false) > p.min_work());
        // A groestl header (not checked here) with the tiny bits passes as NotCheckable.
        let g = p.genesis_header().unwrap();
        let forged = Header { version: 0x0400 | 2, prev: p.block_id(&g), merkle_root: Hash256::ZERO, time: g.time + 15, bits: tiny, nonce: 0 };
        assert_eq!(check_header(p, &forged, &g, 1), Ok(PowCheck::NotCheckable));
    }

    /// Confirmations count checked work exactly on the chains whose bits aren't tied to their
    /// difficulty here or whose work isn't always checked; Kotia counts checked staked blocks once staked.
    #[test]
    fn proven_work_chains() {
        let proven: Vec<&str> = ALL_CHAINS.iter().filter(|p| p.confirms_by_proven_work()).map(|p| p.key).collect();
        assert_eq!(proven, ["dgb", "dgbtest", "kot", "wjk"]);
        // The ARCADE chain's copies (arcade_arc::store::chain_params) carry no work.
        let arc = ChainParams { chain_no: ARCADE_CHAINS[0].0, key: "arc", max_easier: false, digishield_from: None, ..WOJAKCOIN_MAIN.clone() };
        assert!(!arc.confirms_by_proven_work());
        assert_eq!(KOTIA_MAIN.staked_from(), Some(1_000_001));
        assert_eq!(KOTIA_MAIN.lock_confirms(), STAKE_LOCK_CONFIRMS);
        assert_eq!(STAKE_LOCK_CONFIRMS, 6);
        assert!(DIGIBYTE_MAIN.staked_from().is_none() && WOJAKCOIN_MAIN.staked_from().is_none());
        assert_eq!(DIGIBYTE_MAIN.lock_confirms(), 1);
    }

    fn child(p: &ChainParams, parent: &Header, time: u32, bits: u32) -> Header {
        Header { version: 1, prev: p.block_id(parent), merkle_root: Hash256::ZERO, time, bits, nonce: 0 }
    }

    #[test]
    fn checkpoints_are_enforced() {
        let p = &PEPECOIN_TEST;
        let g = p.genesis_header().unwrap();
        let h = child(p, &g, g.time + 60, g.bits);
        assert_eq!(check_header(p, &h, &g, 42_001), Err(HeaderError::Checkpoint));
        assert_ne!(check_header(p, &h, &g, 42_002), Err(HeaderError::Checkpoint));
        // The checkpoint's own block passes it.
        let mut q = PEPECOIN_TEST.clone();
        let id: &'static str = Box::leak(p.block_id(&h).to_hex().into_boxed_str());
        q.checkpoints = Box::leak(vec![(42_001, id)].into_boxed_slice());
        assert_ne!(check_header(&q, &h, &g, 42_001), Err(HeaderError::Checkpoint));
        assert_eq!(WOJAKCOIN_MAIN.last_checkpoint(499), None);
        assert_eq!(WOJAKCOIN_MAIN.last_checkpoint(500), Some(500));
        assert_eq!(WOJAKCOIN_MAIN.last_checkpoint(10_000), Some(600));
        assert_eq!(PEPECOIN_MAIN.last_checkpoint(10_000), None);
    }

    #[test]
    fn header_time_rules() {
        let p = &LITECOIN_MAIN;
        let now = 2_000_000_000u64;
        // Parent first: times 1100, 1090, ..., 1000 (median 1050).
        let below: Vec<Header> = (0..11u32).rev().map(|i| child(p, &p.genesis_header().unwrap(), 1000 + 10 * i, 0x1e0fffff)).collect();
        let at = |t: u32| child(p, &below[0], t, 0x1e0fffff);
        assert_eq!(check_context(p, &at(1050), 100, &below, now), Err(HeaderError::TimeTooOld));
        assert_eq!(check_context(p, &at(1051), 100, &below, now), Ok(()));
        // Under 11 blocks: the median of what there is (height 3: three blocks, median 1090).
        assert_eq!(check_context(p, &at(1090), 3, &below[..3], now), Err(HeaderError::TimeTooOld));
        // Ancestors missing: the median rule is skipped, never guessed.
        assert_eq!(check_context(p, &at(1000), 100, &below[..5], now), Ok(()));
        // Two hours ahead of our clock at most.
        let t = (now + MAX_FUTURE_BLOCK_TIME as u64) as u32;
        assert_eq!(check_context(p, &at(t), 100, &below, now), Ok(()));
        assert_eq!(check_context(p, &at(t + 1), 100, &below, now), Err(HeaderError::TimeTooNew));
        // The real Pepecoin testnet genesis is in the past.
        let g = PEPECOIN_TEST.genesis_header().unwrap();
        assert_eq!(check_context(&PEPECOIN_TEST, &g, 0, &[], now), Ok(()));
    }

    #[test]
    fn pepecoin_bits_must_be_the_next_difficulty() {
        let p = &PEPECOIN_TEST;
        let now = 2_000_000_000u64;
        let g = p.genesis_header().unwrap();
        let grand = child(p, &g, 1_000_000, 0x1d00ffff);
        let parent = child(p, &grand, 1_000_060, 0x1d00ffff);
        let below = [parent, grand];
        let h = 1_561_001;
        // On time: Digishield keeps the target; anything else is refused.
        assert_eq!(check_context(p, &child(p, &parent, 1_000_120, 0x1d00ffff), h, &below, now), Ok(()));
        assert_eq!(check_context(p, &child(p, &parent, 1_000_120, 0x1d00fffe), h, &below, now), Err(HeaderError::BadDifficulty));
        assert_eq!(check_context(p, &child(p, &parent, 1_000_120, 0x1c00ffff), h, &below, now), Err(HeaderError::BadDifficulty));
        // Testnet min difficulty only after a gap of more than two spacings (120 s).
        assert_eq!(check_context(p, &child(p, &parent, 1_000_180, 0x1e0fffff), h, &below, now), Err(HeaderError::BadDifficulty));
        assert_eq!(check_context(p, &child(p, &parent, 1_000_181, 0x1e0fffff), h, &below, now), Ok(()));
        // After the gap it must be exactly powLimit.
        assert_eq!(check_context(p, &child(p, &parent, 1_000_181, 0x1d00ffff), h, &below, now), Err(HeaderError::BadDifficulty));
        // The old step rule alone let the gapless powLimit block through.
        assert!(!too_easy(p, 0x1e0fffff, 0x1d00ffff));
        // Chains without the rule (it is off until checked against their headers) skip it.
        assert_eq!(check_context(&DOGECOIN_MAIN, &child(&DOGECOIN_MAIN, &parent, 1_000_120, 0x1c00ffff), h, &below, now), Ok(()));
        // Pepecoin's mainnet has it on, as its testnet.
        assert_eq!(check_context(&PEPECOIN_MAIN, &child(&PEPECOIN_MAIN, &parent, 1_000_120, 0x1c00ffff), h, &below, now), Err(HeaderError::BadDifficulty));
        // Before digishield_from, or without a grandparent, nothing to compare.
        assert_eq!(check_context(p, &child(p, &g, g.time + 1, 0x1c00ffff), 1, &[g], now), Ok(()));
    }

    /// Bitcoin Cash: Bitcoin Cash Node's ASERT anchors; testnet4's min-difficulty blocks after 20 minutes; its own
    /// magic though Bitcoin's genesis; its upgrades.
    #[test]
    fn bitcoin_cash_is_bitcoin_cash_node_s() {
        let (m, t) = (&BITCOIN_CASH_MAIN, &BITCOIN_CASH_TEST);
        assert_eq!(m.genesis, BITCOIN_MAIN.genesis);
        assert_ne!(m.magic, BITCOIN_MAIN.magic);
        assert_eq!((m.asert.unwrap().anchor_height(), t.asert.unwrap().anchor_height()), (661_647, 16_844));
        assert_eq!(crate::bch::upgrades("bch"), Some(crate::bch::MAIN));
        assert!(m.format.cash && t.format.cash && !m.format.segwit);
        assert_eq!((BITCOIN_CASH_BLOCK_RULES.script_flags)(900_000) & (SCRIPT_WITNESS | SCRIPT_TAPROOT), 0);
        assert!(BITCOIN_CASH_BLOCK_RULES.scripts && BITCOIN_CASH_TEST4_BLOCK_RULES.scripts && !BITCOIN_CASH_BLOCK_RULES.enforced);
        // Testnet4: 20 minutes after its parent a block takes powLimit; sooner it must be the ASERT target.
        let a = Anchor { bits: 0x1d00ffff, parent_time: 1_605_451_779 };
        let parent = Header { version: 0x2000_0000, prev: Hash256::ZERO, merkle_root: Hash256::ZERO, time: 1_700_000_000, bits: 0x1c0fffff, nonce: 0 };
        assert_eq!(check_asert(t, &child(t, &parent, parent.time + 1201, 0x1d00ffff), 200_000, &parent, Some(a)), Ok(()));
        assert_eq!(check_asert(t, &child(t, &parent, parent.time + 1201, 0x1c0fffff), 200_000, &parent, Some(a)), Err(HeaderError::BadDifficulty));
        let want = t.asert.unwrap().next_bits(t.pow_limit_bits, a, 200_000, parent.time);
        assert_eq!(check_asert(t, &child(t, &parent, parent.time + 1200, want), 200_000, &parent, Some(a)), Ok(()));
        // Mainnet has no such rule.
        assert_eq!(check_asert(m, &child(m, &parent, parent.time + 5000, 0x1d00ffff), 700_000, &parent, Some(a)).is_ok(), m.asert.unwrap().next_bits(m.pow_limit_bits, a, 700_000, parent.time) == 0x1d00ffff);
        // The subsidy is Bitcoin's while faster blocks are off.
        for h in [1, 209_999, 210_000, 630_000, 900_000] {
            assert_eq!((BITCOIN_CASH_VALUE_RULES.subsidy)(h, &Hash256::ZERO), crate::bitcoin::subsidy(h, 50 * crate::bitcoin::COIN, 210_000));
        }
    }

    /// Chipnet (CChipNetParams): testnet4's genesis, magic and history to 115,251; its own block at 115,252, where each
    /// network's checkpoint refuses the other's; port 48333, ASERT like testnet4's, its upgrades a year early.
    #[test]
    fn chipnet_is_testnet4_until_115_252() {
        let (c, t) = (&BITCOIN_CASH_CHIP, &BITCOIN_CASH_TEST);
        assert_eq!((c.genesis, c.genesis_header, c.magic), (t.genesis, t.genesis_header, t.magic));
        assert_eq!((c.p2p_port, c.chain_no, c.asert, c.min_difficulty_blocks), (48333, 20, t.asert, true));
        assert_eq!(c.fork_pin().map(|(h, x)| (h, x.to_hex())), Some((115_252, "00000000040ba9641ba98a37b2e5ceead38e4e2930ac8f145c8094f94c708727".into())));
        assert_eq!(t.fork_pin().map(|(h, x)| (h, x.to_hex())), Some((115_252, "00000000ae25e85d9e22cd6c8d72c2f5d4b0222289d801b7f633aeae3f8c6367".into())));
        assert!(ALL_CHAINS.iter().filter(|p| !matches!(p.key, "bchchip" | "bchtest")).all(|p| p.fork_pin().is_none()));
        // Each refuses the other's block at the split; under it the same headers pass both.
        let h = Header { version: 0x2000_0000, prev: Hash256::ZERO, merkle_root: Hash256::ZERO, time: 1_650_000_000, bits: 0x1d00ffff, nonce: 0 };
        let parent = Header { prev: Hash256([1; 32]), ..h };
        let kid = Header { prev: c.block_id(&parent), ..h };
        assert_eq!(check_header(c, &kid, &parent, 115_252), Err(HeaderError::Checkpoint));
        assert_eq!(check_header(t, &kid, &parent, 115_252), Err(HeaderError::Checkpoint));
        for (_, x) in c.checkpoints.iter().filter(|(h, _)| *h < 115_252) {
            assert!(t.checkpoints.iter().any(|(_, y)| y == x));
        }
        assert_eq!(crate::bch::upgrades("bchchip"), Some(crate::bch::CHIP));
        assert_eq!(crate::abla::for_key("bchchip").map(|a| (a.from, a.config.is_fixed_size())), Some((174_519, false)));
        assert_eq!(by_key("bchchip").map(|p| p.name), Some("Bitcoin Cash chipnet"));
    }

    /// Wojakcoin from 271,000: the ASERT bits and no others; before it, or without the anchor, nothing compared.
    #[test]
    fn wojakcoin_bits_follow_asert_from_271_000() {
        let p = &WOJAKCOIN_MAIN;
        assert!(ALL_CHAINS.iter().all(|c| c.asert.is_some() == matches!(c.key, "wjk" | "bch" | "bchtest" | "bchchip")));
        let anchor = Anchor { bits: 0x1a008c2a, parent_time: 1_798_400_000 };
        let parent = Header { version: 0x2000_0000, prev: Hash256::ZERO, merkle_root: Hash256::ZERO, time: anchor.parent_time + 900, bits: anchor.bits, nonce: 0 };
        // 780 s behind schedule (WojakCore's CalculateASERT for 900 s and 0 blocks).
        let want = 0x1a00935f;
        let check = |bits: u32, height: u32, a: Option<Anchor>| check_asert(p, &child(p, &parent, parent.time + 60, bits), height, &parent, a);
        assert_eq!(check(want, 271_000, Some(anchor)), Ok(()));
        for bits in [want - 1, want + 1, anchor.bits, 0x1d00ffff] {
            assert_eq!(check(bits, 271_000, Some(anchor)), Err(HeaderError::BadDifficulty));
            assert_eq!(check(bits, 270_999, Some(anchor)), Ok(()));
            assert_eq!(check(bits, 271_000, None), Ok(()));
        }
        assert_eq!(p.last_checkpoint(228_000), Some(210_000));
        assert_eq!(p.assume_valid(), Some(268_000));
    }

    #[test]
    fn check_header_rejects_bad_link() {
        let g = PEPECOIN_TEST.genesis_header().unwrap();
        let mut h = g;
        h.prev = Hash256::ZERO;
        assert_eq!(check_header(&PEPECOIN_TEST, &h, &g, 1), Err(HeaderError::BadLink));
    }
}
