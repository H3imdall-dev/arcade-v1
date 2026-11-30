//! Litecoin MWEB transactions, spend side (docs/MWEB.md "Wallet", steps 3 and 4): MWEB to MWEB
//! sends, peg-ins (canonical LTC into MWEB) and peg-outs (MWEB back to a canonical address).
//!
//! Made as Litecoin Core 0.21's libmw makes them (`libmw/src/wallet/TxBuilder.cpp`,
//! `models/tx/{Output,Input,Kernel}.cpp`): each output with its stealth keys, a Bulletproof that
//! commits to the output message and the sender's signature; each input signed with the
//! aggregate of a fresh key and the coin's key; one kernel with the fee, the peg-in amount or the
//! peg-outs and a stealth excess, signed; the kernel offset and stealth offset so the sums close.
//! The proofs and signatures come from Litecoin's own secp256k1-zkp ([`mweb_zkp`]).
//!
//! The hashes are BLAKE3 with no tag where libmw's `Hasher()` has none, and the tagged ones of
//! [`crate::mweb`] where it has one.

use crate::keys::{KeyError, XPriv, HARDENED};
use crate::mweb::{blind_switch, commit, from_hash, hash, mul, Keychain, Owned};
use num_bigint::BigUint;
use secp256k1::{PublicKey, Scalar, SecretKey, SECP256K1};

/// Weight (libmw consensus/Params.h): a standard output, a kernel with a stealth excess, and the
/// bytes of extra data (a peg-out's script) per unit.
pub const OUTPUT_WEIGHT: u64 = 18;
pub const KERNEL_WEIGHT: u64 = 3;
pub const BYTES_PER_WEIGHT: u64 = 42;
/// Litecoin Core's MWEB fee: 100 litoshis per unit of weight (policy/feerate.cpp BASE_MWEB_FEE).
pub const FEE_PER_WEIGHT: u64 = 100;
/// A peg-out's coin can be spent this many blocks after the HogEx pays it.
pub const PEGOUT_MATURITY: u32 = 6;

const KERNEL_FEE: u8 = 0x01;
const KERNEL_PEGIN: u8 = 0x02;
const KERNEL_PEGOUT: u8 = 0x04;
const KERNEL_STEALTH: u8 = 0x10;
const OUTPUT_STANDARD: u8 = 0x01;
const INPUT_STEALTH: u8 = 0x01;

/// BLAKE3 with no tag (libmw `Hasher()` / `Hashed`).
fn plain(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    for p in parts {
        h.update(p);
    }
    *h.finalize().as_bytes()
}

fn random_key() -> SecretKey {
    loop {
        if let Ok(k) = SecretKey::from_slice(&mweb_zkp::random32()) {
            return k;
        }
    }
}

fn pubkey(k: &SecretKey) -> PublicKey {
    PublicKey::from_secret_key(SECP256K1, k)
}

/// A sum of scalars mod the curve order (libmw's Blinds / SecretKeys).
#[derive(Default)]
struct Sum(BigUint);

fn order() -> BigUint {
    BigUint::parse_bytes(b"FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141", 16).unwrap()
}

impl Sum {
    fn add(&mut self, k: &SecretKey) {
        self.0 = (&self.0 + BigUint::from_bytes_be(&k.secret_bytes())) % order();
    }
    fn sub(&mut self, k: &SecretKey) {
        let n = order();
        self.0 = (&self.0 + &n - BigUint::from_bytes_be(&k.secret_bytes()) % &n) % &n;
    }
    fn key(&self) -> Result<SecretKey, String> {
        let b = self.0.to_bytes_be();
        let mut o = [0u8; 32];
        o[32 - b.len()..].copy_from_slice(&b);
        SecretKey::from_slice(&o).map_err(|_| "a sum of keys came to zero; try again".to_string())
    }
}

/// Bitcoin Core's VARINT (MSB base-128), as libmw writes kernel amounts.
fn core_varint(mut n: u64, out: &mut Vec<u8>) {
    let mut tmp = Vec::with_capacity(10);
    loop {
        tmp.push((n & 0x7f) as u8 | if tmp.is_empty() { 0 } else { 0x80 });
        if n <= 0x7f {
            break;
        }
        n = (n >> 7) - 1;
    }
    tmp.reverse();
    out.extend_from_slice(&tmp);
}

fn compact(n: usize, out: &mut Vec<u8>) {
    arcade_chain::encode::write_varint(out, n as u64);
}

/// The spend side of an MWEB wallet: its keychain and the spend secret b.
pub struct Spender {
    keys: Keychain,
    spend: SecretKey,
}

/// One of the wallet's MWEB coins, ready to spend.
#[derive(Clone)]
pub struct Coin {
    pub output_id: [u8; 32],
    pub value: u64,
    pub index: u32,
    /// The output's commitment (its switch blind's).
    pub commitment: [u8; 33],
    blind: SecretKey,
    key: SecretKey,
}

/// An MWEB recipient: a stealth address (A, B) and the amount.
#[derive(Clone, Debug)]
pub struct Recipient {
    pub scan: PublicKey,
    pub spend: PublicKey,
    pub value: u64,
}

/// A peg-out: litoshis to a canonical script, paid by the HogEx.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PegOut {
    pub value: u64,
    pub script: Vec<u8>,
}

/// A built MWEB transaction (libmw mw::Transaction), with what the wallet keeps of it.
#[derive(Clone, Debug)]
pub struct Built {
    /// mw::Transaction's bytes: what a canonical transaction carries after its MWEB flag.
    pub mweb: Vec<u8>,
    /// The kernel's id: what a peg-in output names, and an MWEB-only transaction's txid.
    pub kernel_id: [u8; 32],
    pub fee: u64,
    /// The ids of the outputs, in the recipients' order.
    pub outputs: Vec<[u8; 32]>,
    /// The output ids the inputs spend.
    pub spends: Vec<[u8; 32]>,
}

impl Spender {
    /// The MWEB keys of a BIP39 seed (m/1000'/0' scan, m/1000'/1' spend; [`Keychain::from_seed`]).
    pub fn from_seed(seed: &[u8]) -> Result<Spender, KeyError> {
        let m = XPriv::master(seed)?.derive(&[1000 | HARDENED])?;
        let (scan, spend) = (m.child(HARDENED)?.key, m.child(1 | HARDENED)?.key);
        Ok(Spender { keys: Keychain::view_only(scan, pubkey(&spend)), spend })
    }

    /// Litecoin Core's keys of a legacy wallet's HD seed (m/0'/100'/0' and /1'), for its tests.
    pub fn from_core_seed(seed: &[u8]) -> Result<Spender, KeyError> {
        let m = XPriv::master(seed)?.derive(&[HARDENED, 100 | HARDENED])?;
        let (scan, spend) = (m.child(HARDENED)?.key, m.child(1 | HARDENED)?.key);
        Ok(Spender { keys: Keychain::view_only(scan, pubkey(&spend)), spend })
    }

    pub fn keychain(&self) -> &Keychain {
        &self.keys
    }

    /// The coin of an output the keychain rewound: its switch blind, and its key
    /// (b + m_i)·H('O', t), which must be the output's receiver key.
    pub fn coin(&self, out: &arcade_chain::mweb::Output, owned: &Owned) -> Option<Coin> {
        let t = owned.shared;
        let blind = blind_switch(&from_hash(hash(b'B', &[&t])), owned.value)?;
        let m_i = from_hash(hash(b'A', &[&owned.index.to_le_bytes(), &self.keys.scan_secret().secret_bytes()]));
        let b_i = self.spend.add_tweak(&Scalar::from(m_i)).ok()?;
        let key = b_i.mul_tweak(&Scalar::from(from_hash(hash(b'O', &[&t])))).ok()?;
        if pubkey(&key).serialize() != out.receiver_pubkey || commit(&blind, owned.value)? != out.commitment {
            return None;
        }
        Some(Coin { output_id: out.id, value: owned.value, index: owned.index, commitment: out.commitment, blind, key })
    }

    /// A recipient paying this wallet's own subaddress `index` (change 0, peg-in 1).
    pub fn own(&self, index: u32, value: u64) -> Option<Recipient> {
        let (scan, spend) = self.keys.subaddress(index)?;
        Some(Recipient { scan, spend, value })
    }
}

/// The serialized size of a canonical output paying `script` (what a peg-out adds to the HogEx).
pub fn pegout_bytes(pegouts: &[PegOut]) -> u64 {
    pegouts.iter().map(|p| 8 + if p.script.len() < 0xfd { 1 } else { 3 } + p.script.len() as u64).sum()
}

/// The MWEB weight of a transaction with `outputs` outputs and these peg-outs (inputs weigh nothing).
pub fn weight(outputs: usize, pegouts: &[PegOut]) -> u64 {
    OUTPUT_WEIGHT * outputs as u64 + KERNEL_WEIGHT + pegouts.iter().map(|p| (p.script.len() as u64).div_ceil(BYTES_PER_WEIGHT)).sum::<u64>()
}

/// Core's wallet fee for the MWEB side (txassembler.cpp): 100 per weight, plus the peg-outs'
/// canonical bytes at `per_kb` litoshis per 1,000 bytes (CFeeRate::GetFee, at least 1 when there are bytes).
pub fn fee(outputs: usize, pegouts: &[PegOut], per_kb: u64) -> u64 {
    let bytes = pegout_bytes(pegouts);
    let byte_fee = if bytes == 0 { 0 } else { (per_kb * bytes / 1000).max(1) };
    weight(outputs, pegouts) * FEE_PER_WEIGHT + byte_fee
}

/// libmw Output::Create: the output's bytes, its id and its switch blind.
fn output(sender: &SecretKey, to: &Recipient) -> Result<(Vec<u8>, [u8; 32], SecretKey), String> {
    let (a, b, v) = (&to.scan, &to.spend, to.value);
    let n: [u8; 16] = hash(b'N', &[&sender.secret_bytes()])[..16].try_into().unwrap();
    let s = from_hash(hash(b'S', &[&a.serialize(), &b.serialize(), &v.to_le_bytes(), &n]));
    let sa = mul(a, &s).ok_or("bad address key")?.serialize();
    let t = from_hash(hash(b'D', &[&sa])).secret_bytes();
    let ko = mul(b, &from_hash(hash(b'O', &[&t]))).ok_or("bad address key")?;
    let ke = mul(b, &s).ok_or("bad address key")?;
    let blind = blind_switch(&from_hash(hash(b'B', &[&t])), v).ok_or("blind")?;
    let vmask = hash(b'Y', &[&t]);
    let nmask = hash(b'X', &[&t]);
    let mut mv = v.to_le_bytes();
    mv.iter_mut().zip(vmask).for_each(|(x, m)| *x ^= m);
    let mut mn = n;
    mn.iter_mut().zip(nmask).for_each(|(x, m)| *x ^= m);
    let commitment = commit(&blind, v).ok_or("commitment")?;
    let ks = pubkey(sender).serialize();
    let mut message = vec![OUTPUT_STANDARD];
    message.extend_from_slice(&ke.serialize());
    message.push(hash(b'T', &[&sa])[0]);
    message.extend_from_slice(&mv);
    message.extend_from_slice(&mn);
    let proof = mweb_zkp::prove(v, &blind.secret_bytes(), &mweb_zkp::random32(), &mweb_zkp::random32(), &message).ok_or("range proof")?;
    let (mh, ph) = (plain(&[&message]), plain(&[&proof]));
    let sig = mweb_zkp::sign(&sender.secret_bytes(), &plain(&[&commitment, &ks, &ko.serialize(), &mh, &ph])).ok_or("output signature")?;
    let id = plain(&[&commitment, &ks, &ko.serialize(), &mh, &ph, &sig]);
    let mut bytes = Vec::with_capacity(33 * 3 + message.len() + proof.len() + 64);
    bytes.extend_from_slice(&commitment);
    bytes.extend_from_slice(&ks);
    bytes.extend_from_slice(&ko.serialize());
    bytes.extend_from_slice(&message);
    bytes.extend_from_slice(&proof);
    bytes.extend_from_slice(&sig);
    Ok((bytes, id, blind))
}

/// libmw Input::Create with a stealth key: signed by k_i + H(K_i ‖ K_o)·k_o.
fn input(c: &Coin, eph: &SecretKey) -> Result<Vec<u8>, String> {
    let (ki, ko) = (pubkey(eph).serialize(), pubkey(&c.key).serialize());
    let key_hash = from_hash(plain(&[&ki, &ko]));
    let sig_key = c.key.mul_tweak(&Scalar::from(key_hash)).and_then(|k| k.add_tweak(&Scalar::from(*eph))).map_err(|_| "input key")?;
    let sig = mweb_zkp::sign(&sig_key.secret_bytes(), &plain(&[&[INPUT_STEALTH], &c.output_id])).ok_or("input signature")?;
    let mut bytes = vec![INPUT_STEALTH];
    bytes.extend_from_slice(&c.output_id);
    bytes.extend_from_slice(&c.commitment);
    bytes.extend_from_slice(&ko);
    bytes.extend_from_slice(&ki);
    bytes.extend_from_slice(&sig);
    Ok(bytes)
}

/// libmw Kernel::Create with a stealth excess: its bytes.
fn kernel(blind: &SecretKey, stealth: &SecretKey, fee: u64, pegin: Option<u64>, pegouts: &[PegOut]) -> Result<Vec<u8>, String> {
    let features = KERNEL_FEE | KERNEL_STEALTH | if pegin.is_some() { KERNEL_PEGIN } else { 0 } | if pegouts.is_empty() { 0 } else { KERNEL_PEGOUT };
    let excess = commit(blind, 0).ok_or("kernel excess")?;
    let stealth_excess = pubkey(stealth).serialize();
    let mut fields = Vec::new();
    core_varint(fee, &mut fields);
    if let Some(p) = pegin {
        core_varint(p, &mut fields);
    }
    if !pegouts.is_empty() {
        compact(pegouts.len(), &mut fields);
        for p in pegouts {
            core_varint(p.value, &mut fields);
            compact(p.script.len(), &mut fields);
            fields.extend_from_slice(&p.script);
        }
    }
    let msg = plain(&[&[features], &excess, &fields, &stealth_excess]);
    let h = from_hash(plain(&[&pubkey(blind).serialize(), &stealth_excess]));
    let sig_key = blind.mul_tweak(&Scalar::from(h)).and_then(|k| k.add_tweak(&Scalar::from(*stealth))).map_err(|_| "kernel key")?;
    let sig = mweb_zkp::sign(&sig_key.secret_bytes(), &msg).ok_or("kernel signature")?;
    let mut bytes = vec![features];
    bytes.extend_from_slice(&fields);
    bytes.extend_from_slice(&stealth_excess);
    bytes.extend_from_slice(&excess);
    bytes.extend_from_slice(&sig);
    Ok(bytes)
}

/// libmw TxBuilder::BuildTx: spend `inputs` (and `pegin` litoshis from the canonical side) to
/// `recipients` and `pegouts`, paying `fee` in the kernel. The amounts must add up exactly.
pub fn build(inputs: &[Coin], recipients: &[Recipient], pegouts: &[PegOut], pegin: Option<u64>, fee: u64) -> Result<Built, String> {
    let ins: u128 = inputs.iter().map(|c| c.value as u128).sum::<u128>() + pegin.unwrap_or(0) as u128;
    let outs: u128 = recipients.iter().map(|r| r.value as u128).sum::<u128>() + pegouts.iter().map(|p| p.value as u128).sum::<u128>() + fee as u128;
    if ins != outs {
        return Err(format!("the amounts don't add up: {ins} in, {outs} out with the fee"));
    }
    if recipients.is_empty() && pegouts.is_empty() {
        return Err("nothing to send".into());
    }
    if pegouts.iter().any(|p| p.script.is_empty()) {
        return Err("a peg-out needs a script".into());
    }
    let (mut blinds, mut keys) = (Sum::default(), Sum::default());
    let mut in_bytes = Vec::new();
    for c in inputs {
        let eph = random_key();
        in_bytes.push(input(c, &eph)?);
        blinds.sub(&c.blind);
        keys.add(&eph);
        keys.sub(&c.key);
    }
    let (mut out_bytes, mut ids) = (Vec::new(), Vec::new());
    for r in recipients {
        let sender = random_key();
        let (bytes, id, blind) = output(&sender, r)?;
        out_bytes.push(bytes);
        ids.push(id);
        blinds.add(&blind);
        keys.add(&sender);
    }
    // sum(output blinds) - sum(input blinds) = kernel offset + kernel blind.
    let offset = random_key();
    blinds.sub(&offset);
    let kernel_blind = blinds.key()?;
    let stealth_blind = random_key();
    let k = kernel(&kernel_blind, &stealth_blind, fee, pegin, pegouts)?;
    keys.sub(&stealth_blind);
    let stealth_offset = keys.key()?;
    // Libmw sorts the body (and Core refuses one that isn't): inputs and outputs by output id.
    let mut in_sorted: Vec<(&[u8; 32], &Vec<u8>)> = inputs.iter().map(|c| &c.output_id).zip(&in_bytes).collect();
    in_sorted.sort_by_key(|(id, _)| **id);
    let mut out_sorted: Vec<(&Vec<u8>, &[u8; 32])> = out_bytes.iter().zip(&ids).collect();
    out_sorted.sort_by_key(|(_, id)| **id);
    let mut mweb = Vec::new();
    mweb.extend_from_slice(&offset.secret_bytes());
    mweb.extend_from_slice(&stealth_offset.secret_bytes());
    compact(in_sorted.len(), &mut mweb);
    for (_, b) in &in_sorted {
        mweb.extend_from_slice(b);
    }
    compact(out_sorted.len(), &mut mweb);
    for (b, _) in &out_sorted {
        mweb.extend_from_slice(b);
    }
    compact(1, &mut mweb);
    mweb.extend_from_slice(&k);
    Ok(Built { mweb, kernel_id: plain(&[&k]), fee, outputs: ids, spends: inputs.iter().map(|c| c.output_id).collect() })
}

/// Where a send goes: an MWEB address (A, B), or out of MWEB to a canonical script (a peg-out).
#[derive(Clone, Debug)]
pub enum Destination {
    Mweb(PublicKey, PublicKey),
    PegOut(Vec<u8>),
}

/// How much: an exact amount (change back to the wallet), or everything the coins hold less the fee.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Amount {
    Exact(u64),
    All,
}

/// What a send spends and makes, ready for [`build`].
pub struct Plan {
    pub inputs: Vec<Coin>,
    pub recipients: Vec<Recipient>,
    pub pegouts: Vec<PegOut>,
    pub amount: u64,
    pub fee: u64,
    pub change: u64,
}

/// Choose coins for a send from `have` (largest first, at most `most` of them) and lay out its
/// outputs: an exact amount pays change back to the wallet's change subaddress (an output even
/// when it is 0, so every such send has one of ours); `All` spends the coins taken whole, with no
/// change (a peg-out of everything has no MWEB output at all).
pub fn plan(sp: &Spender, mut have: Vec<Coin>, to: Destination, amount: Amount, per_kb: u64, most: usize) -> Result<Plan, String> {
    have.sort_by_key(|c| std::cmp::Reverse(c.value));
    let (mweb_to, script) = match to {
        Destination::Mweb(a, b) => (Some((a, b)), None),
        Destination::PegOut(s) => (None, Some(s)),
    };
    let pegouts_of = |v: u64| script.iter().map(|s| PegOut { value: v, script: s.clone() }).collect::<Vec<_>>();
    match amount {
        Amount::All => {
            let inputs: Vec<Coin> = have.into_iter().take(most).collect();
            let sum: u64 = inputs.iter().map(|c| c.value).sum();
            let fee = fee(usize::from(mweb_to.is_some()), &pegouts_of(0), per_kb);
            if sum <= fee {
                return Err(format!("not enough MWEB coins: {sum} for 0 and a fee of {fee}"));
            }
            let amount = sum - fee;
            let recipients = mweb_to.map(|(a, b)| Recipient { scan: a, spend: b, value: amount }).into_iter().collect();
            Ok(Plan { inputs, recipients, pegouts: pegouts_of(amount), amount, fee, change: 0 })
        }
        Amount::Exact(amount) => {
            if amount == 0 {
                return Err("amount must be more than 0".into());
            }
            let fee = fee(usize::from(mweb_to.is_some()) + 1, &pegouts_of(amount), per_kb);
            let need = amount.checked_add(fee).ok_or("too much")?;
            let (mut inputs, mut sum) = (Vec::new(), 0u64);
            for c in have {
                if sum >= need || inputs.len() >= most {
                    break;
                }
                sum += c.value;
                inputs.push(c);
            }
            if sum < need {
                return Err(format!("not enough MWEB coins: {sum} for {amount} and a fee of {fee}"));
            }
            let change = sum - need;
            let mut recipients: Vec<Recipient> = mweb_to.map(|(a, b)| Recipient { scan: a, spend: b, value: amount }).into_iter().collect();
            recipients.push(sp.own(crate::mweb::CHANGE_INDEX, change).ok_or("change address")?);
            Ok(Plan { inputs, recipients, pegouts: pegouts_of(amount), amount, fee, change })
        }
    }
}

/// A canonical transaction carrying an MWEB part, as Core serializes it: version, marker 0,
/// flags (0x08, with 0x01 when `signed` has witnesses), inputs, outputs, witnesses, the MWEB part
/// (present: 1 then the bytes), lock time. `signed` is a signed canonical transaction in either
/// serialization; an MWEB-only transaction passes None (no inputs, no outputs, version 2).
pub fn with_mweb(signed: Option<&arcade_chain::Tx>, mweb: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    match signed {
        None => {
            out.extend_from_slice(&2i32.to_le_bytes());
            out.extend_from_slice(&[0x00, 0x08, 0x00, 0x00, 0x01]);
            out.extend_from_slice(mweb);
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        Some(tx) => {
            let raw = &tx.raw;
            let segwit = raw.len() > 6 && raw[4] == 0 && raw[5] == 0x01;
            out.extend_from_slice(&raw[..4]);
            out.extend_from_slice(&[0x00, if segwit { 0x09 } else { 0x08 }]);
            // Inputs, outputs and witnesses as they are; then the MWEB part before the lock time.
            let body = if segwit { &raw[6..raw.len() - 4] } else { &raw[4..raw.len() - 4] };
            out.extend_from_slice(body);
            out.push(0x01);
            out.extend_from_slice(mweb);
            out.extend_from_slice(&raw[raw.len() - 4..]);
        }
    }
    out
}

/// A peg-in output's script: witness version 9 naming the kernel (OP_9 PUSH32 <kernel id>).
pub fn pegin_script(kernel_id: &[u8; 32]) -> Vec<u8> {
    let mut s = vec![0x59, 0x20];
    s.extend_from_slice(kernel_id);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::mweb::MwebBlock;
    use arcade_chain::Reader;

    fn spender(n: u8) -> Spender {
        Spender::from_seed(&[n; 64]).unwrap()
    }

    /// The built transaction's body, read back as a block's would be (header skipped).
    fn read_back(mweb: &[u8]) -> MwebBlock {
        // A header (height 0, zero roots and offsets, empty MMRs) in front of the body.
        let mut all = vec![0u8; 1 + 32 * 5 + 2];
        all.extend_from_slice(&mweb[64..]);
        let mut r = Reader::new(&all);
        let b = MwebBlock::decode(&mut r).unwrap();
        assert!(r.is_empty());
        b
    }

    fn checked(b: &Built) -> MwebBlock {
        let mw = read_back(&b.mweb);
        for o in &mw.outputs {
            assert!(b.outputs.contains(&o.id));
        }
        assert_eq!(mw.kernels.len(), 1);
        assert_eq!(mw.kernels[0].id, b.kernel_id);
        mw
    }

    #[test]
    fn a_send_pays_its_recipient_and_its_change() {
        let me = spender(1);
        let them = spender(2);
        let table = me.keychain().lookahead(20);
        // A peg-in of 1 LTC to our own peg-in address makes the coin.
        let f1 = fee(1, &[], 0);
        let b1 = build(&[], &[me.own(1, 100_000_000 - f1).unwrap()], &[], Some(100_000_000), f1).unwrap();
        let mw1 = checked(&b1);
        assert_eq!(mw1.kernels[0].pegin, Some(100_000_000));
        let out = &mw1.outputs[0];
        let owned = me.keychain().rewind(out, &table).unwrap();
        assert_eq!((owned.index, owned.value), (1, 100_000_000 - f1));
        let coin = me.coin(out, &owned).unwrap();
        // Spend it: 0.3 to them, change back.
        let f2 = fee(2, &[], 0);
        let change = coin.value - 30_000_000 - f2;
        let to = them.own(2, 30_000_000).unwrap();
        let b2 = build(std::slice::from_ref(&coin), &[to, me.own(0, change).unwrap()], &[], None, f2).unwrap();
        let mw2 = checked(&b2);
        assert_eq!(mw2.inputs.len(), 1);
        assert_eq!(mw2.inputs[0].output_id, coin.output_id);
        let ttable = them.keychain().lookahead(20);
        let got: Vec<u64> = mw2.outputs.iter().filter_map(|o| them.keychain().rewind(o, &ttable)).map(|o| o.value).collect();
        assert_eq!(got, vec![30_000_000]);
        let back: Vec<(u32, u64)> = mw2.outputs.iter().filter_map(|o| me.keychain().rewind(o, &table)).map(|o| (o.index, o.value)).collect();
        assert_eq!(back, vec![(0, change)]);
        // Amounts that don't add up are refused.
        assert!(build(std::slice::from_ref(&coin), &[them.own(2, 1).unwrap()], &[], None, f2).is_err());
        // Another wallet can't make our coin's keys.
        assert!(them.coin(out, &owned).is_none());
    }

    #[test]
    fn a_pegout_names_its_script() {
        let me = spender(3);
        let table = me.keychain().lookahead(5);
        let b1 = build(&[], &[me.own(1, 50_000_000).unwrap()], &[], Some(50_000_000 + fee(1, &[], 0)), fee(1, &[], 0)).unwrap();
        let mw1 = checked(&b1);
        let coin = me.coin(&mw1.outputs[0], &me.keychain().rewind(&mw1.outputs[0], &table).unwrap()).unwrap();
        let po = vec![PegOut { value: 20_000_000, script: vec![0x00, 0x14, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7] }];
        let f = fee(1, &po, 10_000);
        assert_eq!(f, (OUTPUT_WEIGHT + KERNEL_WEIGHT + 1) * 100 + 310);
        let b = build(std::slice::from_ref(&coin), &[me.own(0, coin.value - 20_000_000 - f).unwrap()], &po, None, f).unwrap();
        let mw = checked(&b);
        assert_eq!(mw.kernels[0].pegouts.len(), 1);
        assert_eq!(mw.kernels[0].pegouts[0].value, 20_000_000);
        assert_eq!(mw.kernels[0].fee, Some(f));
        assert_eq!(mw.pegout_total(), 20_000_000);
    }

    #[test]
    fn varints_and_wrapping() {
        // Bitcoin Core's VARINT vectors (serialize_tests varints).
        for (n, want) in [(0u64, "00"), (127, "7f"), (128, "8000"), (255, "807f"), (16511, "ff7f"), (16512, "808000")] {
            let mut v = Vec::new();
            core_varint(n, &mut v);
            assert_eq!(hex::encode(&v), want, "{n}");
        }
        // Round trip through arcade_chain's kernel reader.
        let b = build(&[], &[spender(4).own(1, 1_000).unwrap()], &[], Some(1_000 + fee(1, &[], 0)), fee(1, &[], 0)).unwrap();
        assert_eq!(read_back(&b.mweb).kernels[0].fee, Some(fee(1, &[], 0)));
        let raw = with_mweb(None, &b.mweb);
        assert_eq!(&raw[..9], &[2, 0, 0, 0, 0, 0x08, 0, 0, 1]);
        assert_eq!(raw.len(), 4 + 5 + b.mweb.len() + 4);
    }

    #[test]
    fn plans_exact_and_all() {
        let me = spender(5);
        let table = me.keychain().lookahead(5);
        let mut coins = Vec::new();
        for v in [70_000_000u64, 30_000_000] {
            let f = fee(1, &[], 0);
            let b = build(&[], &[me.own(1, v).unwrap()], &[], Some(v + f), f).unwrap();
            let o = checked(&b).outputs[0].clone();
            coins.push(me.coin(&o, &me.keychain().rewind(&o, &table).unwrap()).unwrap());
        }
        let them = spender(6).own(2, 0).unwrap();
        let to = Destination::Mweb(them.scan, them.spend);
        // Exact: the larger coin is enough; change comes back.
        let p = plan(&me, coins.clone(), to.clone(), Amount::Exact(50_000_000), 0, 50).unwrap();
        assert_eq!((p.inputs.len(), p.recipients.len(), p.fee), (1, 2, fee(2, &[], 0)));
        assert_eq!(p.change, 70_000_000 - 50_000_000 - p.fee);
        build(&p.inputs, &p.recipients, &p.pegouts, None, p.fee).unwrap();
        // All to MWEB: both coins, one output, no change.
        let p = plan(&me, coins.clone(), to, Amount::All, 0, 50).unwrap();
        assert_eq!((p.inputs.len(), p.recipients.len(), p.change), (2, 1, 0));
        assert_eq!(p.amount, 100_000_000 - fee(1, &[], 0));
        build(&p.inputs, &p.recipients, &p.pegouts, None, p.fee).unwrap();
        // All as a peg-out: no MWEB output at all.
        let p = plan(&me, coins.clone(), Destination::PegOut(vec![0x51]), Amount::All, 1000, 50).unwrap();
        assert!(p.recipients.is_empty());
        assert_eq!(p.pegouts[0].value, 100_000_000 - p.fee);
        let b = build(&p.inputs, &p.recipients, &p.pegouts, None, p.fee).unwrap();
        assert!(checked(&b).outputs.is_empty());
        // Too much, and at most `most` coins.
        assert!(plan(&me, coins.clone(), Destination::PegOut(vec![0x51]), Amount::Exact(100_000_000), 0, 50).is_err());
        assert_eq!(plan(&me, coins, Destination::PegOut(vec![0x51]), Amount::All, 0, 1).unwrap().inputs.len(), 1);
    }
}
