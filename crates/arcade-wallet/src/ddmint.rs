//! DigiDollar mints and redeems without a DigiByte Core, built to DigiByte Core 9.26.7's consensus rules
//! (digidollar/validation.cpp, digidollar/scripts.cpp, consensus/dca.cpp, consensus/err.cpp; the arcade's notes in
//! ~/dd-mint/SPEC.md and the Lite module examples/packages/digidollar that minted and redeemed on testnet26).
//!
//! A mint locks DGB in a vault and pays the owner DigiDollars:
//!   vault    Taproot, internal key NUMS, two leaves (normal and emergency), holding the collateral
//!   dollars  zero-value Taproot output of the owner's key (their DigiDollar address)
//!   record   OP_RETURN "DD" 1 <cents> <lock height> <tier> <owner x-only key>
//!   change   DGB change that is NOT Taproot (a second Taproot output with DGB makes it two vaults: refused)
//! A redeem, once the lock height has passed, spends the vault by its normal leaf, burns at least the minted
//! dollars (more while the system is under 100% backed), and pays every DGB of the vault back; its fee comes from
//! the owner's own DGB coins.

use crate::dd::{Held, DUST, FEE_PER_BYTE, LEAST_FEE, MAX_FEE};
use crate::ddlock::{leaf_hash, sighash_script, NUMS};
use crate::taproot::SpentInput;
use crate::tx::{push, TxOutSpec, Utxo};
use arcade_chain::encode::write_varint;
use arcade_chain::hash::{hash160, sha256d};
use arcade_chain::params::ChainParams;
use arcade_chain::Tx;
use arcade_ledger::digidollar::encode_script_num;
use secp256k1::{Keypair, Parity, PublicKey, Scalar, SecretKey, XOnlyPublicKey, SECP256K1};

/// The "DD" mark with type 1 (mint) and 3 (redeem) in the top byte.
pub const MINT_VERSION: i32 = (1 << 24) | 0x0770;
pub const REDEEM_VERSION: i32 = (3 << 24) | 0x0770;
/// A mint must be in a block within this many blocks of the height it was built for
/// (consensus/digidollar.h MINT_LOCK_CONFIRMATION_BUFFER_BLOCKS).
pub const BUFFER: i64 = 100;
/// What one mint may make, in cents ($100 to $100,000).
pub const LEAST_MINT: i64 = 10_000;
pub const MOST_MINT: i64 = 10_000_000;
/// The sequence of an input that waits for the transaction's lock time (the vault's CHECKLOCKTIMEVERIFY).
pub const WAITS: u32 = 0xffff_fffe;
/// The oracle price range consensus takes (micro-USD per DGB).
pub const LEAST_PRICE: u64 = 100;
pub const MOST_PRICE: u64 = 100_000_000;

/// Per tier: blocks locked, the base collateral ratio in percent, and a name (consensus/digidollar.h L72-83; the same
/// on mainnet and testnet26). Tier 0 (one hour) is for testing.
pub const TIERS: [(i64, u64, &str); 10] = [
    (240, 1000, "1 hour"),
    (172_800, 500, "30 days"),
    (518_400, 400, "90 days"),
    (1_036_800, 350, "180 days"),
    (2_102_400, 300, "1 year"),
    (4_204_800, 275, "2 years"),
    (6_307_200, 250, "3 years"),
    (10_512_000, 225, "5 years"),
    (14_716_800, 212, "7 years"),
    (21_024_000, 200, "10 years"),
];

/// System health in percent (consensus/dca.cpp CalculateSystemHealth): the open vaults' DGB at `price` over the
/// dollars they minted, capped at 30,000 (and 30,000 when nothing is minted).
pub fn health(collateral_sats: u128, minted_cents: u128, price: u64) -> u64 {
    if minted_cents == 0 {
        return 30_000;
    }
    let h = collateral_sats * (price as u128 / 10) / (1_000_000_000u128 * minted_cents);
    h.min(30_000) as u64
}

/// The DCA multiplier in basis points for a health (consensus/dca.cpp L53-58).
pub fn dca_bps(health: u64) -> u64 {
    match health {
        150.. => 10_000,
        120..=149 => 12_500,
        110..=119 => 15_000,
        _ => 20_000,
    }
}

/// The emergency redemption ratio under 100% health (consensus/err.cpp), None at 100% or over.
pub fn err_ratio_bps(health: u64) -> Option<u64> {
    match health {
        100.. => None,
        95..=99 => Some(9_500),
        90..=94 => Some(9_000),
        85..=89 => Some(8_500),
        _ => Some(8_000),
    }
}

/// The collateral ratio (percent) a mint of this tier needs at this health.
pub fn effective_ratio(tier: usize, health: u64) -> u64 {
    (TIERS[tier].1 * dca_bps(health)).div_ceil(10_000)
}

/// The least DGB (in satoshis) a mint of `cents` at `tier` must lock at oracle `price` and system `health`
/// (digidollar/validation.cpp CalculateRequiredCollateral): ceil(cents x 1e8 x ratio x 100 / price).
pub fn required_collateral(cents: i64, tier: usize, price: u64, health: u64) -> Option<u64> {
    if cents <= 0 || price == 0 || tier >= TIERS.len() {
        return None;
    }
    let num = cents as u128 * 100_000_000 * effective_ratio(tier, health) as u128 * 100;
    u64::try_from(num.div_ceil(price as u128)).ok().filter(|v| *v <= 21_000_000_000 * 100_000_000)
}

/// The dollars a redeem must burn for a vault that minted `minted` cents (err.cpp): the minted amount, or more while
/// the system is under 100% backed.
pub fn required_burn(minted: i64, health: u64) -> i64 {
    match err_ratio_bps(health) {
        None => minted,
        Some(r) => ((minted as u128 * 10_000).div_ceil(r as u128)) as i64,
    }
}

/// The lock height of a mint built at chain tip `tip` (Core: the next block + the tier's blocks + the buffer). It is
/// valid in blocks tip+1 to tip+101.
pub fn lock_height(tip: i64, tier: usize) -> i64 {
    tip + 1 + TIERS[tier].0 + BUFFER
}

/// CScript << int64: OP_0, OP_1..OP_16, or a minimal number push.
fn push_int(s: &mut Vec<u8>, n: i64) {
    match n {
        0 => s.push(0x00),
        1..=16 => s.push(0x50 + n as u8),
        _ => push(s, &encode_script_num(n)),
    }
}

fn push_num(s: &mut Vec<u8>, n: i64) {
    push(s, &encode_script_num(n));
}

/// A vault: what consensus rebuilds from the mint's record and requires the vault output to equal
/// (digidollar/scripts.cpp CreateCollateralP2TR).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vault {
    pub cents: i64,
    pub lock_height: i64,
    pub owner: XOnlyPublicKey,
}

const LEAF_VERSION: u8 = 0xc0;

impl Vault {
    /// <lock> CLTV DROP OP_DIGIDOLLAR <cents> OP_DDVERIFY <owner> CHECKSIG
    pub fn normal_leaf(&self) -> Vec<u8> {
        let mut s = Vec::new();
        push_int(&mut s, self.lock_height);
        s.extend_from_slice(&[0xb1, 0x75, 0xbb]);
        push_num(&mut s, self.cents);
        s.push(0xbc);
        push(&mut s, &self.owner.serialize());
        s.push(0xac);
        s
    }
    /// <lock> CLTV DROP <100> OP_CHECKCOLLATERAL NOT VERIFY OP_DIGIDOLLAR <cents> OP_DDVERIFY <owner> CHECKSIG
    pub fn emergency_leaf(&self) -> Vec<u8> {
        let mut s = Vec::new();
        push_int(&mut s, self.lock_height);
        s.extend_from_slice(&[0xb1, 0x75]);
        push_num(&mut s, 100);
        s.extend_from_slice(&[0xbe, 0x91, 0x69, 0xbb]);
        push_num(&mut s, self.cents);
        s.push(0xbc);
        push(&mut s, &self.owner.serialize());
        s.push(0xac);
        s
    }
    fn root(&self) -> [u8; 32] {
        let (a, b) = (leaf_hash(&self.normal_leaf()), leaf_hash(&self.emergency_leaf()));
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        crate::taproot::tagged_hash("TapBranch", &[lo, hi].concat())
    }
    pub fn output(&self) -> (XOnlyPublicKey, Parity) {
        let internal = XOnlyPublicKey::from_slice(&NUMS).expect("NUMS is on the curve");
        let t = Scalar::from_be_bytes(crate::taproot::tap_tweak(&internal, Some(&self.root()))).expect("tweak");
        internal.add_tweak(SECP256K1, &t).expect("tweak")
    }
    pub fn script(&self) -> Vec<u8> {
        crate::taproot::p2tr_script(&self.output().0)
    }
    /// The control block for the normal leaf: version|parity, NUMS, the emergency leaf's hash.
    pub fn control(&self) -> Vec<u8> {
        let parity = match self.output().1 {
            Parity::Even => 0,
            Parity::Odd => 1,
        };
        let mut c = vec![LEAF_VERSION | parity];
        c.extend_from_slice(&NUMS);
        c.extend_from_slice(&leaf_hash(&self.emergency_leaf()));
        c
    }
}

/// OP_RETURN "DD" 1 <cents> <lock> <tier> <owner>: every number a data push (tier 0 an empty one), never OP_N.
pub fn mint_record(cents: i64, lock: i64, tier: usize, owner: &XOnlyPublicKey) -> Vec<u8> {
    let mut s = vec![0x6a];
    push(&mut s, b"DD");
    push_num(&mut s, 1);
    push_num(&mut s, cents);
    push_num(&mut s, lock);
    push_num(&mut s, tier as i64);
    push(&mut s, &owner.serialize());
    s
}

fn is_p2tr(script: &[u8]) -> bool {
    script.len() == 34 && script[0] == 0x51 && script[1] == 0x20
}

/// The owner's x-only key (untweaked): it signs the vault's normal leaf, and its Taproot output holds the dollars.
pub fn owner_of(key: &SecretKey) -> XOnlyPublicKey {
    PublicKey::from_secret_key(SECP256K1, key).x_only_public_key().0
}

pub struct Minted {
    pub tx: Tx,
    pub fee: u64,
    pub collateral: u64,
    pub lock_height: i64,
    pub change: u64,
}

/// Build and sign a mint of `cents` at `tier`, built at chain tip `tip`, locking `collateral` satoshis, paid from
/// `dgb` (the key's own coins) with DGB change to `change_script`.
pub fn build_mint(p: &ChainParams, key: &SecretKey, dgb: &[Utxo], change_script: &[u8], cents: i64, tier: usize, tip: i64, collateral: u64) -> Result<Minted, String> {
    if !(LEAST_MINT..=MOST_MINT).contains(&cents) {
        return Err("a mint is $100 to $100,000".into());
    }
    if tier >= TIERS.len() {
        return Err("the tier is 0 to 9".into());
    }
    if is_p2tr(change_script) {
        return Err("a mint's DGB change can't go to a Taproot address: DigiByte would count it as a second vault".into());
    }
    let pk = PublicKey::from_secret_key(SECP256K1, key);
    let owner = owner_of(key);
    let lock = lock_height(tip, tier);
    let vault = Vault { cents, lock_height: lock, owner };
    let dollars = crate::taproot::p2tr_script(&crate::taproot::output_key(&pk).ok_or("the key can't be tweaked")?);
    let mut outs = vec![
        TxOutSpec { value: collateral, script: vault.script() },
        TxOutSpec { value: 0, script: dollars },
        TxOutSpec { value: 0, script: mint_record(cents, lock, tier, &owner) },
    ];
    let mut coins: Vec<&Utxo> = dgb.iter().filter(|u| u.value > 0).collect();
    coins.sort_by(|a, b| b.value.cmp(&a.value));
    let (mut chosen, mut total, mut size_in) = (Vec::new(), 0u64, 0usize);
    let mut found = None;
    for c in coins {
        chosen.push(c.clone());
        total += c.value;
        size_in += crate::tx::input_vsize(&c.script);
        let size = 10 + size_in + outs.iter().map(|o| 9 + o.script.len()).sum::<usize>() + 9 + change_script.len();
        let fee = (size as u64 * FEE_PER_BYTE).max(LEAST_FEE);
        if fee > MAX_FEE {
            return Err(format!("your DGB is in many small coins: this mint would need more than {} of them, too many for one DigiDollar transaction's fee; gather them first", chosen.len() - 1));
        }
        if total >= collateral + fee {
            let change = total - collateral - fee;
            found = Some(if change < DUST { (fee + change, 0) } else { (fee, change) });
            break;
        }
    }
    let Some((fee, change)) = found else {
        return Err(format!(
            "this mint locks {:.8} DGB and your wallet has {:.8} DGB in confirmed coins",
            collateral as f64 / 1e8,
            total as f64 / 1e8
        ));
    };
    if change > 0 {
        outs.push(TxOutSpec { value: change, script: change_script.to_vec() });
    }
    let tx = crate::tx::sign_keyhash(p, MINT_VERSION, &chosen, &outs, key, 0)?;
    if !crate::tx::verify_keyhash(p, &tx, &chosen) {
        return Err("the signed mint didn't verify".into());
    }
    Ok(Minted { tx, fee, collateral, lock_height: lock, change })
}

pub struct Redeemed {
    pub tx: Tx,
    pub fee: u64,
    pub burned: i64,
    pub change_cents: i64,
}

/// Build and sign the redeem of `vault` (its coin `vault_coin`): burn at least `burn` cents of the owner's dollars
/// (`held`), pay the vault's DGB to `pay_script`, the fee from `dgb` (the owner's own P2PKH, P2WPKH or Taproot
/// coins) with DGB change to `pay_script` too. nLockTime is the vault's lock height; every input waits for it.
pub fn build_redeem(p: &ChainParams, key: &SecretKey, vault_coin: &Utxo, vault: &Vault, held: &[Held], dgb: &[Utxo], pay_script: &[u8], burn: i64) -> Result<Redeemed, String> {
    let pk = PublicKey::from_secret_key(SECP256K1, key);
    if vault.owner != owner_of(key) {
        return Err("that vault belongs to another key".into());
    }
    if vault_coin.script != vault.script() {
        return Err("that coin isn't this vault".into());
    }
    if !p.format.segwit {
        return Err(format!("{} has no Taproot", p.name));
    }
    let own = crate::taproot::p2tr_script(&crate::taproot::output_key(&pk).ok_or("the key can't be tweaked")?);
    let h = hash160(&pk.serialize());
    let (p2pkh, p2wpkh) = (arcade_ledger::address::p2pkh_script(&h), arcade_ledger::address::p2wpkh_script(&h));
    // The dollars to burn: the owner's own, largest first.
    let mut dd: Vec<&Held> = held.iter().filter(|x| x.coin.script == own).collect();
    dd.sort_by(|a, b| b.cents.cmp(&a.cents));
    let (mut burn_coins, mut burned) = (Vec::new(), 0i64);
    for x in dd {
        if burned >= burn {
            break;
        }
        burn_coins.push(x.coin.clone());
        burned += x.cents;
    }
    if burned < burn {
        return Err(format!(
            "this redeem burns ${:.2} of DigiDollars and you hold ${:.2} here",
            burn as f64 / 100.0,
            burned as f64 / 100.0
        ));
    }
    let back = burned - burn;
    let mut outs = vec![TxOutSpec { value: vault_coin.value, script: pay_script.to_vec() }];
    if back > 0 {
        outs.push(TxOutSpec { value: 0, script: own.clone() });
        let mut rec = vec![0x6a];
        push(&mut rec, b"DD");
        push_num(&mut rec, 3);
        push_num(&mut rec, back);
        outs.push(TxOutSpec { value: 0, script: rec });
    }
    let leaf = vault.normal_leaf();
    let control = vault.control();
    // Bytes counted whole (as the Lite module did): the vault's input and witness, each burned coin's, each fee coin's.
    let extra = 41 + 1 + 65 + 1 + leaf.len() + 1 + control.len() + burn_coins.len() * (41 + 1 + 65);
    let mut coins: Vec<&Utxo> = dgb.iter().filter(|u| u.value > 0 && (u.script == p2pkh || u.script == p2wpkh || u.script == own)).collect();
    coins.sort_by(|a, b| b.value.cmp(&a.value));
    let (mut fee_coins, mut total, mut size_in) = (Vec::new(), 0u64, 0usize);
    let mut found = None;
    for c in coins {
        fee_coins.push(c.clone());
        total += c.value;
        size_in += if c.script == p2pkh { 148 } else { 41 + 1 + 108 };
        let size = 12 + extra + size_in + outs.iter().map(|o| 9 + o.script.len()).sum::<usize>() + 9 + pay_script.len();
        let fee = (size as u64 * FEE_PER_BYTE).max(LEAST_FEE);
        if fee > MAX_FEE {
            return Err("your DGB is in many small coins: gather them first, then redeem".into());
        }
        if total >= fee {
            let change = total - fee;
            found = Some(if change < DUST { (fee + change, 0) } else { (fee, change) });
            break;
        }
    }
    let Some((fee, change)) = found else {
        return Err(format!("a redeem pays its fee (at least {:.2} DGB) from your own DGB, and this wallet has {:.8} DGB here", LEAST_FEE as f64 / 1e8, total as f64 / 1e8));
    };
    if change > 0 {
        outs.push(TxOutSpec { value: change, script: pay_script.to_vec() });
    }
    let utxos: Vec<Utxo> = std::iter::once(vault_coin.clone()).chain(burn_coins).chain(fee_coins).collect();
    let lock_time = u32::try_from(vault.lock_height).map_err(|_| "the lock height is out of range")?;
    let tx = sign_redeem(p, key, &utxos, &outs, lock_time, &leaf, &control)?;
    for i in 1..utxos.len() {
        crate::verify::input(p, &tx, &utxos, i).map_err(|e| format!("the signed redeem's input {i} didn't verify: {e:?}"))?;
    }
    if !verify_vault_spend(&tx, vault, &utxos) {
        return Err("the signed redeem's vault signature didn't verify".into());
    }
    Ok(Redeemed { tx, fee, burned, change_cents: back })
}

/// Sign a redeem: input 0 the vault by its normal leaf (BIP342, the owner's untweaked key), then the owner's coins:
/// its Taproot output by key path, P2WPKH by BIP143, P2PKH by the legacy hash. Every input waits for `lock_time`.
fn sign_redeem(p: &ChainParams, key: &SecretKey, utxos: &[Utxo], outs: &[TxOutSpec], lock_time: u32, leaf: &[u8], control: &[u8]) -> Result<Tx, String> {
    let pk = PublicKey::from_secret_key(SECP256K1, key);
    let h = hash160(&pk.serialize());
    let p2pkh = arcade_ledger::address::p2pkh_script(&h);
    let p2wpkh = arcade_ledger::address::p2wpkh_script(&h);
    let seqs = vec![WAITS; utxos.len()];
    let spent: Vec<SpentInput> = utxos.iter().map(|u| SpentInput { outpoint: u.outpoint, sequence: WAITS, amount: u.value, script: &u.script }).collect();
    let outs_tr: Vec<(u64, Vec<u8>)> = outs.iter().map(|o| (o.value, o.script.clone())).collect();
    let aux = || {
        let mut a = [0u8; 32];
        getrandom::getrandom(&mut a).map(|_| a).map_err(|e| format!("no randomness: {e}"))
    };
    let ecdsa = |digest: [u8; 32]| {
        let mut der = crate::oldtables::sign_for(p, key, &digest).serialize_der().to_vec();
        der.push(crate::tx::SIGHASH_ALL as u8);
        der
    };
    let (mut script_sigs, mut witnesses) = (Vec::new(), Vec::new());
    for (i, u) in utxos.iter().enumerate() {
        if i == 0 {
            let sh = sighash_script(REDEEM_VERSION, lock_time, &spent, &outs_tr, 0, &leaf_hash(leaf));
            let kp = Keypair::from_secret_key(SECP256K1, key);
            let sig = crate::taproot::sign(&kp, &sh, &aux()?).to_vec();
            script_sigs.push(Vec::new());
            witnesses.push(vec![sig, leaf.to_vec(), control.to_vec()]);
        } else if is_p2tr(&u.script) {
            let kp = crate::taproot::tweaked_keypair(key, None).ok_or("the key can't be tweaked")?;
            let sh = crate::taproot::sighash_default(REDEEM_VERSION, lock_time, &spent, &outs_tr, i);
            script_sigs.push(Vec::new());
            witnesses.push(vec![crate::taproot::sign(&kp, &sh, &aux()?).to_vec()]);
        } else if u.script == p2wpkh {
            let der = ecdsa(crate::tx::bip143_digest_with(REDEEM_VERSION, utxos, &seqs, lock_time, outs, i, &h));
            script_sigs.push(Vec::new());
            witnesses.push(vec![der, pk.serialize().to_vec()]);
        } else if u.script == p2pkh {
            // Legacy hash: the tx with this input's scriptSig its script and the others' empty, then SIGHASH_ALL.
            let mut pre = REDEEM_VERSION.to_le_bytes().to_vec();
            write_varint(&mut pre, utxos.len() as u64);
            for (j, x) in utxos.iter().enumerate() {
                pre.extend_from_slice(&x.outpoint.txid.0);
                pre.extend_from_slice(&x.outpoint.vout.to_le_bytes());
                let s: &[u8] = if i == j { &x.script } else { &[] };
                write_varint(&mut pre, s.len() as u64);
                pre.extend_from_slice(s);
                pre.extend_from_slice(&WAITS.to_le_bytes());
            }
            write_outputs(&mut pre, outs);
            pre.extend_from_slice(&lock_time.to_le_bytes());
            pre.extend_from_slice(&crate::tx::SIGHASH_ALL.to_le_bytes());
            let mut ss = Vec::new();
            push(&mut ss, &ecdsa(sha256d(&pre).0));
            push(&mut ss, &pk.serialize());
            script_sigs.push(ss);
            witnesses.push(Vec::new());
        } else {
            return Err("a coin this key can't sign for".into());
        }
    }
    // version | 00 01 | inputs | outputs | witnesses | lock time
    let mut o = REDEEM_VERSION.to_le_bytes().to_vec();
    o.extend_from_slice(&[0, 1]);
    write_varint(&mut o, utxos.len() as u64);
    for (u, ss) in utxos.iter().zip(&script_sigs) {
        o.extend_from_slice(&u.outpoint.txid.0);
        o.extend_from_slice(&u.outpoint.vout.to_le_bytes());
        write_varint(&mut o, ss.len() as u64);
        o.extend_from_slice(ss);
        o.extend_from_slice(&WAITS.to_le_bytes());
    }
    write_outputs(&mut o, outs);
    for w in &witnesses {
        write_varint(&mut o, w.len() as u64);
        for item in w {
            write_varint(&mut o, item.len() as u64);
            o.extend_from_slice(item);
        }
    }
    o.extend_from_slice(&lock_time.to_le_bytes());
    Tx::parse_with(&o, &p.format).map_err(|e| format!("built a redeem that doesn't parse: {e}"))
}

fn write_outputs(o: &mut Vec<u8>, outs: &[TxOutSpec]) {
    write_varint(o, outs.len() as u64);
    for x in outs {
        o.extend_from_slice(&x.value.to_le_bytes());
        write_varint(o, x.script.len() as u64);
        o.extend_from_slice(&x.script);
    }
}

/// The vault input's signature, checked as a node would: the owner's key over the normal leaf's sighash, and the
/// witness carrying that leaf and its control block.
pub fn verify_vault_spend(tx: &Tx, vault: &Vault, utxos: &[Utxo]) -> bool {
    let leaf = vault.normal_leaf();
    let spent: Vec<SpentInput> = utxos.iter().zip(&tx.inputs).map(|(u, i)| SpentInput { outpoint: u.outpoint, sequence: i.sequence, amount: u.value, script: &u.script }).collect();
    let outs: Vec<(u64, Vec<u8>)> = tx.outputs.iter().map(|o| (o.value, o.script_pubkey.clone())).collect();
    let w = &tx.inputs[0].witness;
    let sh = sighash_script(tx.version, tx.lock_time, &spent, &outs, 0, &leaf_hash(&leaf));
    w.len() == 3 && w[1] == leaf && w[2] == vault.control() && crate::taproot::verify(&vault.owner, &sh, &w[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::params::DIGIBYTE_TEST;
    use arcade_chain::{Hash256, OutPoint};

    #[test]
    fn collateral_and_health_match_core() {
        // SPEC.md 2.3: $100 tier 1 at $0.01 (10,000 micro-USD), health 150+: 50,000 DGB.
        assert_eq!(required_collateral(10_000, 1, 10_000, 30_000), Some(5_000_000_000_000));
        // DCA bands: 500% becomes 625% at 120-149, 750% at 110-119, 1000% under 110.
        assert_eq!((effective_ratio(1, 149), effective_ratio(1, 115), effective_ratio(1, 100)), (625, 750, 1000));
        assert_eq!((effective_ratio(5, 130), effective_ratio(8, 130), effective_ratio(0, 112)), (344, 265, 1500));
        // Ceil: one more satoshi when it doesn't divide.
        assert_eq!(required_collateral(10_000, 1, 3, 200), Some((10_000u128 * 100_000_000 * 500 * 100).div_ceil(3) as u64));
        // Health: 50,000 DGB behind $100 at $0.01 is 500%; nothing minted is 30,000; capped at 30,000.
        assert_eq!(health(5_000_000_000_000, 10_000, 10_000), 500);
        assert_eq!(health(0, 0, 10_000), 30_000);
        assert_eq!(health(u64::MAX as u128, 1, 100_000_000), 30_000);
        // ERR burn: $100 at 92% burns $111.12 (SPEC.md 3.2), at 100% just $100.
        assert_eq!((required_burn(10_000, 92), required_burn(10_000, 100)), (11_112, 10_000));
        assert_eq!(lock_height(432_399, 0), 432_400 + 240 + 100);
    }

    /// The vault leaves and record, byte for byte as the Lite module wrote them on testnet26 (module.py _leaves).
    #[test]
    fn vault_bytes() {
        let owner = owner_of(&SecretKey::from_slice(&[0x42; 32]).unwrap());
        let v = Vault { cents: 10_000, lock_height: 432_500, owner };
        let o = owner.serialize();
        assert_eq!(v.normal_leaf(), [&[0x03, 0x74, 0x99, 0x06, 0xb1, 0x75, 0xbb, 0x02, 0x10, 0x27, 0xbc, 0x20][..], &o, &[0xac]].concat());
        assert_eq!(
            v.emergency_leaf(),
            [&[0x03, 0x74, 0x99, 0x06, 0xb1, 0x75, 0x01, 0x64, 0xbe, 0x91, 0x69, 0xbb, 0x02, 0x10, 0x27, 0xbc, 0x20][..], &o, &[0xac]].concat()
        );
        assert_eq!(mint_record(10_000, 432_500, 0, &owner)[..12], [0x6a, 0x02, b'D', b'D', 0x01, 0x01, 0x02, 0x10, 0x27, 0x03, 0x74, 0x99]);
        assert_eq!(mint_record(10_000, 432_500, 0, &owner)[13], 0x00, "tier 0 is an empty push");
        assert_eq!(mint_record(10_000, 432_500, 3, &owner)[13..15], [0x01, 0x03]);
        assert_eq!(v.control().len(), 65);
    }

    fn coin(n: u8, value: u64, script: Vec<u8>) -> Utxo {
        Utxo { outpoint: OutPoint { txid: Hash256([n; 32]), vout: n as u32 }, value, script }
    }

    #[test]
    fn mint_then_redeem() {
        let p = &DIGIBYTE_TEST;
        let key = SecretKey::from_slice(&[0x31; 32]).unwrap();
        let pk = PublicKey::from_secret_key(SECP256K1, &key);
        let h = hash160(&pk.serialize());
        let (p2pkh, p2wpkh) = (arcade_ledger::address::p2pkh_script(&h), arcade_ledger::address::p2wpkh_script(&h));
        let own = crate::taproot::p2tr_script(&crate::taproot::output_key(&pk).unwrap());
        let dgb = vec![coin(1, 300_000 * 100_000_000, p2wpkh.clone()), coin(2, 50 * 100_000_000, p2pkh.clone())];
        let collateral = required_collateral(10_000, 0, 10_000, 30_000).unwrap();
        let m = build_mint(p, &key, &dgb, &p2pkh, 10_000, 0, 432_399, collateral).unwrap();
        assert_eq!(m.tx.version, MINT_VERSION);
        assert_eq!(m.lock_height, 432_740);
        let v = arcade_ledger::digidollar::mint_vault(&m.tx).expect("the ledger reads our mint");
        assert_eq!((v.vout, v.collateral, v.cents, v.lock_height, v.tier, v.dollars_vout), (0, collateral, 10_000, 432_740, 0, Some(1)));
        assert_eq!(v.owner, owner_of(&key).serialize());
        let dd = arcade_ledger::digidollar::read(&m.tx).unwrap();
        assert_eq!(dd.outputs, vec![(1, crate::taproot::output_key(&pk).unwrap().serialize(), 10_000)]);
        // Refused: a Taproot change, a mint under $100, more than the wallet holds.
        assert!(build_mint(p, &key, &dgb, &own, 10_000, 0, 432_399, collateral).is_err());
        assert!(build_mint(p, &key, &dgb, &p2pkh, 9_999, 0, 432_399, collateral).is_err());
        assert!(build_mint(p, &key, &dgb, &p2pkh, 10_000, 0, 432_399, 400_000 * 100_000_000).is_err());

        // Redeem: the vault, our minted dollars plus $5 more (so $5 comes back), a P2PKH fee coin.
        let vault = Vault { cents: 10_000, lock_height: m.lock_height, owner: owner_of(&key) };
        let vault_coin = Utxo { outpoint: OutPoint { txid: m.tx.txid, vout: 0 }, value: collateral, script: vault.script() };
        assert_eq!(vault_coin.script, m.tx.outputs[0].script_pubkey);
        let held = vec![
            Held { coin: Utxo { outpoint: OutPoint { txid: m.tx.txid, vout: 1 }, value: 0, script: own.clone() }, cents: 10_000 },
            Held { coin: coin(7, 0, own.clone()), cents: 500 },
        ];
        let fee_coins = vec![coin(9, 2 * 100_000_000, p2pkh.clone()), coin(8, 3 * 100_000_000, p2wpkh.clone())];
        let r = build_redeem(p, &key, &vault_coin, &vault, &held, &fee_coins, &p2wpkh, 10_500).unwrap();
        assert_eq!((r.tx.version, r.tx.lock_time, r.burned, r.change_cents), (REDEEM_VERSION, 432_740, 10_500, 0));
        assert_eq!(r.tx.outputs[0].value, collateral);
        assert!(r.tx.inputs.iter().all(|i| i.sequence == WAITS));
        // Burning only the minted $100 of $105 held gives $5 back with a "DD" 3 record.
        let r = build_redeem(p, &key, &vault_coin, &vault, &held, &fee_coins[..1], &p2wpkh, 10_000).unwrap();
        assert_eq!((r.burned, r.change_cents), (10_000, 0));
        let held2 = vec![Held { coin: coin(6, 0, own.clone()), cents: 10_500 }];
        let r = build_redeem(p, &key, &vault_coin, &vault, &held2, &fee_coins[..1], &p2wpkh, 10_000).unwrap();
        assert_eq!((r.burned, r.change_cents), (10_500, 500));
        let dd = arcade_ledger::digidollar::read(&r.tx).unwrap();
        assert_eq!((dd.kind, dd.record.clone()), (arcade_ledger::digidollar::DdKind::Redeem, vec![500]));
        // Positive outputs: the whole vault plus change, never more than vault + fee coins.
        let pos: u64 = r.tx.outputs.iter().map(|o| o.value).sum();
        assert!(pos >= collateral && pos <= collateral + 2 * 100_000_000);
        // Refused: too few dollars, no fee coin, another key's vault.
        assert!(build_redeem(p, &key, &vault_coin, &vault, &held[1..], &fee_coins, &p2wpkh, 10_000).is_err());
        assert!(build_redeem(p, &key, &vault_coin, &vault, &held, &[], &p2wpkh, 10_000).is_err());
        let other = SecretKey::from_slice(&[0x32; 32]).unwrap();
        assert!(build_redeem(p, &other, &vault_coin, &vault, &held, &fee_coins, &p2wpkh, 10_000).is_err());
    }
}
