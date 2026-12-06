//! DigiDollar (DigiByte v9.26+): recognise DD transactions, their amounts and outputs.
//! Matches the existing arcade's ddlib/ddtx.py, itself a byte copy of upstream's examples.
//!
//! - tx version: (version & 0xFFFF) == 0x0770; type = (version >> 24) & 0xFF (1 mint, 2 send, 3 redeem)
//! - record: OP_RETURN "DD" <type> <amount>... as CScriptNum data pushes (never OP_N)
//! - DD outputs: value 0, script 51 20 <32-byte x-only key> (P2TR), in output order
//! - address: Base58Check(2-byte version + 32-byte key): DD (main) 52 85, TD (test) b1 29

use arcade_chain::Tx;

pub const DD_TX_MARK: i32 = 0x0770;
pub const VERSION_MAIN: [u8; 2] = [0x52, 0x85];
pub const VERSION_TEST: [u8; 2] = [0xb1, 0x29];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DdKind {
    Mint,
    Send,
    Redeem,
    Other(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdTx {
    pub kind: DdKind,
    /// Record type and amounts as written in the OP_RETURN (cents).
    pub record_type: Option<i64>,
    pub record: Vec<i64>,
    /// (vout, x-only key, cents) for each DD output with cents > 0.
    pub outputs: Vec<(u32, [u8; 32], i64)>,
}

/// Minimal CScriptNum decode (little-endian, sign bit in the top byte).
pub fn script_num(b: &[u8]) -> Option<i64> {
    if b.is_empty() {
        return Some(0);
    }
    if b.len() > 8 {
        return None;
    }
    let mut v: i64 = 0;
    for (i, &x) in b.iter().enumerate() {
        v |= (x as i64) << (8 * i);
    }
    let last = *b.last().unwrap();
    if last & 0x80 != 0 {
        v &= !(0x80i64 << (8 * (b.len() - 1)));
        v = -v;
    }
    Some(v)
}

pub fn encode_script_num(n: i64) -> Vec<u8> {
    if n == 0 {
        return vec![];
    }
    let neg = n < 0;
    let mut a = n.unsigned_abs();
    let mut out = Vec::new();
    while a > 0 {
        out.push((a & 0xff) as u8);
        a >>= 8;
    }
    if out.last().unwrap() & 0x80 != 0 {
        out.push(if neg { 0x80 } else { 0 });
    } else if neg {
        *out.last_mut().unwrap() |= 0x80;
    }
    out
}

fn p2tr_key(script: &[u8]) -> Option<[u8; 32]> {
    (script.len() == 34 && script[0] == 0x51 && script[1] == 0x20).then(|| script[2..34].try_into().unwrap())
}

pub fn is_dd(tx: &Tx) -> bool {
    tx.version & 0xffff == DD_TX_MARK
}

/// One item of a script, as ddlib/taproot.py pushes() reads it: a push's bytes, or an opcode.
enum Item<'a> {
    Data(&'a [u8]),
    Op(u8),
}

/// A script's items; None when it ends inside a push.
fn items(s: &[u8]) -> Option<Vec<Item<'_>>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let op = s[i];
        i += 1;
        let n = match op {
            1..=0x4b => op as usize,
            0x4c => {
                let n = *s.get(i)? as usize;
                i += 1;
                n
            }
            0x4d => {
                let b = s.get(i..i + 2)?;
                i += 2;
                u16::from_le_bytes([b[0], b[1]]) as usize
            }
            _ => {
                out.push(Item::Op(op));
                continue;
            }
        };
        out.push(Item::Data(s.get(i..i + n)?));
        i += n;
    }
    Some(out)
}

/// read_num: a push's bytes as a CScriptNum, OP_0 as 0, OP_1..OP_16 as 1..16.
fn num(it: &Item) -> Option<i64> {
    match it {
        Item::Data(b) => script_num(b),
        Item::Op(0) => Some(0),
        Item::Op(op @ 0x51..=0x60) => Some(*op as i64 - 0x50),
        Item::Op(_) => None,
    }
}

/// Read a DigiDollar transaction (None if it is not one), as ddtx.record / dollars_out do:
/// only a tx whose version has the 0x0770 mark; the first OP_RETURN whose items start "DD"
/// (one that ends inside a push is skipped); its type is the record's (1 mint, 2 send,
/// 3 redeem); a mint's and a redeem's one amount, a send's one per item, belong to the
/// zero-value P2TR outputs in order. A record that doesn't read gives no outputs.
pub fn read(tx: &Tx) -> Option<DdTx> {
    if !is_dd(tx) {
        return None;
    }
    let dd_outs: Vec<(u32, [u8; 32])> = tx
        .outputs
        .iter()
        .enumerate()
        .filter(|(_, o)| o.value == 0)
        .filter_map(|(i, o)| p2tr_key(&o.script_pubkey).map(|k| (i as u32, k)))
        .collect();
    for o in &tx.outputs {
        if o.script_pubkey.first() != Some(&0x6a) {
            continue;
        }
        let Some(its) = items(&o.script_pubkey[1..]) else { continue };
        if its.len() < 2 || !matches!(its[0], Item::Data(b"DD")) {
            continue;
        }
        let record_type = num(&its[1]);
        let nums: Vec<Option<i64>> = its[2..].iter().map(num).collect();
        let kind = match record_type {
            Some(1) => DdKind::Mint,
            Some(2) => DdKind::Send,
            Some(3) => DdKind::Redeem,
            x => DdKind::Other(x.unwrap_or(-1).clamp(0, 255) as u8),
        };
        // A mint's record ends with the owner's 32-byte key, which isn't a number: only its first item (the cents)
        // is an amount, as with a redeem's. A send's items are all amounts.
        let amounts: Option<Vec<i64>> = match record_type {
            Some(1 | 3) => nums.first().copied().flatten().map(|x| vec![x]),
            Some(_) => nums.iter().copied().collect(),
            None => None,
        };
        let outputs = amounts
            .map(|a| dd_outs.iter().zip(a.iter()).filter(|(_, c)| **c > 0).map(|((v, k), c)| (*v, *k, *c)).collect())
            .unwrap_or_default();
        let record = nums.iter().map_while(|x| *x).collect();
        return Some(DdTx { kind, record_type, record, outputs });
    }
    Some(DdTx { kind: DdKind::Other(0), record_type: None, record: Vec::new(), outputs: Vec::new() })
}

/// An oracle price bundle as a block's coinbase carries it (DigiByte Core 9.26 oracle/bundle_manager.cpp
/// CreateOracleScript / ExtractOracleBundle, primitives/oracle.cpp DeserializeV03Data). Consensus prices a block's
/// mints and redeems with the bundle in that same block's coinbase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OracleBundle {
    /// Block height / 40 when it was signed.
    pub epoch: i32,
    /// Micro-USD per DGB (1,000,000 = $1).
    pub price: u64,
    /// When the oracles signed it (Unix seconds).
    pub timestamp: i64,
    /// How many of the 35 oracle slots signed (consensus needs 7).
    pub signers: u32,
}

/// The oracle bundle in a coinbase: the one output starting OP_RETURN OP_ORACLE (6a bf), its pushes joined, version
/// 3, then bitmap length 5, the 5-byte bitmap, epoch i32, price u64, timestamp i64 and the 64-byte MuSig2 signature.
/// None when there is none or it doesn't read (two or more such outputs make the block invalid, so none either).
/// The signature isn't checked here: a bundle in a block on the most-work chain passed Core's own check.
pub fn oracle_bundle(coinbase: &Tx) -> Option<OracleBundle> {
    let mut found = coinbase.outputs.iter().filter(|o| o.script_pubkey.starts_with(&[0x6a, 0xbf]));
    let out = found.next()?;
    if found.next().is_some() {
        return None;
    }
    let mut data = Vec::new();
    for it in items(&out.script_pubkey[2..])? {
        match it {
            Item::Data(b) => data.extend_from_slice(b),
            Item::Op(0) => {}
            Item::Op(_) => return None,
        }
    }
    let p = data.strip_prefix(&[3u8])?;
    if p.len() != 1 + 5 + 4 + 8 + 8 + 64 || p[0] != 5 || p[5] & 0xf8 != 0 {
        return None;
    }
    let signers = p[1..6].iter().map(|b| b.count_ones()).sum();
    let epoch = i32::from_le_bytes(p[6..10].try_into().ok()?);
    let price = u64::from_le_bytes(p[10..18].try_into().ok()?);
    let timestamp = i64::from_le_bytes(p[18..26].try_into().ok()?);
    Some(OracleBundle { epoch, price, timestamp, signers })
}

/// A mint's vault as consensus accounts it (Core validation.cpp ExtractMintAccountingAmounts, health.cpp
/// LookupCanonicalVault), with the mint record's lock height, tier and owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MintVault {
    /// The vault: the mint's only Taproot output with DGB in it.
    pub vout: u32,
    /// The DGB it locks.
    pub collateral: u64,
    /// The dollars it minted, in cents.
    pub cents: i64,
    pub lock_height: i64,
    pub tier: i64,
    /// The owner's x-only key (untweaked): it signs the vault's spend and its dollars are its Taproot output.
    pub owner: [u8; 32],
    /// The output its dollars went to (the zero-value Taproot output), if there is one.
    pub dollars_vout: Option<u32>,
}

/// The vault a mint made: a DD-marked transaction of type 1 whose "DD" record reads 1 <cents> <lock> <tier> <owner32>,
/// with exactly one Taproot output holding DGB. None for anything else (a send, a redeem, a mint that doesn't read).
pub fn mint_vault(tx: &Tx) -> Option<MintVault> {
    if !is_dd(tx) || (tx.version >> 24) & 0xff != 1 {
        return None;
    }
    let mut vaults = tx.outputs.iter().enumerate().filter(|(_, o)| o.value > 0 && p2tr_key(&o.script_pubkey).is_some());
    let (vout, vault) = vaults.next()?;
    if vaults.next().is_some() {
        return None;
    }
    let rec = tx.outputs.iter().find_map(|o| {
        let its = items(o.script_pubkey.strip_prefix(&[0x6a])?)?;
        matches!(its.first(), Some(Item::Data(b"DD"))).then_some(its)
    })?;
    if rec.len() < 6 || num(&rec[1]) != Some(1) {
        return None;
    }
    let (cents, lock_height, tier) = (num(&rec[2])?, num(&rec[3])?, num(&rec[4])?);
    let Item::Data(owner) = rec[5] else { return None };
    if cents < 1 || lock_height < 1 || !(0..=9).contains(&tier) {
        return None;
    }
    let dollars_vout = tx.outputs.iter().position(|o| o.value == 0 && p2tr_key(&o.script_pubkey).is_some()).map(|i| i as u32);
    Some(MintVault { vout: vout as u32, collateral: vault.value, cents, lock_height, tier, owner: owner.try_into().ok()?, dollars_vout })
}

/// The volatility rule's reference price (Core consensus/volatility.cpp): the lower median of up to 15 bundle prices,
/// `prices` from the newest block down (heights H-240 to H-1440). Minting at price P is paused when P is 20% or more
/// away from it.
pub fn reference_price(prices: &[u64]) -> Option<u64> {
    let mut s: Vec<u64> = prices.iter().take(15).copied().collect();
    if s.is_empty() {
        return None;
    }
    s.sort_unstable();
    Some(s[(s.len() - 1) / 2])
}

/// Whether minting at `price` is paused by the volatility rule against `reference`.
pub fn volatility_paused(price: u64, reference: Option<u64>) -> bool {
    reference.is_some_and(|r| (price.abs_diff(r) as u128) * 10_000 >= r as u128 * 2_000)
}

pub fn address(key: &[u8; 32], testnet: bool) -> String {
    let mut v = if testnet { VERSION_TEST.to_vec() } else { VERSION_MAIN.to_vec() };
    v.extend_from_slice(key);
    crate::address::base58check_payload(&v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::encode::write_varint;

    #[test]
    fn script_num_roundtrip() {
        for n in [0i64, 1, 127, 128, 255, 256, 4000, 6000, 10_000_000, -1, -128] {
            assert_eq!(script_num(&encode_script_num(n)), Some(n), "{n}");
        }
        assert_eq!(encode_script_num(4000), vec![0xa0, 0x0f]);
    }

    /// The existing arcade's synthetic send record (tests/test_digidollar.py:261-302):
    /// 6a 02 "DD" 01 02 + push(num(4000)) + push(num(6000)).
    #[test]
    fn reads_send() {
        let record = hex::decode("6a02444401020 2a00f027017".replace(' ', "")).unwrap();
        let p2tr = |b: u8| {
            let mut s = vec![0x51, 0x20];
            s.extend([b; 32]);
            s
        };
        let outs: Vec<(u64, Vec<u8>)> = vec![(0, p2tr(1)), (0, p2tr(2)), (5000, vec![0x76]), (0, record)];
        let mut raw = Vec::new();
        raw.extend_from_slice(&0x0200_0770i32.to_le_bytes());
        write_varint(&mut raw, 1);
        raw.extend_from_slice(&[7u8; 32]);
        raw.extend_from_slice(&0u32.to_le_bytes());
        write_varint(&mut raw, 0);
        raw.extend_from_slice(&u32::MAX.to_le_bytes());
        write_varint(&mut raw, outs.len() as u64);
        for (v, s) in &outs {
            raw.extend_from_slice(&v.to_le_bytes());
            write_varint(&mut raw, s.len() as u64);
            raw.extend_from_slice(s);
        }
        raw.extend_from_slice(&0u32.to_le_bytes());
        let tx = Tx::parse(&raw).unwrap();
        let dd = read(&tx).unwrap();
        assert_eq!(dd.kind, DdKind::Send);
        assert_eq!(dd.record_type, Some(2));
        assert_eq!(dd.record, vec![4000, 6000]);
        assert_eq!(dd.outputs, vec![(0, [1; 32], 4000), (1, [2; 32], 6000)]);
        assert!(address(&[1; 32], false).starts_with("DD"));
        assert!(address(&[1; 32], true).starts_with("TD"));
        // Captured before address() moved to address::base58check_payload: must not change.
        assert_eq!(address(&[1; 32], false), "DD1FLLjJNzBPWAdFvJEigEzeGQwi55Z4P4W8oyY7Tc3rvejnYWiN");
        assert_eq!(address(&[7; 32], true), "TD1MpJgWjStD7izeBB46PhzXqNKtxrVpiiNAiMtzSYwWXw3J4yuY");
    }

    fn tx_with(version: i32, outs: &[(u64, Vec<u8>)]) -> Tx {
        let mut raw = Vec::new();
        raw.extend_from_slice(&version.to_le_bytes());
        write_varint(&mut raw, 1);
        raw.extend_from_slice(&[7u8; 32]);
        raw.extend_from_slice(&0u32.to_le_bytes());
        write_varint(&mut raw, 0);
        raw.extend_from_slice(&u32::MAX.to_le_bytes());
        write_varint(&mut raw, outs.len() as u64);
        for (v, s) in outs {
            raw.extend_from_slice(&v.to_le_bytes());
            write_varint(&mut raw, s.len() as u64);
            raw.extend_from_slice(s);
        }
        raw.extend_from_slice(&0u32.to_le_bytes());
        Tx::parse(&raw).unwrap()
    }

    /// As ddtx.py: the type comes from the record (OP_2 reads as 2), not from the version's top
    /// byte; a record ending inside a push is not read; no 0x0770 mark, no DigiDollars.
    #[test]
    fn record_rules_match_the_old_arcade() {
        let p2tr = |b: u8| [vec![0x51, 0x20], vec![b; 32]].concat();
        // OP_RETURN "DD" OP_2 <5000> in a tx whose version top byte says 1 (mint).
        let rec = [vec![0x6a, 0x02, b'D', b'D', 0x52, 0x02], encode_script_num(5000)].concat();
        let dd = read(&tx_with(0x0100_0770, &[(0, p2tr(3)), (0, rec)])).unwrap();
        assert_eq!((dd.kind, dd.record_type), (DdKind::Send, Some(2)));
        assert_eq!(dd.outputs, vec![(0, [3; 32], 5000)]);
        // Truncated push: no outputs.
        let bad = vec![0x6a, 0x02, b'D', b'D', 0x01, 0x02, 0x05, 0x88];
        assert!(read(&tx_with(0x0200_0770, &[(0, p2tr(3)), (0, bad)])).unwrap().outputs.is_empty());
        // Not a DigiDollar version: nothing.
        let rec = [vec![0x6a, 0x02, b'D', b'D', 0x01, 0x02, 0x02], encode_script_num(5000)].concat();
        assert!(read(&tx_with(2, &[(0, p2tr(3)), (0, rec)])).is_none());
    }

    /// A coinbase's oracle bundle (bundle_manager.cpp CreateOracleScript): 6a bf 01 03 4c 5a <90 bytes>.
    #[test]
    fn reads_an_oracle_bundle() {
        let mut payload = vec![5u8, 0b0111_1111, 0, 0, 0, 0];
        payload.extend_from_slice(&17_312i32.to_le_bytes());
        payload.extend_from_slice(&4_512u64.to_le_bytes());
        payload.extend_from_slice(&1_795_000_000i64.to_le_bytes());
        payload.extend_from_slice(&[9u8; 64]);
        assert_eq!(payload.len(), 90);
        let script = [vec![0x6a, 0xbf, 0x01, 0x03, 0x4c, 0x5a], payload.clone()].concat();
        let cb = tx_with(1, &[(5_000, vec![0x76]), (0, script.clone())]);
        assert_eq!(oracle_bundle(&cb), Some(OracleBundle { epoch: 17_312, price: 4_512, timestamp: 1_795_000_000, signers: 7 }));
        // None: no bundle, two bundles, an old version, a wrong length, bits past slot 35.
        assert_eq!(oracle_bundle(&tx_with(1, &[(5_000, vec![0x76])])), None);
        assert_eq!(oracle_bundle(&tx_with(1, &[(0, script.clone()), (0, script.clone())])), None);
        let mut old = script.clone();
        old[3] = 2;
        assert_eq!(oracle_bundle(&tx_with(1, &[(0, old)])), None);
        assert_eq!(oracle_bundle(&tx_with(1, &[(0, script[..script.len() - 1].to_vec())])), None);
        let mut high = payload.clone();
        high[5] = 0x08;
        assert_eq!(oracle_bundle(&tx_with(1, &[(0, [vec![0x6a, 0xbf, 0x01, 0x03, 0x4c, 0x5a], high].concat())])), None);
    }

    /// A mint (txbuilder.cpp): the vault (DGB, Taproot), the owner's dollars (0, Taproot), OP_RETURN "DD" 1 <cents>
    /// <lock> <tier> <owner>, DGB change that isn't Taproot.
    #[test]
    fn reads_a_mint_vault() {
        let p2tr = |b: u8| [vec![0x51, 0x20], vec![b; 32]].concat();
        let rec = |tier: &[u8]| {
            let mut r = vec![0x6a, 0x02, b'D', b'D', 0x01, 0x01, 0x02, 0x10, 0x27, 0x03, 0x74, 0x99, 0x06];
            r.extend_from_slice(tier);
            r.push(0x20);
            r.extend_from_slice(&[4u8; 32]);
            r
        };
        let mint = tx_with(0x0100_0770, &[(50_000 * 100_000_000, p2tr(1)), (0, p2tr(2)), (0, rec(&[0x01, 0x01])), (7_000, vec![0x76, 0xa9])]);
        let v = mint_vault(&mint).unwrap();
        assert_eq!((v.vout, v.collateral, v.cents, v.lock_height, v.tier, v.owner, v.dollars_vout), (0, 5_000_000_000_000, 10_000, 432_500, 1, [4; 32], Some(1)));
        // Tier 0 is an empty push.
        assert_eq!(mint_vault(&tx_with(0x0100_0770, &[(1, p2tr(1)), (0, rec(&[0x00]))])).unwrap().tier, 0);
        // Not a mint: a send's version, a second Taproot output with DGB (a Taproot change), no record.
        assert!(mint_vault(&tx_with(0x0200_0770, &[(1, p2tr(1)), (0, rec(&[0x01, 0x01]))])).is_none());
        assert!(mint_vault(&tx_with(0x0100_0770, &[(1, p2tr(1)), (5, p2tr(3)), (0, rec(&[0x01, 0x01]))])).is_none());
        assert!(mint_vault(&tx_with(0x0100_0770, &[(1, p2tr(1))])).is_none());
    }

    #[test]
    fn volatility_reference() {
        assert_eq!(reference_price(&[]), None);
        assert_eq!(reference_price(&[10, 30, 20, 40]), Some(20));
        // Only the newest 15 count.
        let mut many = vec![1u64; 15];
        many.extend([1_000; 10]);
        assert_eq!(reference_price(&many), Some(1));
        assert!(!volatility_paused(119, Some(100)) && volatility_paused(120, Some(100)) && volatility_paused(80, Some(100)));
        assert!(!volatility_paused(81, Some(100)) && !volatility_paused(5, None));
    }
}
