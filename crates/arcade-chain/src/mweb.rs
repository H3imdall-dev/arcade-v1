//! Litecoin MWEB (MimbleWimble Extension Blocks, LIP-0002/0003): the extension block a Litecoin
//! block carries after its transactions, read as Litecoin Core 0.21's libmw writes it, and the
//! checks that tie it to the block without MWEB's own cryptography.
//!
//! What is checked here is what Core checks of the canonical side (`MWEB::Node::CheckBlock` and
//! `BlockValidator::ValidatePegInCoins`/`ValidatePegOutCoins`): the HogEx is the last transaction
//! and only that one; its first output is the HogAddr (witness version 8) holding the BLAKE3
//! hash of the extension block's header, so the bytes after the transactions are the ones the
//! merkle root commits to; its inputs are the block's peg-in outputs in order; the peg-ins and
//! peg-outs the kernels declare match those outputs. Not checked: range proofs, signatures, the
//! kernel sums and the MMR roots (they need secp256k1-zkp and the MWEB coin set). The amount
//! rules that need the previous HogEx are in [`check_hogex_amounts`].

use crate::block::Block;
use crate::encode::{DecodeError, Reader};
use crate::sigops::witness_program;
use crate::tx::{OutPoint, Tx};

/// HogAddr: the HogEx's first output, witness version 8 with the 32-byte header hash.
pub const HOG_ADDR_VERSION: u8 = 8;
/// A peg-in output: witness version 9 with the 32-byte kernel id.
pub const PEGIN_VERSION: u8 = 9;

const COMMITMENT: usize = 33;
const PUBKEY: usize = 33;
const SIGNATURE: usize = 64;
const RANGE_PROOF: usize = 675;

/// Kernel feature bits (libmw Kernel.h).
pub const KERNEL_FEE: u8 = 0x01;
pub const KERNEL_PEGIN: u8 = 0x02;
pub const KERNEL_PEGOUT: u8 = 0x04;
pub const KERNEL_HEIGHT_LOCK: u8 = 0x08;
pub const KERNEL_STEALTH_EXCESS: u8 = 0x10;
pub const KERNEL_EXTRA_DATA: u8 = 0x20;

/// BLAKE3, as libmw's `Hashed` (no tag, the serialized bytes).
pub fn blake3(bytes: &[u8]) -> [u8; 32] {
    *::blake3::hash(bytes).as_bytes()
}

/// The extension block's header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub height: i32,
    pub output_root: [u8; 32],
    pub kernel_root: [u8; 32],
    pub leafset_root: [u8; 32],
    pub kernel_offset: [u8; 32],
    pub stealth_offset: [u8; 32],
    pub output_mmr_size: u64,
    pub kernel_mmr_size: u64,
    /// BLAKE3 of the header's bytes: what the HogAddr holds.
    pub hash: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub features: u8,
    /// The id of the MWEB output it spends.
    pub output_id: [u8; 32],
    pub commitment: [u8; COMMITMENT],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub commitment: [u8; COMMITMENT],
    pub receiver_pubkey: [u8; PUBKEY],
    /// Output message features; standard outputs carry the fields a wallet scans with.
    pub features: u8,
    pub view_tag: Option<u8>,
    /// The output's id (what an input names): libmw's hash with the message and range proof hashed first.
    pub id: [u8; 32],
    /// The standard fields a wallet rewinds the output with (features bit 0x01), else None.
    pub stealth: Option<Stealth>,
}

/// An output message's standard fields (libmw OutputMessage): what a receiver's scan key reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stealth {
    /// Key exchange pubkey Ke.
    pub key_exchange: [u8; PUBKEY],
    /// The value, XORed with the value mask (8 bytes, little-endian).
    pub masked_value: [u8; 8],
    /// The nonce, XORed with the nonce mask.
    pub masked_nonce: [u8; 16],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PegOut {
    pub value: u64,
    pub script_pubkey: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kernel {
    pub features: u8,
    pub fee: Option<u64>,
    pub pegin: Option<u64>,
    pub pegouts: Vec<PegOut>,
    pub lock_height: Option<i32>,
    pub excess: [u8; COMMITMENT],
    /// BLAKE3 of the kernel's bytes (its id; what a peg-in output names).
    pub id: [u8; 32],
    /// The kernel's bytes as the block carries them: the kernel MMR's leaf data.
    pub raw: Vec<u8>,
}

/// An extension block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MwebBlock {
    pub header: Header,
    pub inputs: Vec<Input>,
    pub outputs: Vec<Output>,
    pub kernels: Vec<Kernel>,
}

impl MwebBlock {
    /// Read the bytes after a Litecoin block's transactions: Core's optional pointer (one byte,
    /// 1 = present) and then the block; None when the byte says none. Every byte must be read.
    pub fn parse_extra(extra: &[u8]) -> Result<Option<MwebBlock>, DecodeError> {
        let mut r = Reader::new(extra);
        let b = match r.u8()? {
            0 => None,
            1 => Some(Self::decode(&mut r)?),
            _ => return Err(DecodeError::Invalid("MWEB block marker is not 0 or 1")),
        };
        if !r.is_empty() {
            return Err(DecodeError::Invalid("bytes after the MWEB block"));
        }
        Ok(b)
    }

    pub fn decode(r: &mut Reader) -> Result<MwebBlock, DecodeError> {
        let header = read_header(r)?;
        let n = r.len()?;
        let mut inputs = Vec::with_capacity(n.min(10_000));
        for _ in 0..n {
            inputs.push(read_input(r)?);
        }
        let n = r.len()?;
        let mut outputs = Vec::with_capacity(n.min(10_000));
        for _ in 0..n {
            outputs.push(read_output(r)?);
        }
        let n = r.len()?;
        let mut kernels = Vec::with_capacity(n.min(10_000));
        for _ in 0..n {
            kernels.push(read_kernel(r)?);
        }
        Ok(MwebBlock { header, inputs, outputs, kernels })
    }

    pub fn total_fee(&self) -> i128 {
        self.kernels.iter().map(|k| k.fee.unwrap_or(0) as i128).sum()
    }
    pub fn pegin_total(&self) -> i128 {
        self.kernels.iter().map(|k| k.pegin.unwrap_or(0) as i128).sum()
    }
    pub fn pegout_total(&self) -> i128 {
        self.kernels.iter().flat_map(|k| &k.pegouts).map(|p| p.value as i128).sum()
    }
    /// Core's `GetSupplyChange`: peg-ins less fees less peg-outs.
    pub fn supply_change(&self) -> i128 {
        self.pegin_total() - self.total_fee() - self.pegout_total()
    }
}

/// Bitcoin Core's VARINT (MSB base-128, each continuation adds one), as libmw's header and
/// kernels use for heights, sizes and amounts (NONNEGATIVE_SIGNED reads the same bytes).
fn core_varint(r: &mut Reader) -> Result<u64, DecodeError> {
    let mut n: u64 = 0;
    loop {
        let b = r.u8()?;
        if n > (u64::MAX >> 7) {
            return Err(DecodeError::Invalid("VARINT too large"));
        }
        n = (n << 7) | (b & 0x7f) as u64;
        if b & 0x80 != 0 {
            n = n.checked_add(1).ok_or(DecodeError::Invalid("VARINT too large"))?;
        } else {
            return Ok(n);
        }
    }
}

fn amount(r: &mut Reader) -> Result<u64, DecodeError> {
    let v = core_varint(r)?;
    if v > i64::MAX as u64 {
        return Err(DecodeError::Invalid("MWEB amount out of range"));
    }
    Ok(v)
}

fn read_header(r: &mut Reader) -> Result<Header, DecodeError> {
    let start = r.pos();
    let height = core_varint(r)?;
    if height > i32::MAX as u64 {
        return Err(DecodeError::Invalid("MWEB height out of range"));
    }
    let output_root = r.array()?;
    let kernel_root = r.array()?;
    let leafset_root = r.array()?;
    let kernel_offset = r.array()?;
    let stealth_offset = r.array()?;
    let output_mmr_size = core_varint(r)?;
    let kernel_mmr_size = core_varint(r)?;
    let hash = blake3(r.since(start));
    Ok(Header { height: height as i32, output_root, kernel_root, leafset_root, kernel_offset, stealth_offset, output_mmr_size, kernel_mmr_size, hash })
}

fn read_input(r: &mut Reader) -> Result<Input, DecodeError> {
    let features = r.u8()?;
    let output_id = r.array()?;
    let commitment = r.array()?;
    r.bytes(PUBKEY)?; // the output's pubkey
    if features & 0x01 != 0 {
        r.bytes(PUBKEY)?; // stealth input pubkey
    }
    if features & 0x02 != 0 {
        r.var_bytes()?;
    }
    r.bytes(SIGNATURE)?;
    Ok(Input { features, output_id, commitment })
}

fn read_output(r: &mut Reader) -> Result<Output, DecodeError> {
    let start = r.pos();
    let commitment = r.array()?;
    r.bytes(PUBKEY)?; // sender pubkey
    let receiver_pubkey = r.array()?;
    let keys_end = r.pos();
    let features = r.u8()?;
    let mut view_tag = None;
    let mut stealth = None;
    if features & 0x01 != 0 {
        let key_exchange = r.array()?;
        view_tag = Some(r.u8()?);
        let masked_value = r.array()?;
        let masked_nonce = r.array()?;
        stealth = Some(Stealth { key_exchange, masked_value, masked_nonce });
    }
    if features & 0x02 != 0 {
        r.var_bytes()?;
    }
    let message = r.since(keys_end).to_vec();
    let proof = r.bytes(RANGE_PROOF)?.to_vec();
    let signature = r.bytes(SIGNATURE)?.to_vec();
    // libmw's Output::ComputeHash: the message and the range proof go in as their own hashes
    // (commitment, sender key, receiver key, BLAKE3(message), BLAKE3(proof), signature).
    let all = r.since(start);
    let mut v = Vec::with_capacity(PUBKEY * 3 + 64 + SIGNATURE);
    v.extend_from_slice(&all[..keys_end - start]);
    v.extend_from_slice(&blake3(&message));
    v.extend_from_slice(&blake3(&proof));
    v.extend_from_slice(&signature);
    let id = blake3(&v);
    Ok(Output { commitment, receiver_pubkey, features, view_tag, id, stealth })
}

fn read_kernel(r: &mut Reader) -> Result<Kernel, DecodeError> {
    let start = r.pos();
    let features = r.u8()?;
    let fee = if features & KERNEL_FEE != 0 { Some(amount(r)?) } else { None };
    let pegin = if features & KERNEL_PEGIN != 0 { Some(amount(r)?) } else { None };
    let mut pegouts = Vec::new();
    if features & KERNEL_PEGOUT != 0 {
        let n = r.len()?;
        for _ in 0..n {
            let value = amount(r)?;
            let script_pubkey = r.var_bytes()?.to_vec();
            if script_pubkey.is_empty() {
                return Err(DecodeError::Invalid("peg-out with an empty script"));
            }
            pegouts.push(PegOut { value, script_pubkey });
        }
    }
    let lock_height = if features & KERNEL_HEIGHT_LOCK != 0 {
        let h = core_varint(r)?;
        if h > i32::MAX as u64 {
            return Err(DecodeError::Invalid("MWEB lock height out of range"));
        }
        Some(h as i32)
    } else {
        None
    };
    if features & KERNEL_STEALTH_EXCESS != 0 {
        r.bytes(PUBKEY)?;
    }
    if features & KERNEL_EXTRA_DATA != 0 {
        r.var_bytes()?;
    }
    let excess = r.array()?;
    r.bytes(SIGNATURE)?;
    let raw = r.since(start).to_vec();
    let id = blake3(&raw);
    Ok(Kernel { features, fee, pegin, pegouts, lock_height, excess, id, raw })
}

/// The kernel id a peg-in output names (witness version 9, 32 bytes), if it is one.
pub fn pegin_kernel(script: &[u8]) -> Option<[u8; 32]> {
    match witness_program(script) {
        Some((PEGIN_VERSION, p)) if p.len() == 32 => p.try_into().ok(),
        _ => None,
    }
}

/// The header hash a HogAddr holds (witness version 8, 32 bytes), if it is one.
pub fn hog_addr(script: &[u8]) -> Option<[u8; 32]> {
    match witness_program(script) {
        Some((HOG_ADDR_VERSION, p)) if p.len() == 32 => p.try_into().ok(),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MwebError {
    #[error("MWEB block unreadable: {0}")]
    Decode(String),
    #[error("HogEx in a block without an MWEB block (or the reverse)")]
    Missing,
    #[error("HogEx not the last transaction (bad-hogex-position)")]
    Position,
    #[error("HogEx's first output is not a HogAddr (bad-hogex)")]
    HogAddr,
    #[error("HogAddr doesn't hold the MWEB header's hash (mweb-hash-mismatch)")]
    HashMismatch,
    #[error("peg-in output in the coinbase or HogEx (bad-tx-unexpected-pegin)")]
    UnexpectedPegin,
    #[error("HogEx inputs don't match the block's peg-ins (pegin-mismatch)")]
    PeginInputs,
    #[error("kernels' peg-ins don't match the peg-in outputs (PEGIN_MISMATCH)")]
    Pegins,
    #[error("kernels' peg-outs don't match the HogEx outputs (PEGOUT_MISMATCH)")]
    Pegouts,
    #[error("MWEB block height {got}, block height {want}")]
    Height { got: i32, want: u32 },
    #[error("HogEx amounts: {0}")]
    Amounts(String),
    #[error("MWEB roots: {0}")]
    Roots(String),
}

/// What [`check_block`] read: the extension block (None before MWEB began).
pub type Checked = Option<MwebBlock>;

/// The context-free MWEB checks of a block on an MWEB chain (see the module notes). A block
/// without a HogEx must carry nothing after its transactions; one with must carry exactly its
/// extension block, committed to by the HogAddr.
pub fn check_block(b: &Block) -> Result<Checked, MwebError> {
    let n = b.txs.len();
    let hogex_at = b.txs.iter().position(|t| t.hogex);
    let Some(hx) = hogex_at else {
        return if b.extra.is_empty() { Ok(None) } else { Err(MwebError::Missing) };
    };
    if hx != n - 1 || n < 2 {
        return Err(MwebError::Position);
    }
    let mw = match MwebBlock::parse_extra(&b.extra) {
        Ok(Some(mw)) => mw,
        Ok(None) => return Err(MwebError::Missing),
        Err(e) => return Err(MwebError::Decode(e.to_string())),
    };
    let hogex = &b.txs[hx];
    let held = hogex.outputs.first().and_then(|o| hog_addr(&o.script_pubkey)).ok_or(MwebError::HogAddr)?;
    if held != mw.header.hash {
        return Err(MwebError::HashMismatch);
    }
    // Peg-in outputs: none in the coinbase or the HogEx; the others, in block order.
    let has_pegin = |t: &Tx| t.outputs.iter().any(|o| pegin_kernel(&o.script_pubkey).is_some());
    if has_pegin(&b.txs[0]) || has_pegin(hogex) {
        return Err(MwebError::UnexpectedPegin);
    }
    let mut pegins: Vec<(OutPoint, u64, [u8; 32])> = Vec::new();
    for t in &b.txs[1..hx] {
        for (i, o) in t.outputs.iter().enumerate() {
            if let Some(k) = pegin_kernel(&o.script_pubkey) {
                pegins.push((OutPoint { txid: t.txid, vout: i as u32 }, o.value, k));
            }
        }
    }
    // The first HogEx spends only peg-ins; every later one first spends the HogEx before
    // (checked with the coins, in `check_hogex_amounts`).
    let skip = match hogex.inputs.len().checked_sub(pegins.len()) {
        Some(s @ (0 | 1)) => s,
        _ => return Err(MwebError::PeginInputs),
    };
    if hogex.inputs[skip..].iter().zip(&pegins).any(|(i, p)| i.prevout != p.0) {
        return Err(MwebError::PeginInputs);
    }
    // Kernels' peg-ins against the outputs (by kernel id, with the amount).
    let declared: Vec<([u8; 32], u64)> = mw.kernels.iter().filter_map(|k| k.pegin.map(|v| (k.id, v))).collect();
    let mut by_kernel = std::collections::HashMap::new();
    for (_, v, k) in &pegins {
        by_kernel.entry(*k).or_insert(*v); // as Core's unordered_map insert: the first stays
    }
    if declared.len() != by_kernel.len() || declared.iter().any(|(k, v)| by_kernel.get(k) != Some(v)) {
        return Err(MwebError::Pegins);
    }
    // Kernels' peg-outs against the HogEx's later outputs (a multiset of value and script).
    let mut want: Vec<(u64, &[u8])> = mw.kernels.iter().flat_map(|k| &k.pegouts).map(|p| (p.value, &p.script_pubkey[..])).collect();
    let mut got: Vec<(u64, &[u8])> = hogex.outputs[1..].iter().map(|o| (o.value, &o.script_pubkey[..])).collect();
    want.sort();
    got.sort();
    if want != got {
        return Err(MwebError::Pegouts);
    }
    // The kernels are the ones the header's kernel root names (an MMR over this block's kernels
    // alone, so it needs nothing else). Last, so the checks above keep their own reasons.
    check_kernel_root(&mw).map_err(|e| MwebError::Roots(e.to_string()))?;
    Ok(Some(mw))
}

/// The checks that need the block's height and the coins its HogEx spends (Core's
/// `MWEB::Node::ConnectBlock`): the extension block's height; the first input spends output 0
/// of the HogEx before (unless this is the first HogEx); the HogEx's fee is the extension
/// block's fees; its first output is the MWEB's amount before plus the supply change.
/// `spent` holds the value and whether it is the HogEx's first output of each coin the HogEx
/// spends, in input order.
pub fn check_hogex_amounts(b: &Block, mw: &MwebBlock, height: u32, spent: &[(u64, bool)], first_hogex: bool) -> Result<(), MwebError> {
    if mw.header.height < 0 || mw.header.height as u32 != height {
        return Err(MwebError::Height { got: mw.header.height, want: height });
    }
    let hogex = b.txs.last().ok_or(MwebError::Position)?;
    if spent.len() != hogex.inputs.len() {
        return Err(MwebError::Amounts("input count".into()));
    }
    let before = if first_hogex {
        0
    } else {
        match (spent.first(), hogex.inputs.first()) {
            (Some((v, true)), Some(i)) if i.prevout.vout == 0 => *v as i128,
            _ => return Err(MwebError::Amounts("first input doesn't spend the HogEx before (invalid-hogex-input)".into())),
        }
    };
    let ins: i128 = spent.iter().map(|(v, _)| *v as i128).sum();
    let outs: i128 = hogex.outputs.iter().map(|o| o.value as i128).sum();
    if ins - outs != mw.total_fee() {
        return Err(MwebError::Amounts(format!("fee {} vs MWEB fees {} (bad-txns-mweb-fee-mismatch)", ins - outs, mw.total_fee())));
    }
    if before + mw.supply_change() != hogex.outputs[0].value as i128 {
        return Err(MwebError::Amounts(format!("HogAddr holds {}, expected {} (mweb-amount-mismatch)", hogex.outputs[0].value, before + mw.supply_change())));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_like_core() {
        // Core's VARINT: 0 -> 00, 127 -> 7f, 128 -> 80 00, 255 -> 80 7f, 16511 -> ff 7f.
        for (bytes, v) in [(&[0x00][..], 0u64), (&[0x7f], 127), (&[0x80, 0x00], 128), (&[0x80, 0x7f], 255), (&[0xff, 0x7f], 16511), (&[0x82, 0xfe, 0x7f], 65535)] {
            assert_eq!(core_varint(&mut Reader::new(bytes)).unwrap(), v, "{bytes:02x?}");
        }
    }

    #[test]
    fn script_kinds() {
        let mut s = vec![0x58, 32];
        s.extend([7u8; 32]);
        assert_eq!(hog_addr(&s), Some([7; 32]));
        assert_eq!(pegin_kernel(&s), None);
        s[0] = 0x59;
        assert_eq!(pegin_kernel(&s), Some([7; 32]));
    }

    /// Litecoin mainnet block 2,844,114: one MWEB kernel with a peg-in and a peg-out.
    fn real() -> Block {
        let raw = hex::decode(include_str!("../testdata/ltc-2844114.hex").trim()).unwrap();
        Block::parse_with(&raw, &crate::Format::LITECOIN).unwrap()
    }

    #[test]
    fn real_block_checks() {
        let b = real();
        let mw = check_block(&b).unwrap().unwrap();
        assert_eq!(mw.header.height, 2_844_114);
        assert_eq!(mw.kernels.len(), 1);
        assert!(mw.kernels[0].pegin.is_some() && mw.kernels[0].pegouts.len() == 1);
        assert!(crate::params::check_block_body(&crate::params::LITECOIN_MAIN, &b).is_ok());
        // The HogEx amounts, with the value of the HogEx before worked back from this one.
        let hogex = b.txs.last().unwrap();
        let pegin = mw.pegin_total() as u64;
        let before = (hogex.outputs[0].value as i128 - mw.supply_change()) as u64;
        let spent: Vec<(u64, bool)> = std::iter::once((before, true)).chain(std::iter::repeat((pegin, false))).take(hogex.inputs.len()).collect();
        assert_eq!(hogex.inputs.len(), 2);
        check_hogex_amounts(&b, &mw, 2_844_114, &spent, false).unwrap();
        assert!(matches!(check_hogex_amounts(&b, &mw, 2_844_115, &spent, false), Err(MwebError::Height { .. })));
        let mut more = spent.clone();
        more[0].0 += 1;
        assert!(matches!(check_hogex_amounts(&b, &mw, 2_844_114, &more, false), Err(MwebError::Amounts(_))));
        let mut not_hogex = spent.clone();
        not_hogex[0].1 = false;
        assert!(matches!(check_hogex_amounts(&b, &mw, 2_844_114, &not_hogex, false), Err(MwebError::Amounts(_))));
    }

    #[test]
    fn damaged_copies_fail() {
        let good = real();
        // A changed byte in the header: the HogAddr no longer matches.
        let mut b = good.clone();
        b.extra[5] ^= 1;
        assert_eq!(check_block(&b).unwrap_err(), MwebError::HashMismatch);
        // A changed byte in a kernel's peg-out amount area or anywhere in the body: the kernel
        // id or the peg-ins/peg-outs no longer line up, or the bytes don't read.
        let mut b = good.clone();
        let n = b.extra.len();
        b.extra[n - 70] ^= 0x80;
        assert!(check_block(&b).is_err());
        // Cut, padded, or left out.
        let mut b = good.clone();
        b.extra.truncate(n - 1);
        assert!(matches!(check_block(&b), Err(MwebError::Decode(_))));
        let mut b = good.clone();
        b.extra.push(0);
        assert!(matches!(check_block(&b), Err(MwebError::Decode(_))));
        let mut b = good.clone();
        b.extra.clear();
        assert!(check_block(&b).is_err());
        let mut b = good.clone();
        b.extra = vec![0];
        assert_eq!(check_block(&b).unwrap_err(), MwebError::Missing);
        // A HogEx that isn't last.
        let mut b = good.clone();
        let n = b.txs.len();
        b.txs.swap(n - 1, n - 2);
        assert_eq!(check_block(&b).unwrap_err(), MwebError::Position);
        // Bytes after a block without a HogEx.
        let mut b = good.clone();
        b.txs.pop();
        assert_eq!(check_block(&b).unwrap_err(), MwebError::Missing);
        // A peg-out the kernel doesn't declare.
        let mut b = good;
        b.txs.last_mut().unwrap().outputs[1].value += 1;
        assert_eq!(check_block(&b).unwrap_err(), MwebError::Pegouts);
    }

    #[test]
    fn empty_marker() {
        assert_eq!(MwebBlock::parse_extra(&[0]).unwrap(), None);
        assert!(MwebBlock::parse_extra(&[0, 0]).is_err());
        assert!(MwebBlock::parse_extra(&[2]).is_err());
    }
}

// ---------------------------------------------------------------------------------------------
// The header's MMR roots (libmw `mmr::`, `CoinsViewCache::ApplyBlock`)
// ---------------------------------------------------------------------------------------------
//
// The MWEB header commits to its block's body and the MWEB coin set by three roots:
// - kernel_root: an MMR over this block's kernels only (libmw builds it fresh for each block),
//   kernel_mmr_size kernels; leaf data = the kernel's bytes;
// - output_root: an MMR over every MWEB output ever made, in order (spent ones stay in it),
//   output_mmr_size leaves; leaf data = the output's id;
// - leafset_root: BLAKE3 of the leafset, one bit per output leaf (1 = unspent, most significant
//   bit first), (leaves + 7) / 8 bytes.
// Leaf hash = BLAKE3(position u64 LE, data as a Core byte vector: compact size + bytes); parent
// hash = BLAKE3(position u64 LE, left, right); the root bags the peaks right to left, each step
// BLAKE3(node count u64 LE, peak, bagged so far). Positions count every node (2 i - popcount(i)
// for leaf i). A body that matches these roots is the one the header (so the proof of work) names.

fn compact_size(n: usize, out: &mut Vec<u8>) {
    match n {
        0..=0xfc => out.push(n as u8),
        0xfd..=0xffff => {
            out.push(0xfd);
            out.extend_from_slice(&(n as u16).to_le_bytes());
        }
        0x1_0000..=0xffff_ffff => {
            out.push(0xfe);
            out.extend_from_slice(&(n as u32).to_le_bytes());
        }
        _ => {
            out.push(0xff);
            out.extend_from_slice(&(n as u64).to_le_bytes());
        }
    }
}

fn mmr_leaf(pos: u64, data: &[u8]) -> [u8; 32] {
    let mut v = Vec::with_capacity(8 + 9 + data.len());
    v.extend_from_slice(&pos.to_le_bytes());
    compact_size(data.len(), &mut v);
    v.extend_from_slice(data);
    blake3(&v)
}

fn mmr_parent(pos: u64, left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut v = [0u8; 72];
    v[..8].copy_from_slice(&pos.to_le_bytes());
    v[8..40].copy_from_slice(left);
    v[40..].copy_from_slice(right);
    blake3(&v)
}

/// An append-only MMR kept as its peaks (all a root and the next append need).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mmr {
    pub leaves: u64,
    /// (height, hash), left to right.
    pub peaks: Vec<(u32, [u8; 32])>,
}

impl Mmr {
    /// Every node so far (the next node's position).
    pub fn nodes(&self) -> u64 {
        2 * self.leaves - self.leaves.count_ones() as u64
    }

    pub fn push(&mut self, data: &[u8]) {
        let mut pos = self.nodes();
        let mut h = mmr_leaf(pos, data);
        let mut height = 0u32;
        while let Some(&(ph, left)) = self.peaks.last() {
            if ph != height {
                break;
            }
            self.peaks.pop();
            pos += 1;
            h = mmr_parent(pos, &left, &h);
            height += 1;
        }
        self.peaks.push((height, h));
        self.leaves += 1;
    }

    /// The root (all zero when empty, as libmw's default hash).
    pub fn root(&self) -> [u8; 32] {
        let n = self.nodes();
        let mut it = self.peaks.iter().rev();
        let Some(&(_, mut acc)) = it.next() else { return [0; 32] };
        for (_, peak) in it {
            acc = mmr_parent(n, peak, &acc);
        }
        acc
    }
}

/// Where the unspent MWEB outputs are kept (id -> leaf index): a map in memory, or a store.
pub trait Unspent {
    /// Take an unspent output out; None if it isn't there.
    fn take(&mut self, id: &[u8; 32]) -> Option<u64>;
    fn put(&mut self, id: [u8; 32], leaf: u64);
}

impl Unspent for std::collections::HashMap<[u8; 32], u64> {
    fn take(&mut self, id: &[u8; 32]) -> Option<u64> {
        self.remove(id)
    }
    fn put(&mut self, id: [u8; 32], leaf: u64) {
        self.insert(id, leaf);
    }
}

/// The MWEB coin-set state the output and leafset roots commit to, all in memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MwebState {
    pub roots: Roots,
    /// Unspent output id -> its leaf index.
    pub unspent: std::collections::HashMap<[u8; 32], u64>,
}

/// The output MMR and the leafset: the part of the state besides the unspent outputs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roots {
    pub outputs: Mmr,
    /// One bit per output leaf, 1 = unspent, most significant bit first ((leaves + 7) / 8 bytes).
    pub leafset: Vec<u8>,
}

/// What [`Roots::apply`] changed, to take the block back off ([`Roots::undo`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MwebUndo {
    pub outputs_before: Mmr,
    /// The outputs it added (their leaves follow `outputs_before.leaves`).
    pub added: Vec<[u8; 32]>,
    /// The outputs it spent, with their leaves.
    pub spent: Vec<([u8; 32], u64)>,
}

/// A body that doesn't match its header's roots (or spends an output that isn't unspent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootsError {
    KernelRoot,
    KernelCount,
    OutputRoot,
    OutputCount,
    LeafsetRoot,
    Missing([u8; 32]),
}

impl std::fmt::Display for RootsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RootsError::KernelRoot => write!(f, "the kernels don't match the MWEB header's kernel root"),
            RootsError::KernelCount => write!(f, "the kernel count isn't the MWEB header's kernel MMR size"),
            RootsError::OutputRoot => write!(f, "the outputs don't match the MWEB header's output root"),
            RootsError::OutputCount => write!(f, "the output count isn't the MWEB header's output MMR size"),
            RootsError::LeafsetRoot => write!(f, "the unspent outputs don't match the MWEB header's leafset root"),
            RootsError::Missing(id) => write!(f, "an MWEB input spends output {} that isn't unspent", hex::encode(id)),
        }
    }
}

/// The kernel root check alone: needs nothing but the block.
pub fn check_kernel_root(mw: &MwebBlock) -> Result<(), RootsError> {
    if mw.header.kernel_mmr_size != mw.kernels.len() as u64 {
        return Err(RootsError::KernelCount);
    }
    let mut k = Mmr::default();
    for x in &mw.kernels {
        k.push(&x.raw);
    }
    if k.root() != mw.header.kernel_root {
        return Err(RootsError::KernelRoot);
    }
    Ok(())
}

impl Roots {
    fn set(&mut self, leaf: u64, on: bool) {
        let (i, bit) = ((leaf / 8) as usize, 0x80u8 >> (leaf % 8));
        if self.leafset.len() <= i {
            self.leafset.resize(i + 1, 0);
        }
        if on {
            self.leafset[i] |= bit;
        } else {
            self.leafset[i] &= !bit;
        }
    }

    pub fn leafset_root(&self) -> [u8; 32] {
        let n = self.outputs.leaves.div_ceil(8) as usize;
        if self.leafset.len() == n {
            return blake3(&self.leafset);
        }
        let mut b = self.leafset.clone();
        b.resize(n, 0);
        blake3(&b)
    }

    /// Connect one extension block (libmw `CoinsViewCache::ApplyBlock`): the kernels against the
    /// kernel root, outputs added, inputs spent, then the output count, output root and leafset
    /// root. On an error everything is as it was.
    pub fn apply<U: Unspent>(&mut self, unspent: &mut U, mw: &MwebBlock) -> Result<MwebUndo, RootsError> {
        check_kernel_root(mw)?;
        let mut undo = MwebUndo { outputs_before: self.outputs.clone(), added: Vec::with_capacity(mw.outputs.len()), spent: Vec::with_capacity(mw.inputs.len()) };
        for o in &mw.outputs {
            let leaf = self.outputs.leaves;
            self.outputs.push(&o.id);
            self.set(leaf, true);
            unspent.put(o.id, leaf);
            undo.added.push(o.id);
        }
        let mut fail = None;
        for i in &mw.inputs {
            match unspent.take(&i.output_id) {
                Some(leaf) => {
                    self.set(leaf, false);
                    undo.spent.push((i.output_id, leaf));
                }
                None => {
                    fail = Some(RootsError::Missing(i.output_id));
                    break;
                }
            }
        }
        let h = &mw.header;
        let fail = fail.or(if h.output_mmr_size != self.outputs.leaves {
            Some(RootsError::OutputCount)
        } else if h.output_root != self.outputs.root() {
            Some(RootsError::OutputRoot)
        } else if h.leafset_root != self.leafset_root() {
            Some(RootsError::LeafsetRoot)
        } else {
            None
        });
        match fail {
            Some(e) => {
                self.undo(unspent, undo);
                Err(e)
            }
            None => Ok(undo),
        }
    }

    /// Take a block back off: its spends back in, its outputs out.
    pub fn undo<U: Unspent>(&mut self, unspent: &mut U, u: MwebUndo) {
        for (id, leaf) in u.spent {
            unspent.put(id, leaf);
            self.set(leaf, true);
        }
        let first = u.outputs_before.leaves;
        for (k, id) in u.added.iter().enumerate() {
            unspent.take(id);
            self.set(first + k as u64, false);
        }
        self.outputs = u.outputs_before;
        let n = self.outputs.leaves;
        self.leafset.truncate(n.div_ceil(8) as usize);
        if n % 8 != 0 {
            if let Some(b) = self.leafset.last_mut() {
                *b &= !(0xffu8 >> (n % 8));
            }
        }
    }
}

impl MwebState {
    /// The roots a body makes on top of this state (what its header must carry): kernel root,
    /// output MMR size, output root, leafset root. A spend of an output that isn't there is left out.
    pub fn roots_after(&self, mw: &MwebBlock) -> ([u8; 32], u64, [u8; 32], [u8; 32]) {
        let mut k = Mmr::default();
        mw.kernels.iter().for_each(|x| k.push(&x.raw));
        let mut after = self.clone();
        for o in &mw.outputs {
            let leaf = after.roots.outputs.leaves;
            after.roots.outputs.push(&o.id);
            after.roots.set(leaf, true);
            after.unspent.insert(o.id, leaf);
        }
        for i in &mw.inputs {
            if let Some(leaf) = after.unspent.remove(&i.output_id) {
                after.roots.set(leaf, false);
            }
        }
        (k.root(), after.roots.outputs.leaves, after.roots.outputs.root(), after.roots.leafset_root())
    }

    pub fn apply(&mut self, mw: &MwebBlock) -> Result<MwebUndo, RootsError> {
        self.roots.apply(&mut self.unspent, mw)
    }
    pub fn undo(&mut self, u: MwebUndo) {
        self.roots.undo(&mut self.unspent, u)
    }
}

/// The first MWEB height of a chain (no extension block exists under it): Litecoin 2,265,984,
/// testnet4 2,215,584, Junkcoin 1,165,000.
pub fn first_height(key: &str) -> Option<u32> {
    match key {
        "ltc" => Some(2_265_984),
        "ltctest" => Some(2_215_584),
        "jkc" => Some(1_165_000),
        _ => None,
    }
}

#[cfg(test)]
mod roots_tests {
    use super::*;

    #[test]
    fn mmr_roots_are_libmws() {
        // libmw test/tests/mmr/Test_MMR.cpp.
        let mut m = Mmr::default();
        for leaf in [[0u8, 1, 2], [1, 2, 3], [2, 3, 4], [3, 4, 5]] {
            m.push(&leaf);
        }
        assert_eq!((m.leaves, m.nodes()), (4, 7));
        assert_eq!(hex::encode(m.root()), "9ab6e3c4a8594b9846b39b6beefe8f704c1de720f28426ddf3898bd4f8d6e45f");
        let four = m.clone();
        m.push(&[4, 5, 6]);
        assert_eq!((m.leaves, m.nodes()), (5, 8));
        assert_eq!(hex::encode(m.root()), "376ef1612abbb461ab78f317569c9a19d054f2c928c79410d50403564b91c5f7");
        assert_ne!(four.root(), m.root());
        assert_eq!(Mmr::default().root(), [0; 32]);
    }

    fn kernel(n: u8) -> Kernel {
        Kernel { features: 0, fee: None, pegin: None, pegouts: vec![], lock_height: None, excess: [n; COMMITMENT], id: [n; 32], raw: vec![n, n, n] }
    }
    fn output(n: u8) -> Output {
        Output { commitment: [n; COMMITMENT], receiver_pubkey: [n; PUBKEY], features: 0, view_tag: None, id: [n; 32], stealth: None }
    }
    fn input(n: u8) -> Input {
        Input { features: 0, output_id: [n; 32], commitment: [n; COMMITMENT] }
    }
    /// A block with these outputs, inputs and kernels and the roots they make on `st`.
    fn block(st: &MwebState, outs: &[u8], ins: &[u8], ks: &[u8]) -> MwebBlock {
        let mut mw = MwebBlock {
            header: Header { height: 1, output_root: [0; 32], kernel_root: [0; 32], leafset_root: [0; 32], kernel_offset: [0; 32], stealth_offset: [0; 32], output_mmr_size: 0, kernel_mmr_size: ks.len() as u64, hash: [0; 32] },
            inputs: ins.iter().map(|&n| input(n)).collect(),
            outputs: outs.iter().map(|&n| output(n)).collect(),
            kernels: ks.iter().map(|&n| kernel(n)).collect(),
        };
        let mut k = Mmr::default();
        mw.kernels.iter().for_each(|x| k.push(&x.raw));
        mw.header.kernel_root = k.root();
        let mut after = st.clone();
        for o in &mw.outputs {
            let leaf = after.roots.outputs.leaves;
            after.roots.outputs.push(&o.id);
            after.roots.set(leaf, true);
            after.unspent.insert(o.id, leaf);
        }
        for i in &mw.inputs {
            if let Some(leaf) = after.unspent.remove(&i.output_id) {
                after.roots.set(leaf, false);
            }
        }
        mw.header.output_mmr_size = after.roots.outputs.leaves;
        mw.header.output_root = after.roots.outputs.root();
        mw.header.leafset_root = after.roots.leafset_root();
        mw
    }

    #[test]
    fn a_body_must_match_its_roots_and_comes_off_cleanly() {
        let mut st = MwebState::default();
        let b1 = block(&st, &[1, 2, 3], &[], &[10]);
        let u1 = st.apply(&b1).unwrap();
        let after1 = st.clone();
        // Spends 2, adds 4 and 5 (leafset 1 0 1 1 1).
        let b2 = block(&st, &[4, 5], &[2], &[11, 12]);
        let u2 = st.apply(&b2).unwrap();
        assert_eq!((st.roots.outputs.leaves, st.unspent.len(), st.roots.leafset.clone()), (5, 4, vec![0b1011_1000]));
        st.undo(u2);
        assert_eq!(st, after1);
        st.undo(u1);
        assert_eq!(st, MwebState::default());
        st.apply(&b1).unwrap();
        // Each kind of damage is caught and leaves the state as it was.
        let mut cases: Vec<(MwebBlock, RootsError)> = Vec::new();
        let mut x = b2.clone();
        x.outputs[0].id = [9; 32]; // an output swapped
        cases.push((x, RootsError::OutputRoot));
        let mut x = b2.clone();
        x.outputs.pop(); // an output cut
        cases.push((x, RootsError::OutputCount));
        let mut x = b2.clone();
        x.inputs[0] = input(3); // a different coin spent
        cases.push((x, RootsError::LeafsetRoot));
        let mut x = b2.clone();
        x.inputs[0] = input(7); // a coin that isn't there
        cases.push((x, RootsError::Missing([7; 32])));
        let mut x = b2.clone();
        x.kernels[1].raw = vec![0]; // a kernel changed
        cases.push((x, RootsError::KernelRoot));
        let mut x = b2.clone();
        x.kernels.pop(); // a kernel cut
        cases.push((x, RootsError::KernelCount));
        for (x, want) in cases {
            assert_eq!(st.apply(&x).unwrap_err(), want);
            assert_eq!(st, after1, "{want}");
        }
        st.apply(&b2).unwrap();
    }
}
