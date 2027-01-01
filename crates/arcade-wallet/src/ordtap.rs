//! Writing an ord inscription the Litecoin way (ord-litecoin, as chikun.market's inscriber does), as the ord index
//! (arcade-ledger ordwit.rs) reads it: a commit pays a Taproot output whose one leaf is
//!
//!   <x-only key> OP_CHECKSIG OP_FALSE OP_IF "ord" 1 <content type> [7 <metaprotocol>] [5 <metadata> ...] 0 <body> ... OP_ENDIF
//!
//! (tags and the body as plain pushes, never OP_1: a push number curses it before the jubilee; the body and the
//! metadata in pushes of up to 520 bytes), and one reveal spends it by that leaf (witness: the Schnorr signature,
//! the leaf script, its control block), paying the postage to where the inscription goes. Its id is the reveal's
//! txid + "i0". A commit whose reveal never went out comes back by the key path (no leaf shown, nothing inscribed).

use crate::taproot::{self, SpentInput};
use crate::tx::{push, Utxo};
use arcade_chain::encode::write_varint;
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, OutPoint, Tx};
use secp256k1::{Keypair, SecretKey, XOnlyPublicKey, SECP256K1};

/// The largest push a script may hold (and ord's body and metadata pieces).
pub const PUSH: usize = 520;
/// Litecoin Core (as Bitcoin Core) relays a transaction of at most 400,000 weight units (MAX_STANDARD_TX_WEIGHT).
pub const MAX_WEIGHT: u64 = 400_000;
/// The longest content type taken (as the Doginals writer).
pub const MAX_CTYPE: usize = 255;
/// The inscription's coin on Litecoin: 3,000 litoshis, chikun.market's INSCRIPTION_POSTAGE, raised to Litecoin's dust
/// limit for the output it pays ([`postage_for`]).
pub const POSTAGE: u64 = 3_000;
/// Litecoin Core's dust relay fee (policy.h DUST_RELAY_TX_FEE): 30,000 litoshis per 1,000 bytes.
pub const DUST_RELAY_PER_KB: u64 = 30_000;

/// The smallest output Litecoin relays to `script` (GetDustThreshold): the output's size and the input that would
/// spend it (a witness program's at a quarter), at [`DUST_RELAY_PER_KB`]. A Legacy (P2PKH) address takes 5,460
/// litoshis, Taproot 3,300, native SegWit 2,940; a reveal paying less is refused as dust.
pub fn dust_of(script: &[u8]) -> u64 {
    let n = script.len();
    let witness = (4..=42).contains(&n) && (script[0] == 0 || (0x51..=0x60).contains(&script[0])) && script[1] as usize == n - 2;
    let out = 8 + 1 + n as u64;
    let spend = if witness { 32 + 4 + 1 + 107 / 4 + 4 } else { 32 + 4 + 1 + 107 + 4 };
    (out + spend) * DUST_RELAY_PER_KB / 1000
}

/// The postage a reveal pays to `to`: [`POSTAGE`], or Litecoin's dust limit for that output when it is more.
pub fn postage_for(to: &[u8]) -> u64 {
    POSTAGE.max(dust_of(to))
}
/// Bitcoin (main net and its regtest): ord's own postage, 10,000 sats (TARGET_POSTAGE), and Bitcoin Core's dust relay
/// fee, 3,000 sats per 1,000 bytes (a Legacy output's dust is 546 sats, Taproot's 330).
pub const BTC_POSTAGE: u64 = 10_000;
pub const BTC_DUST_RELAY_PER_KB: u64 = 3_000;

fn bitcoin(p: &ChainParams) -> bool {
    matches!(p.net, "btc" | "btcreg")
}

/// [`dust_of`] on `p`: Bitcoin's dust relay fee on Bitcoin, Litecoin's on every other Taproot chain (Litecoin, Bitcoin
/// testnet4, Junkcoin), where it is the higher of the two.
pub fn dust_on(p: &ChainParams, script: &[u8]) -> u64 {
    if bitcoin(p) {
        dust_of(script) * BTC_DUST_RELAY_PER_KB / DUST_RELAY_PER_KB
    } else {
        dust_of(script)
    }
}

/// [`postage_for`] on `p`: [`BTC_POSTAGE`] on Bitcoin, [`POSTAGE`] elsewhere, raised to that chain's dust limit.
pub fn postage_on(p: &ChainParams, to: &[u8]) -> u64 {
    if bitcoin(p) {
        BTC_POSTAGE.max(dust_on(p, to))
    } else {
        postage_for(to)
    }
}

/// The least fee rate a reveal is sized at: 1 satoshi (litoshi) a vbyte, per 1,000 vbytes: chikun.market's lowest on
/// Litecoin, and Bitcoin Core's minimum relay fee.
pub const MIN_PER_KB: u64 = 1_000;
const VERSION: i32 = 2;
const SEQUENCE: u32 = 0xffff_ffff;

/// The envelope's fields besides the body: the content type (tag 1), and optionally metadata (tag 5, CBOR, in
/// 520-byte pieces) and a metaprotocol (tag 7).
#[derive(Clone, Copy, Debug, Default)]
pub struct Fields<'a> {
    pub content_type: &'a [u8],
    pub metadata: Option<&'a [u8]>,
    pub metaprotocol: Option<&'a [u8]>,
}

/// The leaf script: the key's signature check, then the envelope.
pub fn leaf_script(x: &XOnlyPublicKey, f: &Fields, body: &[u8]) -> Vec<u8> {
    let mut s = Vec::with_capacity(body.len() + body.len() / PUSH * 3 + 128);
    push(&mut s, &x.serialize());
    s.push(0xac); // OP_CHECKSIG
    s.push(0x00); // OP_FALSE
    s.push(0x63); // OP_IF
    push(&mut s, b"ord");
    push(&mut s, &[1]);
    push(&mut s, f.content_type);
    if let Some(m) = f.metaprotocol {
        push(&mut s, &[7]);
        push(&mut s, m);
    }
    for piece in f.metadata.unwrap_or_default().chunks(PUSH) {
        push(&mut s, &[5]);
        push(&mut s, piece);
    }
    s.push(0x00); // the body follows
    for piece in body.chunks(PUSH) {
        push(&mut s, piece);
    }
    s.push(0x68); // OP_ENDIF
    s
}

/// What the commit pays and the reveal spends by.
pub struct Lock {
    /// The leaf script and its hash (the tree's root).
    pub script: Vec<u8>,
    pub leaf: [u8; 32],
    /// The P2TR output script the commit pays.
    pub output: Vec<u8>,
    pub control: Vec<u8>,
}

/// The lock of `key` for this envelope.
pub fn lock(key: &SecretKey, f: &Fields, body: &[u8]) -> Result<Lock, String> {
    if f.content_type.len() > MAX_CTYPE {
        return Err(format!("a content type of at most {MAX_CTYPE} bytes"));
    }
    if f.metaprotocol.is_some_and(|m| m.len() > PUSH) {
        return Err(format!("a metaprotocol of at most {PUSH} bytes"));
    }
    let (internal, _) = Keypair::from_secret_key(SECP256K1, key).x_only_public_key();
    let script = leaf_script(&internal, f, body);
    let leaf = taproot::tapleaf_hash(&script);
    let (q, parity) = taproot::leaf_output(&internal, &leaf).ok_or("the key can't be tweaked")?;
    Ok(Lock { output: taproot::p2tr_script(&q), control: taproot::control_block(&internal, parity), script, leaf })
}

/// A one-input, one-output transaction with a witness: (raw, weight).
fn segwit_tx(p: &ChainParams, prev: OutPoint, out: (u64, &[u8]), witness: &[Vec<u8>]) -> Result<(Vec<u8>, u64), String> {
    if !p.format.segwit || p.format.tx_time {
        return Err(format!("{} has no Taproot", p.name));
    }
    let mut body = Vec::new();
    write_varint(&mut body, 1);
    body.extend_from_slice(&prev.txid.0);
    body.extend_from_slice(&prev.vout.to_le_bytes());
    body.push(0); // no scriptSig
    body.extend_from_slice(&SEQUENCE.to_le_bytes());
    write_varint(&mut body, 1);
    body.extend_from_slice(&out.0.to_le_bytes());
    write_varint(&mut body, out.1.len() as u64);
    body.extend_from_slice(out.1);
    let mut wit = Vec::new();
    write_varint(&mut wit, witness.len() as u64);
    for item in witness {
        write_varint(&mut wit, item.len() as u64);
        wit.extend_from_slice(item);
    }
    let mut raw = VERSION.to_le_bytes().to_vec();
    raw.extend_from_slice(&[0, 1]);
    raw.extend_from_slice(&body);
    raw.extend_from_slice(&wit);
    raw.extend_from_slice(&0u32.to_le_bytes());
    // Base size (no marker, flag or witness) x 3 + the whole.
    let base = 4 + body.len() as u64 + 4;
    Ok((raw, base * 3 + base + 2 + wit.len() as u64))
}

/// The virtual size of a weight (rounded up).
pub fn vsize(weight: u64) -> u64 {
    weight.div_ceil(4)
}

/// The reveal spending `prev` (worth `value`, paying `l.output`) by the leaf, paying `out_value` to `to`.
pub fn reveal(p: &ChainParams, key: &SecretKey, l: &Lock, prev: OutPoint, value: u64, to: &[u8], out_value: u64) -> Result<(Vec<u8>, u64), String> {
    let inputs = [SpentInput { outpoint: prev, sequence: SEQUENCE, amount: value, script: &l.output }];
    let sh = taproot::sighash_script(0x00, VERSION, 0, &inputs, &[(out_value, to.to_vec())], 0, &l.leaf, 0xffff_ffff);
    let kp = Keypair::from_secret_key(SECP256K1, key);
    let mut aux = [0u8; 32];
    getrandom::getrandom(&mut aux).map_err(|e| format!("no randomness: {e}"))?;
    let sig = taproot::sign(&kp, &sh, &aux);
    segwit_tx(p, prev, (out_value, to), &[sig.to_vec(), l.script.clone(), l.control.clone()])
}

/// The weight of the reveal of a `body_len`-byte body with these fields, paying an output script of `to_len` bytes.
fn weight_of(p: &ChainParams, f: &Fields, body: &[u8], to_len: usize) -> Result<u64, String> {
    let key = SecretKey::from_slice(&[1; 32]).expect("a fixed key");
    let l = lock(&key, f, body)?;
    let prev = OutPoint { txid: Hash256::ZERO, vout: 0 };
    Ok(segwit_tx(p, prev, (0, &vec![0u8; to_len]), &[vec![0u8; 64], l.script, l.control])?.1)
}

/// What the reveal of this envelope pays at `per_kb` (per 1,000 vbytes, at least [`MIN_PER_KB`]), paying an output
/// script of `to_len` bytes, and its weight: refused over [`MAX_WEIGHT`]. A Schnorr signature is always 64 bytes, so
/// the size is exact.
pub fn reveal_fee(p: &ChainParams, f: &Fields, body: &[u8], to_len: usize, per_kb: u64) -> Result<(u64, u64), String> {
    let weight = weight_of(p, f, body, to_len)?;
    if weight > MAX_WEIGHT {
        return Err(format!(
            "on {} one reveal may weigh at most {MAX_WEIGHT} units (Litecoin's standard limit; this one {weight}): at most about {} bytes of content",
            p.name,
            max_body(p, f)
        ));
    }
    Ok((crate::tx::fee_for_size(p, vsize(weight), per_kb.max(MIN_PER_KB)), weight))
}

/// The most content one reveal takes with these fields, to a P2TR address (the longest usual output), within
/// [`MAX_WEIGHT`].
pub fn max_body(p: &ChainParams, f: &Fields) -> usize {
    let fits = |n: usize| weight_of(p, f, &vec![0u8; n], 34).is_ok_and(|w| w <= MAX_WEIGHT);
    let (mut lo, mut hi) = (0usize, MAX_WEIGHT as usize);
    if !fits(0) {
        return 0;
    }
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if fits(mid) { lo = mid } else { hi = mid }
    }
    lo
}

/// A Litecoin ord inscription, both transactions signed.
pub struct OrdTap {
    pub commit: Tx,
    pub reveal: Vec<u8>,
    /// The reveal's txid: the inscription is "<txid>i0".
    pub txid: Hash256,
    pub reveal_fee: u64,
    pub weight: u64,
}

/// Inscribe `body` from the wallet's coins (already free of inscriptions: arcaded's ordsafe), any of its address
/// kinds signed by `keys` (crate::tx::sign_keys), change to `change`: the commit pays `key`'s lock the reveal's fee
/// plus `postage`; the reveal pays `postage` to `to`, where the inscription lands.
#[allow(clippy::too_many_arguments)]
pub fn inscribe(
    p: &ChainParams,
    key: &SecretKey,
    keys: &[SecretKey],
    coins: &[Utxo],
    change: &[u8],
    f: &Fields,
    body: &[u8],
    to: &[u8],
    postage: u64,
    per_kb: u64,
    dust: u64,
    time: u32,
) -> Result<OrdTap, String> {
    let per_kb = per_kb.max(MIN_PER_KB);
    let (fee, weight) = reveal_fee(p, f, body, to.len(), per_kb)?;
    let l = lock(key, f, body)?;
    // The lock is a Taproot output too, and the network relays none under its dust limit: a few bytes to a SegWit
    // address at the lowest rate made one of 3,140 litoshis where Litecoin asks 3,300. The rest goes to the reveal's fee.
    let mut fee = fee.max(dust_on(p, &l.output).saturating_sub(postage));
    let build = |fee: u64, dust: u64| crate::tx::build_send_keys(p, &l.output, postage + fee, keys, coins, change, per_kb, dust, time);
    let mut commit = build(fee, dust)?;
    // Change the network wouldn't relay goes to the fee, as `dust` has it where that is the chain's own limit.
    let least = dust_on(p, change);
    if commit.outputs.iter().any(|o| o.script_pubkey == change && o.value < least) {
        fee = fee.max(least.saturating_sub(postage));
        commit = build(fee, dust.max(least))?;
    }
    let vout = commit.outputs.iter().position(|o| o.script_pubkey == l.output).ok_or("the commit doesn't pay the lock")? as u32;
    let (raw, w) = reveal(p, key, &l, OutPoint { txid: commit.txid, vout }, postage + fee, to, postage)?;
    debug_assert_eq!(w, weight);
    let txid = Tx::parse_with(&raw, &p.format).map_err(|e| format!("built a reveal that doesn't parse: {e}"))?.txid;
    Ok(OrdTap { commit, reveal: raw, txid, reveal_fee: fee, weight })
}

/// Whether `key` is the one that locked `commit`'s coin for `reveal` (so [`sweep`] can spend it).
pub fn holds(p: &ChainParams, key: &SecretKey, commit: &[u8], reveal: &[u8]) -> bool {
    let (Ok(c), Ok(r)) = (Tx::parse_with(commit, &p.format), Tx::parse_with(reveal, &p.format)) else { return false };
    let Some(script) = r.inputs.first().and_then(|i| i.witness.get(1)) else { return false };
    let Some(kp) = taproot::tweaked_keypair(key, Some(&taproot::tapleaf_hash(script))) else { return false };
    let output = taproot::p2tr_script(&kp.x_only_public_key().0);
    c.outputs.iter().any(|o| o.script_pubkey == output)
}

/// A stopped inscription's commit coin back to `to` by the key path (the leaf is never shown, so nothing is
/// inscribed): the commit and the unsent reveal (its leaf script) as signed; (raw, fee).
pub fn sweep(p: &ChainParams, key: &SecretKey, commit: &[u8], reveal: &[u8], to: &[u8], per_kb: u64) -> Result<(Vec<u8>, u64), String> {
    let c = Tx::parse_with(commit, &p.format).map_err(|e| e.to_string())?;
    let r = Tx::parse_with(reveal, &p.format).map_err(|e| e.to_string())?;
    let w = &r.inputs.first().ok_or("the reveal has no input")?.witness;
    let script = w.get(1).filter(|_| w.len() == 3).ok_or("the reveal's leaf script can't be read")?;
    let leaf = taproot::tapleaf_hash(script);
    let kp = taproot::tweaked_keypair(key, Some(&leaf)).ok_or("the key can't be tweaked")?;
    let output = taproot::p2tr_script(&kp.x_only_public_key().0);
    let vout = c.outputs.iter().position(|o| o.script_pubkey == output).ok_or("the commit doesn't pay this key's lock")?;
    let (prev, value) = (OutPoint { txid: c.txid, vout: vout as u32 }, c.outputs[vout].value);
    let (_, weight) = segwit_tx(p, prev, (value, to), &[vec![0u8; 64]])?;
    let fee = crate::tx::fee_for_size(p, vsize(weight), per_kb.max(MIN_PER_KB));
    let back = value.checked_sub(fee).filter(|v| *v > 0).ok_or("the lock holds less than the fee to sweep it")?;
    let inputs = [SpentInput { outpoint: prev, sequence: SEQUENCE, amount: value, script: &output }];
    let sh = taproot::sighash_default(VERSION, 0, &inputs, &[(back, to.to_vec())], 0);
    let mut aux = [0u8; 32];
    getrandom::getrandom(&mut aux).map_err(|e| format!("no randomness: {e}"))?;
    let (raw, _) = segwit_tx(p, prev, (back, to), &[taproot::sign(&kp, &sh, &aux).to_vec()])?;
    Ok((raw, fee))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::params::by_key;
    use secp256k1::PublicKey;

    /// Litecoin's dust limits (GetDustThreshold at 30,000 litoshis/kB): a live reveal paying 3,000 to a Legacy address
    /// was refused as dust (2026-12-01).
    #[test]
    fn postage_clears_litecoins_dust() {
        let p2pkh = [&[0x76, 0xa9, 0x14][..], &[0; 20], &[0x88, 0xac]].concat();
        let p2wpkh = [&[0x00, 0x14][..], &[0; 20]].concat();
        let p2tr = [&[0x51, 0x20][..], &[0; 32]].concat();
        assert_eq!((dust_of(&p2pkh), dust_of(&p2wpkh), dust_of(&p2tr)), (5_460, 2_940, 3_300));
        assert_eq!((postage_for(&p2pkh), postage_for(&p2wpkh), postage_for(&p2tr)), (5_460, 3_000, 3_300));
        let btc = arcade_chain::params::by_key("btc").unwrap();
        let ltc = arcade_chain::params::by_key("ltc").unwrap();
        assert_eq!((dust_on(btc, &p2pkh), dust_on(btc, &p2wpkh), dust_on(btc, &p2tr)), (546, 294, 330));
        assert_eq!((postage_on(btc, &p2pkh), postage_on(btc, &p2tr)), (10_000, 10_000));
        assert_eq!((postage_on(ltc, &p2pkh), postage_on(ltc, &p2tr)), (5_460, 3_300));
    }

    fn wallet(key: &SecretKey, value: u64) -> (Vec<u8>, Vec<Utxo>) {
        let pk = PublicKey::from_secret_key(SECP256K1, key);
        let own = arcade_ledger::address::p2wpkh_script(&arcade_ledger::address::hash160(&pk.serialize()));
        (own.clone(), vec![Utxo { outpoint: OutPoint { txid: Hash256([4; 32]), vout: 0 }, value, script: own }])
    }

    /// A multi-push body on Litecoin and its testnet: the ord index's own reader (ordwit) gets the content type,
    /// metadata, metaprotocol and body back, uncursed (input 0, offset 0, no push numbers); the reveal spends the
    /// commit's lock by the leaf, the signature checks against the script-path sighash, and the values add up.
    #[test]
    fn a_litecoin_inscription_reads_back() {
        for k in ["ltc", "ltctest"] {
            let p = by_key(k).unwrap();
            let key = SecretKey::from_slice(&[9; 32]).unwrap();
            let (own, coins) = wallet(&key, 50_000_000);
            let body: Vec<u8> = (0..5_000u32).map(|i| (i * 13 % 251) as u8).collect();
            let meta = vec![0xa1, 0x64, b'n', b'a', b'm', b'e', 0x63, b'f', b'o', b'x'];
            let f = Fields { content_type: b"image/png", metadata: Some(&meta), metaprotocol: Some(b"brc-20") };
            let g = inscribe(p, &key, std::slice::from_ref(&key), &coins, &own, &f, &body, &own, POSTAGE, 20_000, 1_000, 0).unwrap();
            let r = Tx::parse_with(&g.reveal, &p.format).unwrap();
            assert_eq!(r.txid, g.txid);
            assert_eq!(r.inputs[0].prevout.txid, g.commit.txid);
            let e = arcade_ledger::ordwit::envelopes(&r);
            assert_eq!(e.len(), 1);
            assert_eq!(e[0].content_type.as_deref(), Some(&b"image/png"[..]));
            assert_eq!(e[0].body.as_deref(), Some(&body[..]));
            assert_eq!(e[0].metadata.as_deref(), Some(&meta[..]));
            assert_eq!(e[0].metaprotocol.as_deref(), Some(&b"brc-20"[..]));
            assert!(!e[0].pushnum && !e[0].stutter && !e[0].duplicate_field && !e[0].incomplete_field && !e[0].unrecognized_even_field);
            assert_eq!((e[0].input, e[0].offset), (0, 0));
            // The lock: the commit pays it the postage and the reveal's fee; the reveal pays the postage on.
            let l = lock(&key, &f, &body).unwrap();
            let vout = r.inputs[0].prevout.vout as usize;
            assert_eq!(g.commit.outputs[vout].script_pubkey, l.output);
            assert_eq!(g.commit.outputs[vout].value, POSTAGE + g.reveal_fee);
            assert_eq!((r.outputs.len(), r.outputs[0].value, r.outputs[0].script_pubkey.clone()), (1, POSTAGE, own.clone()));
            // The fee: the reveal's vsize at 20 litoshis a vbyte.
            let ws = r.inputs[0].witness.iter().map(|w| w.len()).collect::<Vec<_>>();
            assert_eq!(ws[0], 64);
            assert_eq!(g.reveal_fee, (vsize(g.weight) * 20_000).div_ceil(1000));
            assert!(g.weight <= MAX_WEIGHT);
            // The witness: signature, leaf, control block; the signature is the leaf key's over the script-path sighash.
            assert_eq!(r.inputs[0].witness[1], l.script);
            assert_eq!(r.inputs[0].witness[2], l.control);
            let x = Keypair::from_secret_key(SECP256K1, &key).x_only_public_key().0;
            let inputs = [SpentInput { outpoint: r.inputs[0].prevout, sequence: SEQUENCE, amount: POSTAGE + g.reveal_fee, script: &l.output }];
            let sh = taproot::sighash_script(0, r.version, r.lock_time, &inputs, &[(POSTAGE, own.clone())], 0, &l.leaf, 0xffff_ffff);
            assert!(taproot::verify(&x, &sh, &r.inputs[0].witness[0]));
            // The control block's key and parity give the commit's output key.
            let (q, parity) = taproot::leaf_output(&x, &l.leaf).unwrap();
            assert_eq!(l.control[0], 0xc0 | parity.to_u8());
            assert_eq!(taproot::p2tr_script(&q), l.output);
            // The commit: what it spends = what it pays + its fee.
            let paid: u64 = g.commit.outputs.iter().map(|o| o.value).sum();
            assert!(paid < 50_000_000);
        }
    }

    /// Libbitcoinconsensus (Bitcoin Core's script checker; Litecoin's Taproot rules are the same) passes the reveal's
    /// script-path spend and the key-path sweep.
    #[test]
    fn consensus_takes_the_reveal_and_the_sweep() {
        let p = by_key("ltc").unwrap();
        let key = SecretKey::from_slice(&[11; 32]).unwrap();
        let (own, coins) = wallet(&key, 10_000_000);
        let f = Fields { content_type: b"text/plain;charset=utf-8", metadata: None, metaprotocol: None };
        let body = vec![b'a'; 1_300];
        let g = inscribe(p, &key, std::slice::from_ref(&key), &coins, &own, &f, &body, &own, POSTAGE, 1_000, 1_000, 0).unwrap();
        let l = lock(&key, &f, &body).unwrap();
        let value = POSTAGE + g.reveal_fee;
        use arcade_chain::params::{SCRIPT_CHECKLOCKTIMEVERIFY, SCRIPT_CHECKSEQUENCEVERIFY, SCRIPT_DERSIG, SCRIPT_NULLDUMMY, SCRIPT_P2SH, SCRIPT_TAPROOT, SCRIPT_WITNESS};
        let flags = SCRIPT_P2SH | SCRIPT_DERSIG | SCRIPT_NULLDUMMY | SCRIPT_CHECKLOCKTIMEVERIFY | SCRIPT_CHECKSEQUENCEVERIFY | SCRIPT_WITNESS | SCRIPT_TAPROOT;
        let spent = [bitcoinconsensus::Utxo { script_pubkey: l.output.as_ptr(), script_pubkey_len: l.output.len() as u32, value: value as i64 }];
        bitcoinconsensus::verify_with_flags(&l.output, value, &g.reveal, Some(&spent), 0, flags).unwrap();
        // A changed leaf (another body) doesn't spend this lock.
        let other = lock(&key, &f, &[b'b'; 1_300]).unwrap();
        let (bad, _) = reveal(p, &key, &Lock { output: l.output.clone(), ..other }, Tx::parse_with(&g.reveal, &p.format).unwrap().inputs[0].prevout, value, &own, POSTAGE).unwrap();
        assert!(bitcoinconsensus::verify_with_flags(&l.output, value, &bad, Some(&spent), 0, flags).is_err());
        // Stopped before the reveal: the key path brings the coin back, showing no leaf.
        assert!(holds(p, &key, &g.commit.raw, &g.reveal) && !holds(p, &SecretKey::from_slice(&[0x77; 32]).unwrap(), &g.commit.raw, &g.reveal));
        let (raw, fee) = sweep(p, &key, &g.commit.raw, &g.reveal, &own, 20_000).unwrap();
        let s = Tx::parse_with(&raw, &p.format).unwrap();
        assert_eq!(s.inputs[0].witness.len(), 1);
        assert_eq!(s.outputs[0].value + fee, value);
        assert!(arcade_ledger::ordwit::envelopes(&s).is_empty());
        bitcoinconsensus::verify_with_flags(&l.output, value, &raw, Some(&spent), 0, flags).unwrap();
    }

    /// Litecoin's 400,000 weight: the largest body [`max_body`] names fits in one reveal, a little more is refused
    /// with the reason; empty bodies and long content types.
    #[test]
    fn the_weight_limit_holds() {
        let p = by_key("ltc").unwrap();
        let f = Fields { content_type: b"image/webp", metadata: None, metaprotocol: None };
        let most = max_body(p, &f);
        assert!((390_000..400_000).contains(&most), "{most}");
        let (_, w) = reveal_fee(p, &f, &vec![0; most], 34, 1_000).unwrap();
        assert!(w <= MAX_WEIGHT && MAX_WEIGHT - w < 8, "{w}");
        let e = reveal_fee(p, &f, &vec![0; most + 1], 34, 1_000).unwrap_err();
        assert!(e.contains("400000") && e.contains(&format!("at most about {most} bytes")), "{e}");
        // 1 litoshi a vbyte at least.
        let (fee, w) = reveal_fee(p, &f, b"hi", 34, 0).unwrap();
        assert_eq!(fee, vsize(w));
        assert!(reveal_fee(p, &f, b"", 34, 1_000).is_ok());
        let long = vec![b'a'; MAX_CTYPE + 1];
        assert!(lock(&SecretKey::from_slice(&[1; 32]).unwrap(), &Fields { content_type: &long, ..f }, b"x").is_err());
        assert!(reveal_fee(by_key("doge").unwrap(), &f, b"x", 34, 1_000).is_err(), "no Taproot on Dogecoin");
    }
}
