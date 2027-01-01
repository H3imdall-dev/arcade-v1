//! Signature hashes (interpreter.cpp SignatureHash): FORKID's (BIP143's form with a 32-bit type, the coin's token
//! data before the script code, the spent outputs' hash for SIGHASH_UTXOS) and the legacy one before it.

use crate::flags::{SCRIPT_ENABLE_SIGHASH_FORKID, SCRIPT_ENABLE_TOKENS};
use crate::interp::TxContext;
use crate::opcodes::OP_CODESEPARATOR;
use crate::sig::{SigHashType, SIGHASH_NONE, SIGHASH_SINGLE};
use crate::{sha256d, write_compact};
use arcade_chain::cashtoken::{self, Prefix};

/// The transaction-wide hashes (PrecomputedTransactionData).
#[derive(Clone, Debug)]
pub struct TxHashes {
    pub prevouts: [u8; 32],
    pub sequences: [u8; 32],
    pub outputs: [u8; 32],
    /// None when some spent coin isn't known.
    pub utxos: Option<[u8; 32]>,
}

/// An output as serialized (CTxOut): value, then its script bytes with any token prefix.
pub fn write_output(o: &mut Vec<u8>, value: u64, script: &[u8]) {
    o.extend_from_slice(&value.to_le_bytes());
    write_compact(o, script.len() as u64);
    o.extend_from_slice(script);
}

pub fn tx_hashes(ctx: &TxContext) -> TxHashes {
    let tx = ctx.tx;
    let mut p = Vec::with_capacity(tx.inputs.len() * 36);
    let mut s = Vec::with_capacity(tx.inputs.len() * 4);
    for i in &tx.inputs {
        p.extend_from_slice(&i.prevout.txid.0);
        p.extend_from_slice(&i.prevout.vout.to_le_bytes());
        s.extend_from_slice(&i.sequence.to_le_bytes());
    }
    let mut o = Vec::new();
    for out in &tx.outputs {
        write_output(&mut o, out.value, &out.script_pubkey);
    }
    let utxos = (ctx.coins.len() == tx.inputs.len()).then(|| {
        let mut u = Vec::new();
        for c in ctx.coins {
            write_output(&mut u, c.value, c.script);
        }
        sha256d(&u)
    });
    TxHashes { prevouts: sha256d(&p), sequences: sha256d(&s), outputs: sha256d(&o), utxos }
}

/// SignatureHash: the hash, and how many bytes went into it (for the VM limits' hash iterations).
pub fn signature_hash(script_code: &[u8], ctx: &TxContext, n_in: usize, t: SigHashType, flags: u32) -> ([u8; 32], usize) {
    let tx = ctx.tx;
    if t.fork() && flags & SCRIPT_ENABLE_SIGHASH_FORKID != 0 {
        let h = ctx.hashes();
        let base = t.base();
        let zero = [0u8; 32];
        let prevouts = if !t.anyone_can_pay() { h.prevouts } else { zero };
        let sequences = if !t.anyone_can_pay() && base != SIGHASH_SINGLE && base != SIGHASH_NONE { h.sequences } else { zero };
        let outputs = if base != SIGHASH_SINGLE && base != SIGHASH_NONE {
            h.outputs
        } else if base == SIGHASH_SINGLE && n_in < tx.outputs.len() {
            let mut o = Vec::new();
            let out = &tx.outputs[n_in];
            write_output(&mut o, out.value, &out.script_pubkey);
            sha256d(&o)
        } else {
            zero
        };
        let tokens = flags & SCRIPT_ENABLE_TOKENS != 0;
        let coin = &ctx.coins[n_in];
        let mut ss = Vec::with_capacity(160 + script_code.len());
        ss.extend_from_slice(&tx.version.to_le_bytes());
        ss.extend_from_slice(&prevouts);
        if t.utxos() && tokens {
            // In consensus every coin is known; a context without them can't make this hash.
            ss.extend_from_slice(&h.utxos.unwrap_or(zero));
        }
        ss.extend_from_slice(&sequences);
        let inp = &tx.inputs[n_in];
        ss.extend_from_slice(&inp.prevout.txid.0);
        ss.extend_from_slice(&inp.prevout.vout.to_le_bytes());
        if tokens {
            // The token prefix as it stands in the coin (its serialization is canonical, so the same bytes).
            if let Prefix::Token(_, locking) = cashtoken::split(coin.script) {
                ss.extend_from_slice(&coin.script[..coin.script.len() - locking.len()]);
            }
        }
        write_compact(&mut ss, script_code.len() as u64);
        ss.extend_from_slice(script_code);
        ss.extend_from_slice(&coin.value.to_le_bytes());
        ss.extend_from_slice(&inp.sequence.to_le_bytes());
        ss.extend_from_slice(&outputs);
        ss.extend_from_slice(&tx.lock_time.to_le_bytes());
        ss.extend_from_slice(&t.0.to_le_bytes());
        return (sha256d(&ss), ss.len());
    }
    let base = t.base();
    if base == SIGHASH_SINGLE && n_in >= tx.outputs.len() {
        let mut one = [0u8; 32];
        one[0] = 1;
        return (one, 0);
    }
    let acp = t.anyone_can_pay();
    let mut ss = Vec::with_capacity(tx.raw.len() + script_code.len() + 8);
    ss.extend_from_slice(&tx.version.to_le_bytes());
    let n_inputs = if acp { 1 } else { tx.inputs.len() };
    write_compact(&mut ss, n_inputs as u64);
    for k in 0..n_inputs {
        let k = if acp { n_in } else { k };
        let inp = &tx.inputs[k];
        ss.extend_from_slice(&inp.prevout.txid.0);
        ss.extend_from_slice(&inp.prevout.vout.to_le_bytes());
        if k != n_in {
            ss.push(0);
        } else {
            write_script_code_legacy(&mut ss, script_code);
        }
        if k != n_in && (base == SIGHASH_SINGLE || base == SIGHASH_NONE) {
            ss.extend_from_slice(&0u32.to_le_bytes());
        } else {
            ss.extend_from_slice(&inp.sequence.to_le_bytes());
        }
    }
    let n_outputs = if base == SIGHASH_NONE {
        0
    } else if base == SIGHASH_SINGLE {
        n_in + 1
    } else {
        tx.outputs.len()
    };
    write_compact(&mut ss, n_outputs as u64);
    for (k, o) in tx.outputs.iter().enumerate().take(n_outputs) {
        if base == SIGHASH_SINGLE && k != n_in {
            // CTxOut(): value -1, empty script.
            ss.extend_from_slice(&(-1i64).to_le_bytes());
            ss.push(0);
        } else {
            write_output(&mut ss, o.value, &o.script_pubkey);
        }
    }
    ss.extend_from_slice(&tx.lock_time.to_le_bytes());
    ss.extend_from_slice(&t.0.to_le_bytes());
    (sha256d(&ss), ss.len())
}

/// SerializeScriptCode: the script with every OP_CODESEPARATOR left out.
fn write_script_code_legacy(ss: &mut Vec<u8>, code: &[u8]) {
    let mut seps = Vec::new();
    let mut pc = 0;
    while pc < code.len() {
        let at = pc;
        match crate::interp::get_op(code, &mut pc) {
            Some((op, _)) => {
                if op == OP_CODESEPARATOR {
                    seps.push(at);
                }
            }
            None => break,
        }
    }
    write_compact(ss, (code.len() - seps.len()) as u64);
    let mut from = 0;
    for s in seps {
        ss.extend_from_slice(&code[from..s]);
        from = s + 1;
    }
    ss.extend_from_slice(&code[from..]);
}
