//! Bitcoin Cash Node's script notation for tests (core_read.cpp ParseScript): decimal numbers pushed as script
//! numbers, 0x.. raw bytes inserted as they are, 'text' pushed, opcode names with or without OP_.

use crate::interp::push_script;
use crate::num::encode_i64;
use crate::opcodes::*;

/// GetOpName for every defined opcode from OP_PUSHDATA1 (the names ParseScript knows).
const NAMES: &[(u8, &str)] = &[
    (OP_PUSHDATA1, "OP_PUSHDATA1"), (OP_PUSHDATA2, "OP_PUSHDATA2"), (OP_PUSHDATA4, "OP_PUSHDATA4"), (OP_1NEGATE, "-1"),
    (OP_RESERVED, "OP_RESERVED"), (OP_NOP, "OP_NOP"), (OP_VER, "OP_VER"), (OP_IF, "OP_IF"), (OP_NOTIF, "OP_NOTIF"),
    (OP_BEGIN, "OP_BEGIN"), (OP_UNTIL, "OP_UNTIL"), (OP_ELSE, "OP_ELSE"), (OP_ENDIF, "OP_ENDIF"), (OP_VERIFY, "OP_VERIFY"),
    (OP_RETURN, "OP_RETURN"), (OP_TOALTSTACK, "OP_TOALTSTACK"), (OP_FROMALTSTACK, "OP_FROMALTSTACK"),
    (OP_2DROP, "OP_2DROP"), (OP_2DUP, "OP_2DUP"), (OP_3DUP, "OP_3DUP"), (OP_2OVER, "OP_2OVER"), (OP_2ROT, "OP_2ROT"),
    (OP_2SWAP, "OP_2SWAP"), (OP_IFDUP, "OP_IFDUP"), (OP_DEPTH, "OP_DEPTH"), (OP_DROP, "OP_DROP"), (OP_DUP, "OP_DUP"),
    (OP_NIP, "OP_NIP"), (OP_OVER, "OP_OVER"), (OP_PICK, "OP_PICK"), (OP_ROLL, "OP_ROLL"), (OP_ROT, "OP_ROT"),
    (OP_SWAP, "OP_SWAP"), (OP_TUCK, "OP_TUCK"), (OP_CAT, "OP_CAT"), (OP_SPLIT, "OP_SPLIT"), (OP_NUM2BIN, "OP_NUM2BIN"),
    (OP_BIN2NUM, "OP_BIN2NUM"), (OP_SIZE, "OP_SIZE"), (OP_INVERT, "OP_INVERT"), (OP_AND, "OP_AND"), (OP_OR, "OP_OR"),
    (OP_XOR, "OP_XOR"), (OP_EQUAL, "OP_EQUAL"), (OP_EQUALVERIFY, "OP_EQUALVERIFY"), (OP_DEFINE, "OP_DEFINE"),
    (OP_INVOKE, "OP_INVOKE"), (OP_1ADD, "OP_1ADD"), (OP_1SUB, "OP_1SUB"), (OP_LSHIFTNUM, "OP_LSHIFTNUM"),
    (OP_RSHIFTNUM, "OP_RSHIFTNUM"), (OP_NEGATE, "OP_NEGATE"), (OP_ABS, "OP_ABS"), (OP_NOT, "OP_NOT"),
    (OP_0NOTEQUAL, "OP_0NOTEQUAL"), (OP_ADD, "OP_ADD"), (OP_SUB, "OP_SUB"), (OP_MUL, "OP_MUL"), (OP_DIV, "OP_DIV"),
    (OP_MOD, "OP_MOD"), (OP_LSHIFTBIN, "OP_LSHIFTBIN"), (OP_RSHIFTBIN, "OP_RSHIFTBIN"), (OP_BOOLAND, "OP_BOOLAND"),
    (OP_BOOLOR, "OP_BOOLOR"), (OP_NUMEQUAL, "OP_NUMEQUAL"), (OP_NUMEQUALVERIFY, "OP_NUMEQUALVERIFY"),
    (OP_NUMNOTEQUAL, "OP_NUMNOTEQUAL"), (OP_LESSTHAN, "OP_LESSTHAN"), (OP_GREATERTHAN, "OP_GREATERTHAN"),
    (OP_LESSTHANOREQUAL, "OP_LESSTHANOREQUAL"), (OP_GREATERTHANOREQUAL, "OP_GREATERTHANOREQUAL"), (OP_MIN, "OP_MIN"),
    (OP_MAX, "OP_MAX"), (OP_WITHIN, "OP_WITHIN"), (OP_RIPEMD160, "OP_RIPEMD160"), (OP_SHA1, "OP_SHA1"),
    (OP_SHA256, "OP_SHA256"), (OP_HASH160, "OP_HASH160"), (OP_HASH256, "OP_HASH256"),
    (OP_CODESEPARATOR, "OP_CODESEPARATOR"), (OP_CHECKSIG, "OP_CHECKSIG"), (OP_CHECKSIGVERIFY, "OP_CHECKSIGVERIFY"),
    (OP_CHECKMULTISIG, "OP_CHECKMULTISIG"), (OP_CHECKMULTISIGVERIFY, "OP_CHECKMULTISIGVERIFY"), (OP_NOP1, "OP_NOP1"),
    (OP_CHECKLOCKTIMEVERIFY, "OP_CHECKLOCKTIMEVERIFY"), (OP_CHECKSEQUENCEVERIFY, "OP_CHECKSEQUENCEVERIFY"),
    (OP_NOP4, "OP_NOP4"), (OP_NOP5, "OP_NOP5"), (OP_NOP6, "OP_NOP6"), (OP_NOP7, "OP_NOP7"), (OP_NOP8, "OP_NOP8"),
    (OP_NOP9, "OP_NOP9"), (OP_NOP10, "OP_NOP10"), (OP_CHECKDATASIG, "OP_CHECKDATASIG"),
    (OP_CHECKDATASIGVERIFY, "OP_CHECKDATASIGVERIFY"), (OP_REVERSEBYTES, "OP_REVERSEBYTES"),
    (OP_INPUTINDEX, "OP_INPUTINDEX"), (OP_ACTIVEBYTECODE, "OP_ACTIVEBYTECODE"), (OP_TXVERSION, "OP_TXVERSION"),
    (OP_TXINPUTCOUNT, "OP_TXINPUTCOUNT"), (OP_TXOUTPUTCOUNT, "OP_TXOUTPUTCOUNT"), (OP_TXLOCKTIME, "OP_TXLOCKTIME"),
    (OP_UTXOVALUE, "OP_UTXOVALUE"), (OP_UTXOBYTECODE, "OP_UTXOBYTECODE"), (OP_OUTPOINTTXHASH, "OP_OUTPOINTTXHASH"),
    (OP_OUTPOINTINDEX, "OP_OUTPOINTINDEX"), (OP_INPUTBYTECODE, "OP_INPUTBYTECODE"),
    (OP_INPUTSEQUENCENUMBER, "OP_INPUTSEQUENCENUMBER"), (OP_OUTPUTVALUE, "OP_OUTPUTVALUE"),
    (OP_OUTPUTBYTECODE, "OP_OUTPUTBYTECODE"), (OP_UTXOTOKENCATEGORY, "OP_UTXOTOKENCATEGORY"),
    (OP_UTXOTOKENCOMMITMENT, "OP_UTXOTOKENCOMMITMENT"), (OP_UTXOTOKENAMOUNT, "OP_UTXOTOKENAMOUNT"),
    (OP_OUTPUTTOKENCATEGORY, "OP_OUTPUTTOKENCATEGORY"), (OP_OUTPUTTOKENCOMMITMENT, "OP_OUTPUTTOKENCOMMITMENT"),
    (OP_OUTPUTTOKENAMOUNT, "OP_OUTPUTTOKENAMOUNT"), (OP_RESERVED3, "OP_RESERVED3"), (OP_RESERVED4, "OP_RESERVED4"),
];

fn op_by_name(w: &str) -> Option<u8> {
    NAMES.iter().find(|(_, n)| *n == w || n.strip_prefix("OP_") == Some(w)).map(|(o, _)| *o)
}

/// A number as ParseScript pushes it (ScriptInt): -1 and 0..16 as their opcodes, others as a pushed script number.
fn push_int(o: &mut Vec<u8>, n: i64) {
    if n == -1 || (1..=16).contains(&n) {
        o.push((n + (OP_1 as i64 - 1)) as u8);
    } else if n == 0 {
        o.push(OP_0);
    } else {
        o.extend_from_slice(&push_script(&encode_i64(n)));
    }
}

/// ParseScript.
pub fn parse(s: &str) -> Result<Vec<u8>, String> {
    let mut r: Vec<u8> = Vec::new();
    let (mut next_push, mut push_data_size) = (0usize, 0usize);
    for w in s.split([' ', '\t', '\n']).filter(|w| !w.is_empty()) {
        let start = r.len();
        let push_size = next_push;
        next_push = 0;
        let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
        if digits(w) || (w.starts_with('-') && digits(&w[1..])) {
            // atoi64 (strtoll): saturates at the i64 range.
            let n: i64 = w.parse().unwrap_or(if w.starts_with('-') { i64::MIN } else { i64::MAX });
            if n == i64::MIN {
                return Err("-9223372036854775808 is a forbidden value".into());
            }
            push_int(&mut r, n);
        } else if let Some(h) = w.strip_prefix("0x").filter(|h| !h.is_empty()) {
            let raw = (0..h.len())
                .step_by(2)
                .map(|i| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()))
                .collect::<Option<Vec<u8>>>()
                .filter(|_| h.len() % 2 == 0)
                .ok_or_else(|| format!("bad hex {w}"))?;
            r.extend_from_slice(&raw);
        } else if w.len() >= 2 && w.starts_with('\'') && w.ends_with('\'') {
            r.extend_from_slice(&push_script(&w.as_bytes()[1..w.len() - 1]));
        } else if let Some(op) = op_by_name(w) {
            r.push(op);
        } else {
            return Err(format!("Error parsing script: {s}"));
        }
        let change = r.len() - start;
        if push_size != 0 && change != push_size {
            return Err(format!("Wrong number of bytes being pushed. Expected:{push_size} Pushed:{change}"));
        }
        if push_size != 0 && push_data_size != 0 {
            let at = &r[start..];
            next_push = match push_data_size {
                1 => at[0] as usize,
                2 => u16::from_le_bytes([at[0], at[1]]) as usize,
                _ => u32::from_le_bytes([at[0], at[1], at[2], at[3]]) as usize,
            };
            push_data_size = 0;
        }
        if push_size == 0 && change == 1 {
            let op = *r.last().unwrap();
            if op < OP_PUSHDATA1 {
                next_push = op as usize;
                continue;
            }
            match op {
                OP_PUSHDATA1 => (push_data_size, next_push) = (1, 1),
                OP_PUSHDATA2 => (push_data_size, next_push) = (2, 2),
                OP_PUSHDATA4 => (push_data_size, next_push) = (4, 4),
                _ => {}
            }
        }
    }
    Ok(r)
}
