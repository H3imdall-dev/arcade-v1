//! Standardness (policy.cpp, standard.cpp Solver): what Bitcoin Cash Node relays. Not consensus; used by the
//! conformance tests (the Libauth vectors' "standard" runs) and for anything that relays.

use crate::flags::{SCRIPT_ENABLE_MAY2026, SCRIPT_ENABLE_TOKENS};
use crate::interp::{check_minimal_push, get_op, is_push_only, p2sh_kind, Coin};
use crate::opcodes::*;
use crate::sig::pubkey_size_ok;
use crate::MAX_SCRIPT_SIZE;
use arcade_chain::cashtoken::{self, Prefix};
use arcade_chain::Tx;

pub const MAX_STANDARD_TX_SIZE: usize = 100_000;
pub const MAX_TX_IN_SCRIPT_SIG_SIZE_LEGACY: usize = 1650;
pub const MAX_OP_RETURN_RELAY: usize = 223;
pub const MAX_P2S_SCRIPT_SIZE: usize = 201;
/// DUST_RELAY_TX_FEE, satoshis per 1000 bytes.
pub const DUST_RELAY_TX_FEE: u64 = 1000;

/// txnouttype.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxType {
    NonStandard,
    PubKey,
    PubKeyHash,
    ScriptHash,
    Multisig { m: u8, n: u8 },
    NullData,
    /// Pay to script (May 2026): any locking script up to 201 bytes.
    Script,
}

fn match_multisig(s: &[u8]) -> Option<(u8, u8)> {
    if s.last() != Some(&OP_CHECKMULTISIG) {
        return None;
    }
    let mut pc = 0;
    let (op, _) = get_op(s, &mut pc)?;
    if !(OP_1..=OP_16).contains(&op) {
        return None;
    }
    let required = op - OP_1 + 1;
    let mut keys = 0usize;
    let last_op = loop {
        match get_op(s, &mut pc) {
            None => return None,
            Some((op, data)) => {
                let d = data.map(|(a, n)| &s[a..a + n]).unwrap_or(&[]);
                if !pubkey_size_ok(d) {
                    break op;
                }
                if op > OP_PUSHDATA4 || !check_minimal_push(d, op) {
                    return None;
                }
                keys += 1;
            }
        }
    };
    if !(OP_1..=OP_16).contains(&last_op) {
        return None;
    }
    let n = last_op - OP_1 + 1;
    if keys != n as usize || n < required {
        return None;
    }
    (pc + 1 == s.len()).then_some((required, n))
}

/// Solver: the kind of a locking script (without any token prefix).
pub fn solver(s: &[u8], flags: u32) -> TxType {
    if p2sh_kind(s, flags).is_some() {
        return TxType::ScriptHash;
    }
    if !s.is_empty() && s[0] == OP_RETURN && is_push_only(&s[1..]) {
        return TxType::NullData;
    }
    if (s.len() == 67 && s[0] == 65 || s.len() == 35 && s[0] == 33) && s.last() == Some(&OP_CHECKSIG) && pubkey_size_ok(&s[1..s.len() - 1]) {
        return TxType::PubKey;
    }
    if s.len() == 25 && s[0] == OP_DUP && s[1] == OP_HASH160 && s[2] == 20 && s[23] == OP_EQUALVERIFY && s[24] == OP_CHECKSIG {
        return TxType::PubKeyHash;
    }
    if let Some((m, n)) = match_multisig(s) {
        return TxType::Multisig { m, n };
    }
    if flags & SCRIPT_ENABLE_MAY2026 != 0 && s.len() <= MAX_P2S_SCRIPT_SIZE {
        return TxType::Script;
    }
    TxType::NonStandard
}

/// IsStandard (one output's locking script).
pub fn is_standard(s: &[u8], flags: u32) -> Option<TxType> {
    match solver(s, flags) {
        TxType::NonStandard => None,
        TxType::Multisig { m, n } if !(1..=3).contains(&n) || m < 1 || m > n => None,
        t => Some(t),
    }
}

/// CScript::IsUnspendable.
pub fn is_unspendable(s: &[u8]) -> bool {
    s.first() == Some(&OP_RETURN) || s.len() > MAX_SCRIPT_SIZE
}

/// GetDustThreshold at the default dust relay fee: 3 x the fee for the output plus a 148-byte input to spend it.
pub fn dust_threshold(script: &[u8]) -> u64 {
    if is_unspendable(cashtoken::locking(script)) {
        return 0;
    }
    let size = 8 + varint_len(script.len()) + script.len() + 32 + 4 + 1 + 107 + 4;
    3 * (DUST_RELAY_TX_FEE * size as u64 / 1000)
}

fn varint_len(n: usize) -> usize {
    match n {
        0..=0xfc => 1,
        0xfd..=0xffff => 3,
        0x1_0000..=0xffff_ffff => 5,
        _ => 9,
    }
}

/// IsStandardTx: Err(the reason Bitcoin Cash Node gives) when it wouldn't relay `tx`.
pub fn is_standard_tx(tx: &Tx, flags: u32) -> Result<(), &'static str> {
    if !(1..=2).contains(&tx.version) {
        return Err("version");
    }
    if tx.raw.len() > MAX_STANDARD_TX_SIZE {
        return Err("tx-size");
    }
    let max_sig = if flags & SCRIPT_ENABLE_MAY2026 == 0 { MAX_TX_IN_SCRIPT_SIG_SIZE_LEGACY } else { MAX_SCRIPT_SIZE };
    for i in &tx.inputs {
        if i.script_sig.len() > max_sig {
            return Err("scriptsig-size");
        }
        if !is_push_only(&i.script_sig) {
            return Err("scriptsig-not-pushonly");
        }
    }
    let mut data = 0;
    for o in &tx.outputs {
        let (token, spk) = match cashtoken::split(&o.script_pubkey) {
            Prefix::Token(_, l) => (true, l),
            _ => (false, &o.script_pubkey[..]),
        };
        if flags & SCRIPT_ENABLE_TOKENS == 0 && token {
            return Err("txn-tokens-before-activation");
        }
        match is_standard(spk, flags) {
            None => return Err("scriptpubkey"),
            Some(TxType::NullData) => data += spk.len(),
            Some(_) if o.value < dust_threshold(&o.script_pubkey) => return Err("dust"),
            Some(_) => {}
        }
    }
    if data > MAX_OP_RETURN_RELAY {
        return Err("oversize-op-return");
    }
    Ok(())
}

/// AreInputsStandard: every coin spent is of a standard kind (and no token coin before tokens are on).
pub fn are_inputs_standard(coins: &[Coin], flags: u32) -> bool {
    coins.iter().all(|c| {
        let (token, spk) = match cashtoken::split(c.script) {
            Prefix::Token(_, l) => (true, l),
            _ => (false, c.script),
        };
        !(flags & SCRIPT_ENABLE_TOKENS == 0 && token) && solver(spk, flags) != TxType::NonStandard
    })
}
