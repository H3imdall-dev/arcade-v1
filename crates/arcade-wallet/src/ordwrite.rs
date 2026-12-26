//! Writing a one-piece ord inscription the Pepecoin/Dogecoin scriptSig way (Pepinals, Doginals), as the ord index
//! (arcade-ledger ord.rs) reads it: a commit pays a P2SH lock of the key,
//!   redeem: <pubkey> OP_CHECKSIGVERIFY OP_DROP x (pushes) OP_TRUE
//! and the reveal spends it with  "ord" <1> <content type> <0> <body> <sig> <redeem>, the inscription landing on the
//! reveal's first output. One piece holds a body of up to 520 bytes (one push), which is every DRC-20 / PRC-20 note.

use crate::legacy::{self, In, Shape, ALL};
use crate::tx::{push, TxOutSpec, Utxo};
use arcade_chain::params::ChainParams;
use arcade_chain::{OutPoint, Tx};
use secp256k1::{PublicKey, SecretKey, SECP256K1};

pub const MAX_BODY: usize = 520;

fn envelope(ctype: &[u8], body: &[u8]) -> Vec<Vec<u8>> {
    vec![b"ord".to_vec(), vec![1], ctype.to_vec(), vec![], body.to_vec()]
}

fn push_item(s: &mut Vec<u8>, item: &[u8]) {
    match item {
        [] => s.push(0x00),
        [n] if (1..=16).contains(n) => s.push(0x50 + n),
        _ => push(s, item),
    }
}

/// The lock the commit pays: the key's signature, then every envelope push dropped, then true.
pub fn redeem(pk: &PublicKey, pushes: usize) -> Vec<u8> {
    let mut r = Vec::new();
    push(&mut r, &pk.serialize());
    r.push(0xad); // OP_CHECKSIGVERIFY
    let mut left = pushes;
    while left >= 2 {
        r.push(0x6d); // OP_2DROP
        left -= 2;
    }
    if left == 1 {
        r.push(0x75); // OP_DROP
    }
    r.push(0x51); // OP_TRUE
    r
}

/// The P2SH script a commit pays for this body, and its redeem script.
pub fn commit_lock(pk: &PublicKey, ctype: &str, body: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let r = redeem(pk, envelope(ctype.as_bytes(), body).len());
    (arcade_ledger::address::p2sh_script(&arcade_ledger::address::hash160(&r)), r)
}

/// The reveal of `body` spending the commit coin `commit` (worth `value`), paying `outputs` (the inscription lands
/// on the first output's first coin).
pub fn reveal(p: &ChainParams, key: &SecretKey, commit: OutPoint, ctype: &str, body: &[u8], outputs: Vec<(u64, Vec<u8>)>, time: u32) -> Result<Vec<u8>, String> {
    let pk = PublicKey::from_secret_key(SECP256K1, key);
    let env = envelope(ctype.as_bytes(), body);
    let r = redeem(&pk, env.len());
    let shape = Shape { version: 1, time: p.format.tx_time.then_some(time), prefix: legacy::prefix(p), inputs: vec![In { prevout: commit, sequence: 0xffff_ffff }], outputs, lock_time: 0 };
    let d = legacy::sighash(&shape, 0, &r, ALL)?;
    let mut ss = Vec::new();
    for item in &env {
        push_item(&mut ss, item);
    }
    push(&mut ss, &legacy::sign_for(p, key, &d, ALL));
    push(&mut ss, &r);
    Ok(legacy::serialize(&shape, &[ss]))
}

pub struct Inscription {
    pub commit: Tx,
    pub reveal: Vec<u8>,
    pub reveal_txid: String,
}

/// Inscribe `body` (one piece) from `key`'s P2PKH coins, the inscription going to `to` with `value`; the reveal
/// pays `reveal_fee`. Coins are the key's own, sorted largest first; change goes back to the key.
pub fn inscribe(p: &ChainParams, key: &SecretKey, coins: &[Utxo], ctype: &str, body: &[u8], to: &[u8], value: u64, reveal_fee: u64, fee_per_kb: u64, dust: u64, time: u32) -> Result<Inscription, String> {
    if body.is_empty() || body.len() > MAX_BODY {
        return Err(format!("a one-piece inscription holds 1 to {MAX_BODY} bytes"));
    }
    let pk = PublicKey::from_secret_key(SECP256K1, key);
    let env = envelope(ctype.as_bytes(), body);
    let r = redeem(&pk, env.len());
    let lock = arcade_ledger::address::p2sh_script(&arcade_ledger::address::hash160(&r));
    let commit = crate::tx::build_send(p, &lock, value + reveal_fee, key, coins, fee_per_kb, dust, time).map_err(|e| e.to_string())?;
    let vout = commit.outputs.iter().position(|o| o.script_pubkey == lock).ok_or("the commit doesn't pay the lock")? as u32;
    let shape = Shape {
        version: 1,
        time: p.format.tx_time.then_some(time),
        prefix: legacy::prefix(p),
        inputs: vec![In { prevout: OutPoint { txid: commit.txid, vout }, sequence: 0xffff_ffff }],
        outputs: vec![(value, to.to_vec())],
        lock_time: 0,
    };
    let d = legacy::sighash(&shape, 0, &r, ALL)?;
    let mut ss = Vec::new();
    for item in &env {
        push_item(&mut ss, item);
    }
    push(&mut ss, &legacy::sign_for(p, key, &d, ALL));
    push(&mut ss, &r);
    let reveal = legacy::serialize(&shape, &[ss]);
    let txid = Tx::parse_with(&reveal, &p.format).map_err(|e| e.to_string())?.txid.to_hex();
    let _ = TxOutSpec { value, script: to.to_vec() };
    let _ = Utxo { outpoint: OutPoint { txid: commit.txid, vout }, value: value + reveal_fee, script: lock };
    Ok(Inscription { commit, reveal, reveal_txid: txid })
}

/// DogeFeed's envelope (its buildEnvelope): "ord", 1, type, 0, then EVERY 240-byte chunk of the body in the same
/// script, the last one shorter; D:// readers join them (arcade_ledger::dproto::envelope_body).
fn chunked(ctype: &[u8], body: &[u8]) -> Vec<Vec<u8>> {
    let mut v = vec![b"ord".to_vec(), vec![1], ctype.to_vec(), vec![]];
    if body.is_empty() {
        v.push(Vec::new());
    }
    v.extend(body.chunks(240).map(|c| c.to_vec()));
    v
}

/// Dogecoin relays a scriptSig of at most 1,650 bytes.
pub const MAX_SCRIPT_SIG: usize = 1650;

/// The reveal of a chunked (DogeFeed) envelope spending `commit`, paying `outputs`; the inscription lands on the
/// first output. Its scriptSig must stay within [`MAX_SCRIPT_SIG`].
pub fn reveal_chunked(p: &ChainParams, key: &SecretKey, commit: OutPoint, ctype: &str, body: &[u8], outputs: Vec<(u64, Vec<u8>)>, time: u32) -> Result<Vec<u8>, String> {
    let pk = PublicKey::from_secret_key(SECP256K1, key);
    let env = chunked(ctype.as_bytes(), body);
    let r = redeem(&pk, env.len());
    let shape = Shape { version: 1, time: p.format.tx_time.then_some(time), prefix: legacy::prefix(p), inputs: vec![In { prevout: commit, sequence: 0xffff_ffff }], outputs, lock_time: 0 };
    let d = legacy::sighash(&shape, 0, &r, ALL)?;
    let mut ss = Vec::new();
    for item in &env {
        push_item(&mut ss, item);
    }
    push(&mut ss, &legacy::sign_for(p, key, &d, ALL));
    push(&mut ss, &r);
    if ss.len() > MAX_SCRIPT_SIG {
        return Err(format!("the record is too long for one transaction ({} of {MAX_SCRIPT_SIG} script bytes)", ss.len()));
    }
    Ok(legacy::serialize(&shape, &[ss]))
}

/// The P2SH lock a chunked envelope's commit pays.
pub fn chunked_lock(pk: &PublicKey, ctype: &str, body: &[u8]) -> Vec<u8> {
    let r = redeem(pk, chunked(ctype.as_bytes(), body).len());
    arcade_ledger::address::p2sh_script(&arcade_ledger::address::hash160(&r))
}

/// The size a chunked reveal will have (for its fee before it is signed).
pub fn chunked_reveal_size(ctype: &str, body: &[u8], outputs: &[(u64, Vec<u8>)]) -> usize {
    let env = chunked(ctype.as_bytes(), body);
    let script: usize = env.iter().map(|i| i.len() + if i.len() < 76 { 1 } else if i.len() < 256 { 2 } else { 3 }).sum::<usize>() + 74 + 36 + env.len();
    10 + 41 + 3 + script + outputs.iter().map(|(_, s)| 9 + s.len()).sum::<usize>()
}

// ---------------- Doginals: any size, in pieces ----------------

/// A Doginal's body goes in pieces of this many bytes (doginals.js), each its own push.
pub const PIECE: usize = 240;
/// The pushes one reveal carries before its signature and redeem script (doginals.js `MAX_PAYLOAD_LEN`), so its
/// scriptSig stays within [`MAX_SCRIPT_SIG`].
pub const MAX_PARTIAL: usize = 1500;
/// A content type is one push of at most 255 bytes: the Dogecoin readers misread a longer push (their PUSHDATA2
/// quirk, arcade_ledger::ord::push_datas).
pub const MAX_CTYPE: usize = 255;
/// The Dogecoin family's soft dust: each output under 0.01 makes the transaction pay 0.01 more.
pub const SOFT_DUST: u64 = 1_000_000;

/// A countdown number as the readers take it (arcade_ledger::ord::push_number): 0 as OP_0, 1 to 16 as OP_N
/// ([`push_item`]), more as its little-endian bytes, a zero byte added when the top bit is set.
fn num(n: u64) -> Vec<u8> {
    if n == 0 {
        return Vec::new();
    }
    let mut v = n.to_le_bytes().to_vec();
    while v.last() == Some(&0) {
        v.pop();
    }
    if v.last().is_some_and(|b| b & 0x80 != 0) {
        v.push(0);
    }
    v
}

fn item_len(i: &[u8]) -> usize {
    match i {
        [] => 1,
        [n] if (1..=16).contains(n) => 1,
        _ if i.len() < 76 => 1 + i.len(),
        _ if i.len() < 256 => 2 + i.len(),
        _ => 3 + i.len(),
    }
}

/// The pushes of each reveal of a Doginal (doginals.js `inscribe`): "ord", then (N, content type), then
/// (N-1, piece 1), (N-2, piece 2) ... down to (0, the last piece), as many pairs to a reveal as fit in
/// [`MAX_PARTIAL`] bytes; "ord" leads the first. The ord index (arcade_ledger::ord `start` / `more`) follows them
/// reveal by reveal: each later reveal spends the one before.
pub fn partials(ctype: &[u8], body: &[u8]) -> Result<Vec<Vec<Vec<u8>>>, String> {
    if body.is_empty() {
        return Err("nothing to inscribe".into());
    }
    if ctype.is_empty() || ctype.len() > MAX_CTYPE {
        return Err(format!("a content type is 1 to {MAX_CTYPE} bytes"));
    }
    let mut pieces: Vec<&[u8]> = body.chunks(PIECE).collect();
    // A last piece of the single byte 0x81 could only be pushed as OP_1NEGATE (Dogecoin's MINIMALDATA relay rule),
    // which no ord index reads: the piece before it ends a byte sooner, so the last is two bytes.
    if pieces.last() == Some(&&[0x81u8][..]) {
        if pieces.len() == 1 {
            return Err("a body of the single byte 0x81 can't be inscribed (only OP_1NEGATE pushes it)".into());
        }
        let cut = body.len() - 2;
        let start = (pieces.len() - 2) * PIECE;
        pieces.truncate(pieces.len() - 2);
        pieces.push(&body[start..cut]);
        pieces.push(&body[cut..]);
    }
    let n = pieces.len() as u64;
    let mut items: std::collections::VecDeque<Vec<u8>> = [b"ord".to_vec(), num(n), ctype.to_vec()].into_iter().collect();
    for (i, pc) in pieces.iter().enumerate() {
        items.push_back(num(n - 1 - i as u64));
        items.push_back(pc.to_vec());
    }
    let mut out: Vec<Vec<Vec<u8>>> = Vec::new();
    while let Some(first) = items.front().cloned() {
        let mut part: Vec<Vec<u8>> = Vec::new();
        if out.is_empty() {
            part.push(first);
            items.pop_front();
        }
        let mut len: usize = part.iter().map(|i| item_len(i)).sum();
        while items.len() >= 2 && len + item_len(&items[0]) + item_len(&items[1]) <= MAX_PARTIAL {
            len += item_len(&items[0]) + item_len(&items[1]);
            part.push(items.pop_front().unwrap());
            part.push(items.pop_front().unwrap());
        }
        if part.len() < 2 {
            return Err("a piece doesn't fit in a reveal".into());
        }
        out.push(part);
    }
    Ok(out)
}

/// A reveal: `pushes`, the key's signature and the redeem script `r`, spending `prev`, paying `outputs`.
fn sign_partial(p: &ChainParams, key: &SecretKey, prev: OutPoint, pushes: &[Vec<u8>], r: &[u8], outputs: Vec<(u64, Vec<u8>)>, time: u32) -> Result<Vec<u8>, String> {
    let shape = Shape { version: 1, time: p.format.tx_time.then_some(time), prefix: legacy::prefix(p), inputs: vec![In { prevout: prev, sequence: 0xffff_ffff }], outputs, lock_time: 0 };
    let d = legacy::sighash(&shape, 0, r, ALL)?;
    let mut ss = Vec::new();
    for item in pushes {
        push_item(&mut ss, item);
    }
    push(&mut ss, &legacy::sign_for(p, key, &d, ALL));
    push(&mut ss, r);
    if ss.len() > MAX_SCRIPT_SIG {
        return Err(format!("a reveal's script is too long ({} of {MAX_SCRIPT_SIG} bytes)", ss.len()));
    }
    Ok(legacy::serialize(&shape, &[ss]))
}

/// What each reveal of a Doginal pays, in order: its size at `fee_per_kb` (per started kB on the Dogecoin family),
/// the last one 0.01 more there when the inscription's coin (`postage`) is soft dust.
pub fn doginal_fees(p: &ChainParams, ctype: &str, body: &[u8], postage: u64, fee_per_kb: u64) -> Result<Vec<u64>, String> {
    let parts = partials(ctype.as_bytes(), body)?;
    let key = SecretKey::from_slice(&[1; 32]).expect("a fixed key");
    let pk = PublicKey::from_secret_key(SECP256K1, &key);
    // Every output is a P2SH (23 bytes) but the last, which may be a P2PKH (25) or longer: sized for the longest.
    let out = |last: bool| if last { vec![0u8; 34] } else { vec![0u8; 23] };
    let k = parts.len();
    let mut fees = Vec::with_capacity(k);
    for (i, part) in parts.iter().enumerate() {
        let r = redeem(&pk, part.len());
        let raw = sign_partial(p, &key, OutPoint { txid: arcade_chain::Hash256::ZERO, vout: 0 }, part, &r, vec![(postage, out(i + 1 == k))], 0)?;
        // A signature is 71 to 73 bytes: 2 more covers the longest.
        let mut f = crate::tx::fee_for_size(p, raw.len() as u64 + 2, fee_per_kb);
        if i + 1 == k && crate::tx::per_started_kb(p) && postage < SOFT_DUST {
            f += SOFT_DUST;
        }
        fees.push(f);
    }
    Ok(fees)
}

/// A Doginal, every transaction signed: the commit (from the wallet's coins) and the reveals, in the order they go out.
pub struct Doginal {
    pub commit: Tx,
    pub reveals: Vec<Vec<u8>>,
    /// The reveals' txids; the first is the inscription's genesis (its id is "<txid>i0").
    pub txids: Vec<arcade_chain::Hash256>,
    /// What each reveal pays.
    pub fees: Vec<u64>,
}

/// Inscribe `body` of any size from `key`'s coins (already free of inscriptions: arcaded's ordsafe), as Doginals do:
/// a commit pays the first reveal's P2SH lock everything the reveals will pay plus `postage`; each reveal spends
/// the one before (its output 0), carries its pieces in its scriptSig and passes the rest on to the next one's lock;
/// the last pays `postage` to `to`, where the inscription lands. Nothing comes back from the wallet in between, so
/// the reveals spend no other coins and can all be signed now.
#[allow(clippy::too_many_arguments)]
pub fn doginal(p: &ChainParams, key: &SecretKey, coins: &[Utxo], ctype: &str, body: &[u8], to: &[u8], postage: u64, fee_per_kb: u64, dust: u64, time: u32) -> Result<Doginal, String> {
    let pk = PublicKey::from_secret_key(SECP256K1, key);
    let change = arcade_ledger::address::p2pkh_script(&arcade_ledger::address::hash160(&pk.serialize()));
    doginal_from(p, key, std::slice::from_ref(key), coins, &change, ctype, body, to, postage, fee_per_kb, dust, time)
}

/// As [`doginal`], the commit paid from coins of any of the wallet's address kinds (Legacy, nested or native SegWit,
/// Taproot), each signed by whichever of `keys` it belongs to (crate::tx::sign_keys), change to `change`. A DigiByte
/// wallet receives to native SegWit, so its coins are seldom Legacy ones. `key` locks and signs the reveals.
#[allow(clippy::too_many_arguments)]
pub fn doginal_from(
    p: &ChainParams,
    key: &SecretKey,
    keys: &[SecretKey],
    coins: &[Utxo],
    change: &[u8],
    ctype: &str,
    body: &[u8],
    to: &[u8],
    postage: u64,
    fee_per_kb: u64,
    dust: u64,
    time: u32,
) -> Result<Doginal, String> {
    doginal_paying(p, key, keys, coins, change, ctype, body, to, postage, None, fee_per_kb, dust, time)
}

/// Whether a reveal can carry a payment output of `price`: at least `dust` (the smallest output the chain's nodes
/// relay). A free mint has no payment output at all (`None`), never one of 0.
pub fn pay_output_ok(price: Option<u64>, dust: u64) -> Result<(), String> {
    match price {
        Some(v) if v < dust => Err(format!("the price ({v}) is under the smallest output this chain relays ({dust}): the payment could never be sent, so nothing is sent at all")),
        _ => Ok(()),
    }
}

/// What a payment output of `value` adds to its transaction's fee on the Dogecoin family: 0.01 for an output under
/// 0.01 (soft dust), as for the inscription's own coin (see [`doginal_fees`]).
pub fn soft_dust_fee(p: &ChainParams, value: u64) -> u64 {
    if crate::tx::per_started_kb(p) && value < SOFT_DUST { SOFT_DUST } else { 0 }
}

/// As [`doginal_from`], the last reveal also paying `pay` (value, script) in its output 1, after the inscription's
/// output 0: a launch's mint on a coin chain pays the price in the transaction that finishes it (arcade_ledger::
/// ordlaunch). The commit funds it with the rest, so the reveals still spend no other coins.
#[allow(clippy::too_many_arguments)]
pub fn doginal_paying(
    p: &ChainParams,
    key: &SecretKey,
    keys: &[SecretKey],
    coins: &[Utxo],
    change: &[u8],
    ctype: &str,
    body: &[u8],
    to: &[u8],
    postage: u64,
    pay: Option<(u64, &[u8])>,
    fee_per_kb: u64,
    dust: u64,
    time: u32,
) -> Result<Doginal, String> {
    // Before anything is built, let alone sent: the commit goes out first, and a last reveal whose payment output is
    // under the dust limit is refused by the network, leaving the postage, the price and the fees in the lock (review
    // of PR 115, 2026-12-07).
    pay_output_ok(pay.map(|(v, _)| v), dust)?;
    let parts = partials(ctype.as_bytes(), body)?;
    let mut fees = doginal_fees(p, ctype, body, postage, fee_per_kb)?;
    let price = pay.map(|(v, _)| v).unwrap_or(0);
    if let (Some((v, script)), Some(last)) = (pay, fees.last_mut()) {
        // The second output: its value, its script's length and the script.
        *last += crate::tx::fee_for_size(p, 9 + script.len() as u64, fee_per_kb).max(1) + soft_dust_fee(p, v);
    }
    let pk = PublicKey::from_secret_key(SECP256K1, key);
    let reds: Vec<Vec<u8>> = parts.iter().map(|x| redeem(&pk, x.len())).collect();
    let locks: Vec<Vec<u8>> = reds.iter().map(|r| arcade_ledger::address::p2sh_script(&arcade_ledger::address::hash160(r))).collect();
    let total = postage + price + fees.iter().sum::<u64>();
    let commit = crate::tx::build_send_keys(p, &locks[0], total, keys, coins, change, fee_per_kb, dust, time)?;
    let vout = commit.outputs.iter().position(|o| o.script_pubkey == locks[0]).ok_or("the commit doesn't pay the first lock")? as u32;
    let mut prev = OutPoint { txid: commit.txid, vout };
    let mut left = total;
    let (mut reveals, mut txids) = (Vec::new(), Vec::new());
    for (i, part) in parts.iter().enumerate() {
        left -= fees[i];
        let outs = if i + 1 < parts.len() {
            vec![(left, locks[i + 1].clone())]
        } else if let Some((v, script)) = pay {
            vec![(left - v, to.to_vec()), (v, script.to_vec())]
        } else {
            vec![(left, to.to_vec())]
        };
        let raw = sign_partial(p, key, prev, part, &reds[i], outs, time)?;
        let txid = Tx::parse_with(&raw, &p.format).map_err(|e| e.to_string())?.txid;
        prev = OutPoint { txid, vout: 0 };
        reveals.push(raw);
        txids.push(txid);
    }
    debug_assert_eq!(left, postage + price);
    Ok(Doginal { commit, reveals, txids, fees })
}

/// A dummy push for [`sweep_lock`]: nine bytes, which no ord reader takes as a countdown number
/// (arcade_ledger::ord::push_number reads at most eight), so a sweep is never read as a piece.
const SWEEP_PUSH: [u8; 9] = [0; 9];

/// The key (33 bytes) a lock's redeem script `r` asks a signature of.
pub fn lock_key(r: &[u8]) -> Option<&[u8]> {
    (r.len() >= 36 && r[0] == 33 && r[34] == 0xad).then(|| &r[1..34])
}

/// Whether `tx`, which spends one lock (a reveal or a sweep), carries the signature of the key its redeem script names.
pub fn lock_signed(p: &ChainParams, tx: &Tx) -> bool {
    let [input] = &tx.inputs[..] else { return false };
    let Some(pushes) = arcade_ledger::ord::push_datas(&input.script_sig, arcade_ledger::ord::Dialect::Pepecoin) else { return false };
    let [.., sig, r] = &pushes[..] else { return false };
    let Some(key) = lock_key(r) else { return false };
    legacy::sighash(&crate::verify::shape(p, tx), 0, r, ALL).is_ok_and(|d| legacy::verify(key, sig, &d, ALL))
}

/// Spend a Doginal's lock back to `to`: a stopped inscription's last lock (`prev`, worth `value`), under its redeem
/// script `r` (which drops `pushes` items), paying `value - fee`. The scriptSig is `pushes` nine-byte dummies, the
/// signature and the redeem script: never an "ord" start, and no countdown, so no index reads a piece in it. Refused
/// when `key` is not the one the lock names: nobody would take that signature.
#[allow(clippy::too_many_arguments)]
pub fn sweep_lock(p: &ChainParams, key: &SecretKey, prev: OutPoint, value: u64, r: &[u8], pushes: usize, to: &[u8], fee_per_kb: u64, time: u32) -> Result<(Vec<u8>, u64), String> {
    if lock_key(r) != Some(&PublicKey::from_secret_key(SECP256K1, key).serialize()[..]) {
        return Err("the lock names another key than this one: nothing signed".into());
    }
    let dummies: Vec<Vec<u8>> = (0..pushes).map(|_| SWEEP_PUSH.to_vec()).collect();
    let draft = sign_partial(p, key, prev, &dummies, r, vec![(value, to.to_vec())], time)?;
    let fee = crate::tx::fee_for_size(p, draft.len() as u64 + 2, fee_per_kb);
    let back = value.checked_sub(fee).filter(|v| *v > 0).ok_or("the lock holds less than the fee to sweep it")?;
    Ok((sign_partial(p, key, prev, &dummies, r, vec![(back, to.to_vec())], time)?, fee))
}

/// The redeem script and the number of items it drops, from a signed reveal (its scriptSig's last push).
pub fn redeem_of(p: &ChainParams, reveal: &[u8]) -> Option<(Vec<u8>, usize)> {
    let tx = Tx::parse_with(reveal, &p.format).ok()?;
    let pushes = arcade_ledger::ord::push_datas(&tx.inputs.first()?.script_sig, arcade_ledger::ord::Dialect::Pepecoin)?;
    let r = pushes.last()?.clone();
    // <33-byte key> OP_CHECKSIGVERIFY, then OP_2DROP / OP_DROP, then OP_TRUE.
    if r.len() < 36 || r[0] != 33 || r[34] != 0xad || *r.last()? != 0x51 {
        return None;
    }
    let drops: usize = r[35..r.len() - 1].iter().map(|op| match op { 0x6d => 2, 0x75 => 1, _ => 0 }).sum();
    Some((r, drops))
}

#[cfg(test)]
mod doginal_tests {
    use super::*;
    use arcade_ledger::ord::{more, start, Dialect};

    fn coins_of(p: &ChainParams, key: &SecretKey, value: u64) -> (Vec<u8>, Vec<Utxo>) {
        let _ = p;
        let pk = PublicKey::from_secret_key(SECP256K1, key);
        let own = arcade_ledger::address::p2pkh_script(&arcade_ledger::address::hash160(&pk.serialize()));
        (own.clone(), vec![Utxo { outpoint: OutPoint { txid: arcade_chain::Hash256([4; 32]), vout: 0 }, value, script: own }])
    }

    /// The readers' countdown numbers: OP_0, OP_N, then minimal little-endian with a sign byte.
    #[test]
    fn countdown_numbers_read_back() {
        for n in [0u64, 1, 16, 17, 127, 128, 255, 256, 32_767, 32_768, 1_000_000] {
            let v = num(n);
            let mut s = Vec::new();
            push_item(&mut s, &v);
            let got = arcade_ledger::ord::push_datas(&s, Dialect::Dogecoin).unwrap();
            assert_eq!(arcade_ledger::ord::push_number(&got[0]), Some(n), "{n}");
        }
    }

    /// A 10 kB body on Dogecoin and on Pepecoin testnet: every reveal spends the one before, the ord index's own
    /// reader follows the countdown to the end and gets the body back whole, each scriptSig fits, and the values add up.
    #[test]
    fn a_long_doginal_reads_back_whole() {
        for (p, d) in [(&arcade_chain::params::DOGECOIN_MAIN, Dialect::Dogecoin), (&arcade_chain::params::PEPECOIN_TEST, Dialect::Pepecoin)] {
            let key = SecretKey::from_slice(&[7; 32]).unwrap();
            let (own, coins) = coins_of(p, &key, 100_000_000_000);
            let body: Vec<u8> = (0..10_000u32).map(|i| (i * 7 % 251) as u8).collect();
            let g = doginal(p, &key, &coins, "image/png", &body, &own, 100_000, 1_000_000, 1_000_000, 0).unwrap();
            assert!(g.reveals.len() > 1, "a 10 kB body takes several reveals");
            let first = Tx::parse_with(&g.reveals[0], &p.format).unwrap();
            assert_eq!(first.inputs[0].prevout.txid, g.commit.txid);
            let (n, ct, mut r) = start(&first.inputs[0].script_sig, d).unwrap();
            assert_eq!((n as usize, ct.as_slice()), (body.len().div_ceil(PIECE), b"image/png".as_slice()));
            let mut got = r.body.clone();
            for (i, raw) in g.reveals.iter().enumerate().skip(1) {
                let tx = Tx::parse_with(raw, &p.format).unwrap();
                assert_eq!(tx.inputs[0].prevout, OutPoint { txid: g.txids[i - 1], vout: 0 }, "reveal {i} spends the one before");
                assert!(tx.inputs[0].script_sig.len() <= MAX_SCRIPT_SIG);
                r = more(&tx.inputs[0].script_sig, r.left, d).unwrap();
                got.extend_from_slice(&r.body);
            }
            assert_eq!(r.left, 0, "the countdown ends on the last reveal");
            assert_eq!(got, body);
            let last = Tx::parse_with(g.reveals.last().unwrap(), &p.format).unwrap();
            assert_eq!((last.outputs.len(), last.outputs[0].value, last.outputs[0].script_pubkey.as_slice()), (1, 100_000, own.as_slice()));
            let lock_value = g.commit.outputs.iter().find(|o| o.script_pubkey != own).unwrap().value;
            assert_eq!(lock_value, 100_000 + g.fees.iter().sum::<u64>());
            // Every reveal pays at least its size's fee.
            let mut v = lock_value;
            for (i, raw) in g.reveals.iter().enumerate() {
                let out = Tx::parse_with(raw, &p.format).unwrap().outputs[0].value;
                assert_eq!(v - out, g.fees[i]);
                assert!(g.fees[i] >= crate::tx::fee_for_size(p, raw.len() as u64, 1_000_000));
                v = out;
            }
        }
    }

    /// A body whose last piece would be the single byte 0x81 (only OP_1NEGATE pushes it, MINIMALDATA): the piece
    /// before it is a byte shorter, and the ord reader gets the body back whole. Countdowns read back up to 2^24.
    #[test]
    fn a_last_byte_of_0x81_and_big_countdowns() {
        let p = &arcade_chain::params::DOGECOIN_MAIN;
        let key = SecretKey::from_slice(&[9; 32]).unwrap();
        let (own, coins) = coins_of(p, &key, 100_000_000_000);
        let mut body = vec![0x42u8; PIECE * 3];
        body.push(0x81);
        let parts = partials(b"application/octet-stream", &body).unwrap();
        let flat: Vec<&Vec<u8>> = parts.iter().flatten().collect();
        assert!(!flat.iter().any(|i| i.as_slice() == [0x81]), "no lone 0x81 push");
        let g = doginal(p, &key, &coins, "application/octet-stream", &body, &own, 100_000, 1_000_000, 1_000_000, 0).unwrap();
        let first = Tx::parse_with(&g.reveals[0], &p.format).unwrap();
        let (_, _, mut r) = start(&first.inputs[0].script_sig, Dialect::Dogecoin).unwrap();
        let mut got = r.body.clone();
        for raw in g.reveals.iter().skip(1) {
            let tx = Tx::parse_with(raw, &p.format).unwrap();
            r = more(&tx.inputs[0].script_sig, r.left, Dialect::Dogecoin).unwrap();
            got.extend_from_slice(&r.body);
        }
        assert_eq!((r.left, got), (0, body));
        assert!(partials(b"text/plain", &[0x81]).is_err());
        for n in [1u64 << 15, (1 << 15) - 1, 1 << 23, (1 << 24) - 1, 1 << 24] {
            let mut s = Vec::new();
            push_item(&mut s, &num(n));
            let got = arcade_ledger::ord::push_datas(&s, Dialect::Dogecoin).unwrap();
            assert_eq!(arcade_ledger::ord::push_number(&got[0]), Some(n), "{n}");
        }
    }

    /// A stopped Doginal's lock sweeps back: the redeem script comes from the next (unsent) reveal, the sweep is
    /// signed under it, and no ord reader takes the sweep as a piece of the inscription it stops.
    #[test]
    fn a_stopped_lock_sweeps_back() {
        let p = &arcade_chain::params::DOGECOIN_MAIN;
        let key = SecretKey::from_slice(&[11; 32]).unwrap();
        let (own, coins) = coins_of(p, &key, 100_000_000_000);
        let body = vec![0x33u8; 6_000];
        let g = doginal(p, &key, &coins, "image/png", &body, &own, 100_000, 1_000_000, 1_000_000, 0).unwrap();
        // Two reveals out; the third (index 2) never went: sweep what reveal 1 locked.
        let sent = Tx::parse_with(&g.reveals[1], &p.format).unwrap();
        let (r, drops) = redeem_of(p, &g.reveals[2]).unwrap();
        let (raw, fee) = sweep_lock(p, &key, OutPoint { txid: g.txids[1], vout: 0 }, sent.outputs[0].value, &r, drops, &own, 1_000_000, 0).unwrap();
        let tx = Tx::parse_with(&raw, &p.format).unwrap();
        assert_eq!(tx.inputs[0].prevout, OutPoint { txid: g.txids[1], vout: 0 });
        assert_eq!(tx.outputs[0].value, sent.outputs[0].value - fee);
        assert_eq!(tx.outputs[0].script_pubkey, own);
        // The lock it spends is the one reveal 1 paid: hash160 of the redeem script.
        assert_eq!(sent.outputs[0].script_pubkey, arcade_ledger::address::p2sh_script(&arcade_ledger::address::hash160(&r)));
        for d in [Dialect::Dogecoin, Dialect::Pepecoin] {
            assert!(start(&tx.inputs[0].script_sig, d).is_none());
            for left in 1..40 {
                assert!(more(&tx.inputs[0].script_sig, left, d).is_none(), "read as piece {left}");
            }
        }
        // Signed by the lock's own key; with any other, nothing is signed at all.
        assert!(lock_signed(p, &tx));
        let other = SecretKey::from_slice(&[12; 32]).unwrap();
        assert!(sweep_lock(p, &other, OutPoint { txid: g.txids[1], vout: 0 }, sent.outputs[0].value, &r, drops, &own, 1_000_000, 0).is_err());
        let dummies: Vec<Vec<u8>> = (0..drops).map(|_| SWEEP_PUSH.to_vec()).collect();
        let wrong = sign_partial(p, &other, OutPoint { txid: g.txids[1], vout: 0 }, &dummies, &r, vec![(1_000_000, own.clone())], 0).unwrap();
        assert!(!lock_signed(p, &Tx::parse_with(&wrong, &p.format).unwrap()), "signed with another key");
        // The commit's lock too (nothing revealed yet): its redeem from reveal 0.
        assert!(redeem_of(p, &g.reveals[0]).is_some());
    }

    /// A body of one piece is a one-reveal Doginal; a content type the readers would misread is refused.
    #[test]
    fn small_bodies_and_long_types() {
        let p = &arcade_chain::params::DOGECOIN_MAIN;
        let key = SecretKey::from_slice(&[8; 32]).unwrap();
        let (own, coins) = coins_of(p, &key, 10_000_000_000);
        let g = doginal(p, &key, &coins, "text/plain;charset=utf-8", b"hello", &own, 100_000, 1_000_000, 1_000_000, 0).unwrap();
        assert_eq!(g.reveals.len(), 1);
        let tx = Tx::parse_with(&g.reveals[0], &p.format).unwrap();
        let (n, _, r) = start(&tx.inputs[0].script_sig, Dialect::Dogecoin).unwrap();
        assert_eq!((n, r.left, r.body.as_slice()), (1, 0, b"hello".as_slice()));
        // Soft dust: the last reveal pays 0.01 more for a 0.001 postage on Dogecoin.
        assert!(g.fees[0] >= SOFT_DUST);
        assert!(partials(&[b'x'; 256], b"a").is_err());
        assert!(partials(b"text/plain", b"").is_err());
    }

    /// A DigiByte wallet's coins are native SegWit: the commit spends them with a witness, signed by that kind's key,
    /// change to the given address; the reveals stay the Legacy key's scriptSig pieces and spend the commit's lock.
    #[test]
    fn the_commit_spends_segwit_coins() {
        let p = &arcade_chain::params::DIGIBYTE_MAIN;
        let (key, seg) = (SecretKey::from_slice(&[8; 32]).unwrap(), SecretKey::from_slice(&[9; 32]).unwrap());
        let h = arcade_ledger::address::hash160(&PublicKey::from_secret_key(SECP256K1, &seg).serialize());
        let wpkh = arcade_ledger::address::p2wpkh_script(&h);
        let coins = vec![Utxo { outpoint: OutPoint { txid: arcade_chain::Hash256([4; 32]), vout: 0 }, value: 10_000_000, script: wpkh.clone() }];
        let own = coins_of(p, &key, 0).0;
        // Only Legacy coins: the old path finds none to spend.
        assert!(doginal(p, &key, &coins, "text/plain;charset=utf-8", b"hello", &own, 100_000, 1_000_000, 1_000, 0).is_err());
        let g = doginal_from(p, &key, &[key, seg], &coins, &wpkh, "text/plain;charset=utf-8", b"hello", &own, 100_000, 1_000_000, 1_000, 0).unwrap();
        let c = Tx::parse_with(&g.commit.raw, &p.format).unwrap();
        assert_eq!(c.txid, g.commit.txid);
        assert!(c.inputs[0].script_sig.is_empty(), "a native SegWit spend signs in the witness");
        assert_eq!(c.inputs[0].witness.len(), 2);
        assert!(c.outputs.iter().any(|o| o.script_pubkey == wpkh), "change back to the SegWit address");
        let r = Tx::parse_with(&g.reveals[0], &p.format).unwrap();
        assert_eq!(r.inputs[0].prevout.txid, g.commit.txid);
        assert_eq!(start(&r.inputs[0].script_sig, Dialect::Dogecoin).unwrap().2.body.as_slice(), b"hello".as_slice());
    }

    /// A launch's mint on a coin chain: the last reveal pays the inscription's postage in output 0 and the price in
    /// output 1 (where arcade_ledger::ordlaunch looks); the commit funds both and every fee, so nothing is left over.
    #[test]
    fn a_paying_doginal_pays_the_price_in_its_last_reveal() {
        let p = &arcade_chain::params::DIGIBYTE_MAIN;
        let (key, seg) = (SecretKey::from_slice(&[8; 32]).unwrap(), SecretKey::from_slice(&[9; 32]).unwrap());
        let h = arcade_ledger::address::hash160(&PublicKey::from_secret_key(SECP256K1, &seg).serialize());
        let wpkh = arcade_ledger::address::p2wpkh_script(&h);
        let coins = vec![Utxo { outpoint: OutPoint { txid: arcade_chain::Hash256([4; 32]), vout: 0 }, value: 900_000_000, script: wpkh.clone() }];
        let own = coins_of(p, &key, 0).0;
        let payee = arcade_ledger::address::p2pkh_script(&[7; 20]);
        // Long enough for two reveals: the price rides through the first and is paid by the last.
        let body = vec![b'x'; 4_000];
        let g = doginal_paying(p, &key, &[key, seg], &coins, &wpkh, "application/json", &body, &own, 100_000, Some((100_000_000, &payee)), 1_000_000, 1_000, 0).unwrap();
        assert!(g.reveals.len() >= 2);
        let last = Tx::parse_with(g.reveals.last().unwrap(), &p.format).unwrap();
        assert_eq!(last.outputs.len(), 2);
        assert_eq!((last.outputs[0].value, &last.outputs[0].script_pubkey), (100_000, &own));
        assert_eq!((last.outputs[1].value, &last.outputs[1].script_pubkey), (100_000_000, &payee));
        let first = Tx::parse_with(&g.reveals[0], &p.format).unwrap();
        assert_eq!(first.outputs.len(), 1, "only the last reveal pays");
        let c = Tx::parse_with(&g.commit.raw, &p.format).unwrap();
        let lock = c.outputs.iter().find(|o| o.script_pubkey != wpkh).unwrap().value;
        assert_eq!(lock, 100_000 + 100_000_000 + g.fees.iter().sum::<u64>());
        // Without a price it is the plain inscription.
        let plain = doginal_paying(p, &key, &[key, seg], &coins, &wpkh, "application/json", &body, &own, 100_000, None, 1_000_000, 1_000, 0).unwrap();
        assert_eq!(Tx::parse_with(plain.reveals.last().unwrap(), &p.format).unwrap().outputs.len(), 1);

        // Review of PR 115 (2026-12-07): a price under the dust limit built a last reveal the network refuses, after
        // the commit had gone out. Refused before anything is built; a price of 0 is no payment output either.
        for price in [1u64, 999] {
            let e = doginal_paying(p, &key, &[key, seg], &coins, &wpkh, "application/json", &body, &own, 100_000, Some((price, &payee)), 1_000_000, 1_000, 0).err().expect("refused");
            assert!(e.contains("under the smallest output") && e.contains("nothing is sent"), "{e}");
        }
        assert!(doginal_paying(p, &key, &[key, seg], &coins, &wpkh, "application/json", &body, &own, 100_000, Some((0, &payee)), 1_000_000, 1_000, 0).is_err());
        // At the limit it is built, and on the Dogecoin family a payment under 0.01 pays the 0.01 a soft-dust output costs.
        let small = doginal_paying(p, &key, &[key, seg], &coins, &wpkh, "application/json", &body, &own, 100_000, Some((1_000, &payee)), 1_000_000, 1_000, 0).unwrap();
        assert_eq!(Tx::parse_with(small.reveals.last().unwrap(), &p.format).unwrap().outputs[1].value, 1_000);
        assert_eq!(*small.fees.last().unwrap(), *g.fees.last().unwrap() + soft_dust_fee(p, 1_000));
        assert_eq!((soft_dust_fee(&arcade_chain::params::DOGECOIN_MAIN, 999_999), soft_dust_fee(&arcade_chain::params::DOGECOIN_MAIN, SOFT_DUST)), (SOFT_DUST, 0));
    }
}

#[cfg(test)]
mod maker_tests {
    use super::*;
    use arcade_ledger::address::{base58check, hash160, p2pkh_script, p2sh_script, p2wpkh_script};
    use arcade_ledger::ordlaunch::reveal_key;

    fn legacy(p: &ChainParams, key: &SecretKey) -> String {
        base58check(p.p2pkh_version, &hash160(&PublicKey::from_secret_key(SECP256K1, key).serialize()))
    }
    /// A coin of `key`'s at one of its address kinds.
    fn coin(key: &SecretKey, segwit: bool, n: u8) -> Utxo {
        let h = hash160(&PublicKey::from_secret_key(SECP256K1, key).serialize());
        Utxo { outpoint: OutPoint { txid: arcade_chain::Hash256([n; 32]), vout: 0 }, value: 900_000_000, script: if segwit { p2wpkh_script(&h) } else { p2pkh_script(&h) } }
    }
    /// The first reveal and the script of the coin it spends (the commit's lock).
    fn first(p: &ChainParams, g: &Doginal) -> (Tx, Vec<u8>) {
        let tx = Tx::parse_with(&g.reveals[0], &p.format).unwrap();
        let spent = g.commit.outputs[tx.inputs[0].prevout.vout as usize].script_pubkey.clone();
        (tx, spent)
    }

    /// Review of PR 115 (2026-12-07): a launch's maker was the address its commit's first input spent from. A wallet
    /// spends every address kind of its key, so a manifest's commit and its launch's could start with different ones
    /// and the maker's own launch never counted. The maker is the key that signs the reveal, whatever paid.
    #[test]
    fn the_maker_is_the_key_that_signs_the_reveal_whatever_coins_paid_for_the_commit() {
        for p in [&arcade_chain::params::DIGIBYTE_MAIN, &arcade_chain::params::PEPECOIN_TEST, &arcade_chain::params::DOGECOIN_MAIN] {
            let key = SecretKey::from_slice(&[8; 32]).unwrap();
            // Where the chain has SegWit (DigiByte: a wallet there receives to it), the manifest is paid from the key's
            // SegWit coin and the launch from its Legacy coin; a long body too (many reveals).
            let sw = p.format.segwit;
            let (own, change) = (coin(&key, false, 0).script, coin(&key, sw, 0).script);
            let manifest = doginal_from(p, &key, &[key], &[coin(&key, sw, 4)], &change, "application/json", br#"{"p":"matrix"}"#, &own, 100_000, 1_000_000, 1_000, 0).unwrap();
            let launch = doginal_from(p, &key, &[key], &[coin(&key, false, 5)], &change, "application/json", &vec![b'x'; 3_000], &own, 100_000, 1_000_000, 1_000, 0).unwrap();
            let (m, l) = (first(p, &manifest), first(p, &launch));
            assert_ne!(manifest.commit.inputs[0].prevout, launch.commit.inputs[0].prevout);
            assert_eq!(reveal_key(p, &m.0, &m.1), Some(legacy(p, &key)), "{}", p.key);
            assert_eq!(reveal_key(p, &l.0, &l.1), Some(legacy(p, &key)), "{}", p.key);
        }
    }

    /// The same on a Taproot chain (Litecoin testnet): the maker is the key in the leaf the reveal spends by.
    #[test]
    fn a_taproot_reveals_maker_is_its_leafs_key() {
        let p = &arcade_chain::params::LITECOIN_TEST;
        let (key, eve) = (SecretKey::from_slice(&[8; 32]).unwrap(), SecretKey::from_slice(&[9; 32]).unwrap());
        let f = crate::ordtap::Fields { content_type: b"application/json", metadata: None, metaprotocol: None, parent: None };
        let own = coin(&key, false, 0).script;
        let x = |k: &SecretKey| hex::encode(PublicKey::from_secret_key(SECP256K1, k).x_only_public_key().0.serialize());
        let by = |signer: &SecretKey, payer: &SecretKey, segwit: bool| {
            let g = crate::ordtap::inscribe(p, signer, &[*payer], &[coin(payer, segwit, 4)], &coin(payer, false, 0).script, &f, br#"{"p":"launch"}"#, &own, 5_460, 10_000, 5_460, 0).unwrap();
            let tx = Tx::parse_with(&g.reveal, &p.format).unwrap();
            let spent = g.commit.outputs[tx.inputs[0].prevout.vout as usize].script_pubkey.clone();
            (reveal_key(p, &tx, &spent), tx, spent)
        };
        assert_eq!(by(&key, &key, true).0, Some(x(&key)));
        assert_eq!(by(&key, &key, false).0, Some(x(&key)), "whatever address kind paid");
        // Paid for by the maker's coins, signed by eve: eve's.
        let (who, tx, spent) = by(&eve, &key, false);
        assert_eq!(who, Some(x(&eve)));
        // Not a Taproot coin spent (the witness is only data then): nobody's.
        assert_eq!(reveal_key(p, &tx, &own), None);
        assert_eq!(reveal_key(p, &tx, &spent[..33]), None);
    }

    /// The takeover: the maker pays an address somebody gave them (a P2SH that is an inscription lock of the other's
    /// key). Under the old rule that payment was a commit "from the maker", and a launch revealed from it was the
    /// maker's. Now its maker is whoever signs the reveal.
    #[test]
    fn a_reveal_from_a_coin_the_maker_paid_is_not_the_makers() {
        let p = &arcade_chain::params::DIGIBYTE_MAIN;
        let (maker, eve) = (SecretKey::from_slice(&[8; 32]).unwrap(), SecretKey::from_slice(&[9; 32]).unwrap());
        let own = coin(&eve, false, 0).script;
        // The commit spends the maker's coin (signed by the maker); the lock and the reveal are eve's.
        let g = doginal_from(p, &eve, &[maker], &[coin(&maker, false, 4)], &coin(&maker, false, 0).script, "application/json", br#"{"p":"launch"}"#, &own, 100_000, 1_000_000, 1_000, 0).unwrap();
        let (tx, spent) = first(p, &g);
        assert_eq!(reveal_key(p, &tx, &spent), Some(legacy(p, &eve)));
        assert_ne!(reveal_key(p, &tx, &spent), Some(legacy(p, &maker)));

        // A lock that only names the maker's key and never checks it (<key> OP_DROP … OP_TRUE): nobody's.
        let mpk = PublicKey::from_secret_key(SECP256K1, &maker).serialize();
        let env = envelope(b"application/json", br#"{"p":"launch"}"#);
        let named = |check: u8| {
            let mut r = Vec::new();
            push(&mut r, &mpk);
            r.push(check);
            r.extend_from_slice(&[0x6d, 0x6d, 0x6d, 0x51]);
            r
        };
        let spend = |r: &[u8], sig: &[u8]| {
            let mut ss = Vec::new();
            for item in &env {
                push_item(&mut ss, item);
            }
            push(&mut ss, sig);
            push(&mut ss, r);
            let shape = Shape { version: 1, time: None, prefix: None, inputs: vec![In { prevout: OutPoint { txid: arcade_chain::Hash256([6; 32]), vout: 0 }, sequence: 0xffff_ffff }], outputs: vec![(100_000, own.clone())], lock_time: 0 };
            Tx::parse_with(&legacy::serialize(&shape, &[ss]), &p.format).unwrap()
        };
        let dropped = named(0x75);
        assert_eq!(reveal_key(p, &spend(&dropped, &[0x30, 0x01]), &p2sh_script(&hash160(&dropped))), None);
        // The real lock form, but the coin spent isn't locked by it (the "redeem script" is only a push): nobody's.
        let real = named(0xad);
        assert_eq!(reveal_key(p, &spend(&real, &[0x30, 0x01]), &own), None);
        assert_eq!(reveal_key(p, &spend(&real, &[0x30, 0x01]), &p2sh_script(&hash160(&dropped))), None);
        // The real lock, really spent: the key's, when the signature covers the whole transaction; a signature that
        // lets anyone add inputs (ANYONECANPAY) or covers one output (SINGLE) doesn't make the transaction the key's.
        let lock = p2sh_script(&hash160(&real));
        assert_eq!(reveal_key(p, &spend(&real, &[0x30, 0x01]), &lock), Some(legacy(p, &maker)));
        assert_eq!(reveal_key(p, &spend(&real, &[0x30, 0x81]), &lock), None);
        assert_eq!(reveal_key(p, &spend(&real, &[0x30, 0x03]), &lock), None);
    }
}

#[cfg(test)]
mod chunked_tests {
    use super::*;

    /// A D:// reader reads a long chunked reveal back whole.
    #[test]
    fn a_long_body_reads_back_whole() {
        let p = &arcade_chain::params::DOGECOIN_MAIN;
        let key = SecretKey::from_slice(&[5; 32]).unwrap();
        let body = format!(r#"{{"p":"D://","v":1,"b":{{"text":"{}"}}}}"#, "w".repeat(800));
        let out = vec![(100_000u64, vec![0x76, 0xa9, 0x14, 1, 2, 3])];
        let raw = reveal_chunked(p, &key, OutPoint { txid: arcade_chain::Hash256([6; 32]), vout: 0 }, "application/json", body.as_bytes(), out.clone(), 0).unwrap();
        let tx = Tx::parse_with(&raw, &p.format).unwrap();
        let (ct, got) = arcade_ledger::dproto::envelope_body(&tx.inputs[0].script_sig).unwrap();
        assert_eq!((ct.as_slice(), got.as_slice()), (b"application/json".as_slice(), body.as_bytes()));
        assert!((raw.len() as i64 - chunked_reveal_size("application/json", body.as_bytes(), &out) as i64).abs() < 8);
        let too_long = "z".repeat(2000);
        assert!(reveal_chunked(p, &key, OutPoint { txid: arcade_chain::Hash256([6; 32]), vout: 0 }, "application/json", too_long.as_bytes(), out, 0).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ord index reads the reveal back: one piece, its content type and body.
    #[test]
    fn the_ord_index_reads_the_reveal() {
        let p = &arcade_chain::params::PEPECOIN_TEST;
        let key = SecretKey::from_slice(&[3; 32]).unwrap();
        let pk = PublicKey::from_secret_key(SECP256K1, &key);
        let own = arcade_ledger::address::p2pkh_script(&arcade_ledger::address::hash160(&pk.serialize()));
        let coins = vec![Utxo { outpoint: OutPoint { txid: arcade_chain::Hash256([4; 32]), vout: 0 }, value: 1_000_000_000, script: own.clone() }];
        let body = br#"{"p":"prc-20","op":"mint","tick":"abcd","amt":"100"}"#;
        let i = inscribe(p, &key, &coins, "text/plain;charset=utf-8", body, &own, 1_000_000, 1_000_000, 1_000_000, 1_000_000, 0).unwrap();
        let tx = Tx::parse_with(&i.reveal, &p.format).unwrap();
        let (n, ct, r) = arcade_ledger::ord::start(&tx.inputs[0].script_sig, arcade_ledger::ord::Dialect::Pepecoin).unwrap();
        assert_eq!((n, ct.as_slice(), r.left, r.body.as_slice()), (1, b"text/plain;charset=utf-8".as_slice(), 0, body.as_slice()));
    }
}
