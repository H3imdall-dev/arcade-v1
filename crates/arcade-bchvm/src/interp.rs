//! EvalScript and VerifyScript, ported from Bitcoin Cash Node's interpreter.cpp (4d080a730) opcode by opcode, in its
//! order of checks, with its operation-cost accounting (ScriptExecutionMetrics).

use crate::flags::*;
use crate::num::{self, Num, MAX_SIZE_64};
use crate::opcodes::*;
use crate::sig::{self, hash_type, Kind};
use crate::sighash::{self, TxHashes};
use crate::{may2025, may2026, ScriptError, MAX_OPS_PER_SCRIPT_LEGACY, MAX_PUBKEYS_PER_MULTISIG, MAX_SCRIPT_ELEMENT_SIZE_LEGACY, MAX_SCRIPT_SIZE, MAX_STACK_SIZE};
use arcade_chain::cashtoken::{self, Prefix, Token};
use arcade_chain::Tx;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

type E = ScriptError;
type Stack = Vec<Vec<u8>>;

/// A coin a transaction spends: its value and its script bytes as stored (any token prefix included).
#[derive(Clone, Copy, Debug)]
pub struct Coin<'a> {
    pub value: u64,
    pub script: &'a [u8],
}

/// A transaction and every coin it spends, in input order (ScriptExecutionContext for all inputs).
pub struct TxContext<'a> {
    pub tx: &'a Tx,
    pub coins: &'a [Coin<'a>],
    hashes: OnceLock<TxHashes>,
}

impl<'a> TxContext<'a> {
    pub fn new(tx: &'a Tx, coins: &'a [Coin<'a>]) -> TxContext<'a> {
        assert_eq!(tx.inputs.len(), coins.len(), "a coin for every input");
        TxContext { tx, coins, hashes: OnceLock::new() }
    }

    /// The transaction-wide hashes, made the first time a FORKID signature needs them.
    pub fn hashes(&self) -> &TxHashes {
        self.hashes.get_or_init(|| sighash::tx_hashes(self))
    }
}

/// What running one input's scripts cost (ScriptExecutionMetrics).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    pub sig_checks: i64,
    pub op_cost: i64,
    pub hash_iters: i64,
    /// From May 2025: the input's operation cost and hash iteration limits.
    pub limits: Option<(i64, i64)>,
}

impl Metrics {
    /// GetCompositeOpCost: base cost, hash iterations at 64 (192 under the standard limits), SigChecks at 26,000.
    pub fn composite_op_cost(&self, flags: u32) -> i64 {
        self.op_cost
            + self.hash_iters * may2025::hash_iter_op_cost_factor(flags & SCRIPT_VM_LIMITS_STANDARD != 0)
            + self.sig_checks * may2025::SIG_CHECK_COST_FACTOR
    }

    fn set_limits(&mut self, flags: u32, script_sig_size: usize) {
        let standard = flags & SCRIPT_VM_LIMITS_STANDARD != 0;
        self.limits = Some((may2025::op_cost_limit(script_sig_size as u64), may2025::hash_iters_limit(standard, script_sig_size as u64)));
    }

    fn tally_hash(&mut self, len: usize, two_round: bool) {
        self.hash_iters += may2025::hash_iters(len as u64, two_round);
    }
}

/// GetScriptOp: the opcode at `pc` and its push data's range; None when the script ends inside it. `pc` moves past
/// what was read, as Bitcoin Cash Node's does (to the end when nothing is left).
pub fn get_op(s: &[u8], pc: &mut usize) -> Option<(u8, Option<(usize, usize)>)> {
    let end = s.len();
    if *pc >= end {
        return None;
    }
    let op = s[*pc];
    *pc += 1;
    if op > OP_PUSHDATA4 {
        return Some((op, None));
    }
    let n = match op {
        OP_PUSHDATA1 => {
            if end - *pc < 1 {
                return None;
            }
            let n = s[*pc] as usize;
            *pc += 1;
            n
        }
        OP_PUSHDATA2 => {
            if end - *pc < 2 {
                return None;
            }
            let n = u16::from_le_bytes([s[*pc], s[*pc + 1]]) as usize;
            *pc += 2;
            n
        }
        OP_PUSHDATA4 => {
            if end - *pc < 4 {
                return None;
            }
            let n = u32::from_le_bytes(s[*pc..*pc + 4].try_into().unwrap()) as usize;
            *pc += 4;
            n
        }
        n => n as usize,
    };
    if end - *pc < n {
        return None;
    }
    let at = *pc;
    *pc += n;
    Some((op, Some((at, n))))
}

/// CheckMinimalPush.
pub fn check_minimal_push(data: &[u8], op: u8) -> bool {
    let n = data.len();
    if n == 0 {
        return op == OP_0;
    }
    if n == 1 && (1..=16).contains(&data[0]) {
        return false;
    }
    if n == 1 && data[0] == 0x81 {
        return false;
    }
    if n <= 75 {
        return op as usize == n;
    }
    if n <= 255 {
        return op == OP_PUSHDATA1;
    }
    if n <= 65535 {
        return op == OP_PUSHDATA2;
    }
    true
}

/// CScript::IsPushOnly (OP_RESERVED counts as a push; a script that doesn't parse doesn't).
pub fn is_push_only(s: &[u8]) -> bool {
    let mut pc = 0;
    while pc < s.len() {
        match get_op(s, &mut pc) {
            Some((op, _)) if op <= OP_16 => {}
            _ => return false,
        }
    }
    true
}

/// CScript::IsPayToScriptHash: (is it, is it the 32-byte kind).
pub fn p2sh_kind(s: &[u8], flags: u32) -> Option<bool> {
    if s.len() == 23 && s[0] == OP_HASH160 && s[1] == 0x14 && s[22] == OP_EQUAL {
        return Some(false);
    }
    if flags & SCRIPT_ENABLE_P2SH_32 != 0 && s.len() == 35 && s[0] == OP_HASH256 && s[1] == 0x20 && s[34] == OP_EQUAL {
        return Some(true);
    }
    None
}

/// CScript::IsWitnessProgram.
pub fn is_witness_program(s: &[u8]) -> bool {
    if s.len() < 4 || s.len() > 42 {
        return false;
    }
    if s[0] != OP_0 && !(OP_1..=OP_16).contains(&s[0]) {
        return false;
    }
    s[1] as usize + 2 == s.len()
}

/// CastToBool.
pub fn cast_to_bool(v: &[u8]) -> bool {
    match v.split_last() {
        None => false,
        Some((&last, rest)) => (last != 0 && last != 0x80) || rest.iter().any(|b| *b != 0),
    }
}

/// The push of `data` as a script (CScript() << data).
pub fn push_script(data: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(data.len() + 5);
    let n = data.len();
    if n < OP_PUSHDATA1 as usize {
        o.push(n as u8);
    } else if n <= 0xff {
        o.push(OP_PUSHDATA1);
        o.push(n as u8);
    } else if n <= 0xffff {
        o.push(OP_PUSHDATA2);
        o.extend_from_slice(&(n as u16).to_le_bytes());
    } else {
        o.push(OP_PUSHDATA4);
        o.extend_from_slice(&(n as u32).to_le_bytes());
    }
    o.extend_from_slice(data);
    o
}

/// FindAndDelete: `script` without every op-aligned copy of `b`, or None when there is none.
pub fn find_and_delete(script: &[u8], b: &[u8]) -> Option<Vec<u8>> {
    if b.is_empty() {
        return None;
    }
    let mut result = Vec::new();
    let (mut pc, mut pc2, end) = (0usize, 0usize, script.len());
    let mut found = 0;
    loop {
        result.extend_from_slice(&script[pc2..pc]);
        while end - pc >= b.len() && script[pc..pc + b.len()] == *b {
            pc += b.len();
            found += 1;
        }
        pc2 = pc;
        if get_op(script, &mut pc).is_none() {
            break;
        }
    }
    if found == 0 {
        return None;
    }
    result.extend_from_slice(&script[pc2..end]);
    Some(result)
}

/// CleanupScriptCode: before FORKID (or for a signature without it), the signature's push leaves the script code.
fn cleanup_script_code(code: Vec<u8>, sig: &[u8], flags: u32) -> Vec<u8> {
    if flags & SCRIPT_ENABLE_SIGHASH_FORKID == 0 || !hash_type(sig).fork() {
        if let Some(c) = find_and_delete(&code, &push_script(sig)) {
            return c;
        }
    }
    code
}

/// TransactionSignatureChecker::CheckSig: (good, bytes hashed).
fn check_sig(sig_in: &[u8], pk: &[u8], code: &[u8], ctx: &TxContext, n_in: usize, flags: u32) -> (bool, usize) {
    if !sig::pubkey_size_ok(pk) || sig_in.is_empty() {
        return (false, 0);
    }
    let t = hash_type(sig_in);
    let s = &sig_in[..sig_in.len() - 1];
    let (hash, n) = sighash::signature_hash(code, ctx, n_in, t, flags);
    (sig::verify_signature(s, pk, &hash), n)
}

/// CheckLockTime.
fn check_lock_time(lock: i64, tx: &Tx, n_in: usize) -> bool {
    let t = crate::LOCKTIME_THRESHOLD as i64;
    let txl = tx.lock_time as i64;
    if !((txl < t && lock < t) || (txl >= t && lock >= t)) {
        return false;
    }
    if lock > txl {
        return false;
    }
    tx.inputs[n_in].sequence != 0xffff_ffff
}

const SEQUENCE_LOCKTIME_DISABLE_FLAG: i64 = 1 << 31;
const SEQUENCE_LOCKTIME_TYPE_FLAG: i64 = 1 << 22;
const SEQUENCE_LOCKTIME_MASK: i64 = 0xffff;

/// CheckSequence.
fn check_sequence(seq: i64, tx: &Tx, n_in: usize) -> bool {
    let txs = tx.inputs[n_in].sequence as i64;
    if (tx.version as u32) < 2 {
        return false;
    }
    if txs & SEQUENCE_LOCKTIME_DISABLE_FLAG != 0 {
        return false;
    }
    let mask = SEQUENCE_LOCKTIME_TYPE_FLAG | SEQUENCE_LOCKTIME_MASK;
    let (txm, m) = (txs & mask, seq & mask);
    if !((txm < SEQUENCE_LOCKTIME_TYPE_FLAG && m < SEQUENCE_LOCKTIME_TYPE_FLAG) || (txm >= SEQUENCE_LOCKTIME_TYPE_FLAG && m >= SEQUENCE_LOCKTIME_TYPE_FLAG)) {
        return false;
    }
    m <= txm
}

/// The O(1) condition stack (ConditionStack).
#[derive(Default)]
struct CondStack {
    size: u32,
    first_false: Option<u32>,
}

impl CondStack {
    fn all_true(&self) -> bool {
        self.first_false.is_none()
    }
    fn push(&mut self, v: bool) {
        if self.first_false.is_none() && !v {
            self.first_false = Some(self.size);
        }
        self.size += 1;
    }
    fn pop(&mut self) {
        self.size -= 1;
        if self.first_false == Some(self.size) {
            self.first_false = None;
        }
    }
    fn toggle_top(&mut self) {
        match self.first_false {
            None => self.first_false = Some(self.size - 1),
            Some(f) if f == self.size - 1 => self.first_false = None,
            _ => {}
        }
    }
}

enum Code<'s> {
    Borrowed(&'s [u8]),
    Shared(Rc<Vec<u8>>),
}

impl Code<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Code::Borrowed(b) => b,
            Code::Shared(r) => r,
        }
    }
}

/// One script being run (EvalFrame): the top-level script or a function OP_INVOKE called.
struct Frame<'s> {
    cumulative: usize,
    code: Code<'s>,
    pc: usize,
    begin_code: usize,
    exec: CondStack,
    /// None: an OP_IF block; Some(pc): an OP_BEGIN loop, to go back to.
    control: Vec<Option<usize>>,
    loops: usize,
}

impl<'s> Frame<'s> {
    fn new(cumulative: usize, code: Code<'s>) -> Frame<'s> {
        Frame { cumulative, code, pc: 0, begin_code: 0, exec: CondStack::default(), control: Vec::new(), loops: 0 }
    }
    fn control_top(&self) -> Option<usize> {
        self.control.last().copied().flatten()
    }
    fn depth(&self) -> usize {
        self.cumulative + self.exec.size as usize + self.loops
    }
}

fn need(st: &Stack, n: usize) -> Result<(), E> {
    if st.len() < n { Err(E::InvalidStackOperation) } else { Ok(()) }
}

fn top(st: &Stack, i: usize) -> &Vec<u8> {
    &st[st.len() - i]
}

fn bool_item(b: bool) -> Vec<u8> {
    if b { vec![1] } else { vec![] }
}

/// The bytes of an output's script an introspection opcode sees: before tokens are on, all of them (a naive node's
/// view); after, the locking script after a token prefix that parses.
fn bytecode(script: &[u8], tokens: bool) -> &[u8] {
    if tokens { cashtoken::locking(script) } else { script }
}

fn token_of(script: &[u8]) -> Option<Token> {
    match cashtoken::split(script) {
        Prefix::Token(t, _) => Some(t),
        _ => None,
    }
}

fn token_category(t: &Option<Token>) -> Vec<u8> {
    match t {
        None => vec![],
        Some(t) => {
            let mut v = t.category.to_vec();
            if t.is_minting() || t.is_mutable() {
                v.push(t.capability());
            }
            v
        }
    }
}

fn token_commitment(t: &Option<Token>) -> Vec<u8> {
    match t {
        Some(t) if t.has_nft() => t.commitment.clone(),
        _ => vec![],
    }
}

fn token_amount(t: &Option<Token>) -> Vec<u8> {
    num::encode_i64(t.as_ref().map_or(0, |t| t.amount))
}

/// EvalScript: run `script` on `stack`, for input `n_in` of `ctx`.
pub fn eval_script(stack: &mut Stack, script: &[u8], flags: u32, ctx: &TxContext, n_in: usize, m: &mut Metrics) -> Result<(), E> {
    if script.len() > MAX_SCRIPT_SIZE {
        return Err(E::ScriptSize);
    }
    let big = flags & SCRIPT_ENABLE_MAY2025 != 0;
    let vm_limits = big;
    let may2026 = flags & SCRIPT_ENABLE_MAY2026 != 0;
    let minimal = flags & SCRIPT_VERIFY_MINIMALDATA != 0;
    let tokens = flags & SCRIPT_ENABLE_TOKENS != 0;
    let max_int = if big { num::MAX_SIZE_BIG } else { MAX_SIZE_64 };
    let range_err = if big { E::InvalidNumberRangeBigInt } else { E::InvalidNumberRange64Bit };
    let max_elem = if vm_limits { may2025::MAX_SCRIPT_ELEMENT_SIZE } else { MAX_SCRIPT_ELEMENT_SIZE_LEGACY };
    if vm_limits && m.limits.is_none() {
        m.set_limits(flags, ctx.tx.inputs[n_in].script_sig.len());
    }
    let tx = ctx.tx;

    let mut functions: HashMap<Vec<u8>, Rc<Vec<u8>>> = HashMap::new();
    let mut alt: Stack = Vec::new();
    let mut op_count = 0u32;
    let mut frames: Vec<Frame> = vec![Frame::new(0, Code::Borrowed(script))];

    let num = |v: &[u8], max: usize| num::parse(v, minimal, max);
    let small = |v: &[u8]| -> Result<i64, E> { Ok(num::parse(v, minimal, MAX_SIZE_64)?.i64().unwrap()) };

    while let Some(fi) = frames.len().checked_sub(1) {
        let mut pushed: Option<Rc<Vec<u8>>> = None;
        loop {
            let f = &mut frames[fi];
            let end = f.code.bytes().len();
            if f.pc >= end || pushed.is_some() {
                break;
            }
            let exec = f.exec.all_true();
            let mut pc = f.pc;
            let Some((op, data)) = get_op(f.code.bytes(), &mut pc) else { return Err(E::BadOpcode) };
            f.pc = pc;
            if let Some((_, n)) = data {
                if n > max_elem {
                    return Err(E::PushSize);
                }
            }
            m.op_cost += may2025::OPCODE_COST;
            if !vm_limits && op > OP_16 {
                op_count += 1;
                if op_count > MAX_OPS_PER_SCRIPT_LEGACY {
                    return Err(E::OpCount);
                }
            }
            if matches!(op, OP_INVERT | OP_LSHIFTNUM | OP_RSHIFTNUM | OP_LSHIFTBIN | OP_RSHIFTBIN) && !may2026 {
                return Err(E::DisabledOpcode);
            }
            if exec && op <= OP_PUSHDATA4 {
                let (at, n) = data.unwrap();
                let d = &f.code.bytes()[at..at + n];
                if minimal && !check_minimal_push(d, op) {
                    return Err(E::MinimalData);
                }
                stack.push(d.to_vec());
                m.op_cost += n as i64;
            } else if exec || (OP_IF..=OP_ENDIF).contains(&op) {
                match op {
                    OP_1NEGATE | OP_1..=OP_16 => {
                        let v = num::encode_i64(op as i64 - (OP_1 as i64 - 1));
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                    }
                    OP_NOP => {}
                    OP_CHECKLOCKTIMEVERIFY => {
                        if flags & SCRIPT_VERIFY_CHECKLOCKTIMEVERIFY != 0 {
                            need(stack, 1)?;
                            let lt = num(top(stack, 1), 5)?.i64().unwrap();
                            if lt < 0 {
                                return Err(E::NegativeLocktime);
                            }
                            if !check_lock_time(lt, tx, n_in) {
                                return Err(E::UnsatisfiedLocktime);
                            }
                        }
                    }
                    OP_CHECKSEQUENCEVERIFY => {
                        if flags & SCRIPT_VERIFY_CHECKSEQUENCEVERIFY != 0 {
                            need(stack, 1)?;
                            let seq = num(top(stack, 1), 5)?.i64().unwrap();
                            if seq < 0 {
                                return Err(E::NegativeLocktime);
                            }
                            if seq & SEQUENCE_LOCKTIME_DISABLE_FLAG == 0 && !check_sequence(seq, tx, n_in) {
                                return Err(E::UnsatisfiedLocktime);
                            }
                        }
                    }
                    OP_NOP1 | OP_NOP4..=OP_NOP10 => {
                        if flags & SCRIPT_VERIFY_DISCOURAGE_UPGRADABLE_NOPS != 0 {
                            return Err(E::DiscourageUpgradableNops);
                        }
                    }
                    OP_DEFINE => {
                        if !may2026 {
                            return Err(E::BadOpcode);
                        }
                        need(stack, 2)?;
                        if top(stack, 1).len() > may2026::MAX_FUNCTION_IDENTIFIER_SIZE {
                            return Err(E::InvalidFunctionIdentifier);
                        }
                        if top(stack, 2).len() > MAX_SCRIPT_SIZE {
                            return Err(E::ScriptSize);
                        }
                        let id = stack.pop().unwrap();
                        let code = stack.pop().unwrap();
                        if functions.contains_key(&id) {
                            return Err(E::FunctionOverwriteDisallowed);
                        }
                        m.op_cost += code.len() as i64;
                        functions.insert(id, Rc::new(code));
                    }
                    OP_INVOKE => {
                        if !may2026 {
                            return Err(E::BadOpcode);
                        }
                        need(stack, 1)?;
                        let id = top(stack, 1);
                        if id.len() > may2026::MAX_FUNCTION_IDENTIFIER_SIZE {
                            return Err(E::InvalidFunctionIdentifier);
                        }
                        let Some(code) = functions.get(id).cloned() else { return Err(E::InvokedUndefinedFunction) };
                        stack.pop();
                        if code.len() > MAX_SCRIPT_SIZE {
                            return Err(E::ScriptSize);
                        }
                        pushed = Some(code);
                    }
                    OP_IF | OP_NOTIF => {
                        let mut v = false;
                        if exec {
                            if stack.is_empty() {
                                return Err(E::UnbalancedConditional);
                            }
                            let item = top(stack, 1);
                            if flags & SCRIPT_VERIFY_MINIMALIF != 0 && (item.len() > 1 || (item.len() == 1 && item[0] != 1)) {
                                return Err(E::MinimalIf);
                            }
                            v = cast_to_bool(item);
                            if op == OP_NOTIF {
                                v = !v;
                            }
                            stack.pop();
                        }
                        f.exec.push(v);
                        f.control.push(None);
                    }
                    OP_BEGIN => {
                        if !may2026 {
                            return Err(E::BadOpcode);
                        }
                        f.control.push(Some(f.pc));
                        f.loops += 1;
                    }
                    OP_UNTIL => {
                        if !may2026 {
                            return Err(E::BadOpcode);
                        }
                        let Some(back) = f.control_top() else { return Err(E::UnbalancedControlFlow) };
                        let mut v = true;
                        if exec {
                            if stack.is_empty() {
                                return Err(E::InvalidStackOperation);
                            }
                            v = cast_to_bool(top(stack, 1));
                            stack.pop();
                        }
                        if !v {
                            f.pc = back;
                        } else {
                            f.loops -= 1;
                            f.control.pop();
                        }
                    }
                    OP_ELSE => {
                        if f.exec.size == 0 {
                            return Err(E::UnbalancedConditional);
                        }
                        if f.control_top().is_some() {
                            return Err(E::UnbalancedControlFlow);
                        }
                        f.exec.toggle_top();
                    }
                    OP_ENDIF => {
                        if f.exec.size == 0 {
                            return Err(E::UnbalancedConditional);
                        }
                        if f.control_top().is_some() {
                            return Err(E::UnbalancedControlFlow);
                        }
                        f.control.pop();
                        f.exec.pop();
                    }
                    OP_VERIFY => {
                        need(stack, 1)?;
                        if cast_to_bool(top(stack, 1)) {
                            stack.pop();
                        } else {
                            return Err(E::Verify);
                        }
                    }
                    OP_RETURN => return Err(E::OpReturn),
                    OP_TOALTSTACK => {
                        need(stack, 1)?;
                        alt.push(stack.pop().unwrap());
                    }
                    OP_FROMALTSTACK => {
                        let Some(v) = alt.pop() else { return Err(E::InvalidAltstackOperation) };
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                    }
                    OP_2DROP => {
                        need(stack, 2)?;
                        stack.truncate(stack.len() - 2);
                    }
                    OP_2DUP | OP_3DUP | OP_2OVER => {
                        let (n, from) = match op {
                            OP_2DUP => (2, 2),
                            OP_3DUP => (3, 3),
                            _ => (2, 4),
                        };
                        need(stack, from)?;
                        for _ in 0..n {
                            let v = top(stack, from).clone();
                            m.op_cost += v.len() as i64;
                            stack.push(v);
                        }
                    }
                    OP_2ROT => {
                        need(stack, 6)?;
                        let l = stack.len();
                        let a = stack.remove(l - 6);
                        let b = stack.remove(l - 6);
                        m.op_cost += (a.len() + b.len()) as i64;
                        stack.push(a);
                        stack.push(b);
                    }
                    OP_2SWAP => {
                        need(stack, 4)?;
                        let l = stack.len();
                        stack.swap(l - 4, l - 2);
                        stack.swap(l - 3, l - 1);
                    }
                    OP_IFDUP => {
                        need(stack, 1)?;
                        if cast_to_bool(top(stack, 1)) {
                            let v = top(stack, 1).clone();
                            m.op_cost += v.len() as i64;
                            stack.push(v);
                        }
                    }
                    OP_DEPTH => {
                        let v = num::encode_i64(stack.len() as i64);
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                    }
                    OP_DROP => {
                        need(stack, 1)?;
                        stack.pop();
                    }
                    OP_DUP => {
                        need(stack, 1)?;
                        let v = top(stack, 1).clone();
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                    }
                    OP_NIP => {
                        need(stack, 2)?;
                        let l = stack.len();
                        stack.remove(l - 2);
                    }
                    OP_OVER => {
                        need(stack, 2)?;
                        let v = top(stack, 2).clone();
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                    }
                    OP_PICK | OP_ROLL => {
                        need(stack, 2)?;
                        let n = small(top(stack, 1))?;
                        stack.pop();
                        if n < 0 || n as u64 >= stack.len() as u64 {
                            return Err(E::InvalidStackOperation);
                        }
                        let at = stack.len() - n as usize - 1;
                        let v = if op == OP_ROLL {
                            m.op_cost += n;
                            stack.remove(at)
                        } else {
                            stack[at].clone()
                        };
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                    }
                    OP_ROT => {
                        need(stack, 3)?;
                        let l = stack.len();
                        stack.swap(l - 3, l - 2);
                        stack.swap(l - 2, l - 1);
                    }
                    OP_SWAP => {
                        need(stack, 2)?;
                        let l = stack.len();
                        stack.swap(l - 2, l - 1);
                    }
                    OP_TUCK => {
                        need(stack, 2)?;
                        let v = top(stack, 1).clone();
                        m.op_cost += v.len() as i64;
                        let l = stack.len();
                        stack.insert(l - 2, v);
                    }
                    OP_SIZE => {
                        need(stack, 1)?;
                        let v = num::encode_i64(top(stack, 1).len() as i64);
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                    }
                    OP_AND | OP_OR | OP_XOR => {
                        need(stack, 2)?;
                        let b = stack.pop().unwrap();
                        let a = stack.last_mut().unwrap();
                        if a.len() != b.len() {
                            return Err(E::InvalidOperandSize);
                        }
                        for (x, y) in a.iter_mut().zip(&b) {
                            match op {
                                OP_AND => *x &= y,
                                OP_OR => *x |= y,
                                _ => *x ^= y,
                            }
                        }
                        m.op_cost += a.len() as i64;
                    }
                    OP_INVERT => {
                        need(stack, 1)?;
                        let a = stack.last_mut().unwrap();
                        if a.len() > max_elem {
                            return Err(E::PushSize);
                        }
                        for x in a.iter_mut() {
                            *x = !*x;
                        }
                        m.op_cost += a.len() as i64;
                    }
                    OP_EQUAL | OP_EQUALVERIFY => {
                        need(stack, 2)?;
                        let eq = top(stack, 1) == top(stack, 2);
                        stack.truncate(stack.len() - 2);
                        let v = bool_item(eq);
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                        if op == OP_EQUALVERIFY {
                            if eq {
                                stack.pop();
                            } else {
                                return Err(E::EqualVerify);
                            }
                        }
                    }
                    OP_1ADD | OP_1SUB | OP_NEGATE | OP_ABS | OP_NOT | OP_0NOTEQUAL => {
                        need(stack, 1)?;
                        let bn = num(top(stack, 1), max_int)?;
                        let mut factor = 2;
                        let r = match op {
                            OP_1ADD => num::add(&bn, &Num::S(1), big).ok_or(range_err)?,
                            OP_1SUB => num::sub(&bn, &Num::S(1), big).ok_or(range_err)?,
                            OP_NEGATE => num::neg(&bn),
                            OP_ABS => {
                                if bn.is_neg() { num::neg(&bn) } else { bn }
                            }
                            OP_NOT => {
                                factor = 1;
                                Num::S(bn.is_zero() as i64)
                            }
                            _ => {
                                factor = 1;
                                Num::S(!bn.is_zero() as i64)
                            }
                        };
                        stack.pop();
                        let v = r.encode();
                        if big && v.len() > max_elem {
                            return Err(range_err);
                        }
                        m.op_cost += v.len() as i64 * factor;
                        stack.push(v);
                    }
                    OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_MOD | OP_BOOLAND | OP_BOOLOR | OP_NUMEQUAL | OP_NUMEQUALVERIFY
                    | OP_NUMNOTEQUAL | OP_LESSTHAN | OP_GREATERTHAN | OP_LESSTHANOREQUAL | OP_GREATERTHANOREQUAL | OP_MIN
                    | OP_MAX => {
                        need(stack, 2)?;
                        let (v1, v2) = (top(stack, 2), top(stack, 1));
                        let bn1 = num(v1, max_int)?;
                        let bn2 = num(v2, max_int)?;
                        let quad = (v1.len() * v2.len()) as i64;
                        let mut quad_cost = 0;
                        let mut factor = 1;
                        let b = |x: bool| Num::S(x as i64);
                        use std::cmp::Ordering::*;
                        let c = || bn1.cmp_num(&bn2);
                        let r = match op {
                            OP_ADD => {
                                factor = 2;
                                num::add(&bn1, &bn2, big).ok_or(range_err)?
                            }
                            OP_SUB => {
                                factor = 2;
                                num::sub(&bn1, &bn2, big).ok_or(range_err)?
                            }
                            OP_MUL => {
                                factor = 2;
                                quad_cost = quad;
                                num::mul(&bn1, &bn2, big).ok_or(range_err)?
                            }
                            OP_DIV => {
                                if bn2.is_zero() {
                                    return Err(E::DivByZero);
                                }
                                factor = 2;
                                quad_cost = quad;
                                num::div(&bn1, &bn2)
                            }
                            OP_MOD => {
                                if bn2.is_zero() {
                                    return Err(E::ModByZero);
                                }
                                factor = 2;
                                quad_cost = quad;
                                num::rem(&bn1, &bn2)
                            }
                            OP_BOOLAND => b(!bn1.is_zero() && !bn2.is_zero()),
                            OP_BOOLOR => b(!bn1.is_zero() || !bn2.is_zero()),
                            OP_NUMEQUAL | OP_NUMEQUALVERIFY => b(c() == Equal),
                            OP_NUMNOTEQUAL => b(c() != Equal),
                            OP_LESSTHAN => b(c() == Less),
                            OP_GREATERTHAN => b(c() == Greater),
                            OP_LESSTHANOREQUAL => b(c() != Greater),
                            OP_GREATERTHANOREQUAL => b(c() != Less),
                            OP_MIN => {
                                factor = 2;
                                if c() == Less { bn1.clone() } else { bn2.clone() }
                            }
                            _ => {
                                factor = 2;
                                if c() == Greater { bn1.clone() } else { bn2.clone() }
                            }
                        };
                        m.op_cost += quad_cost;
                        stack.truncate(stack.len() - 2);
                        let v = r.encode();
                        if big && v.len() > max_elem {
                            return Err(range_err);
                        }
                        m.op_cost += v.len() as i64 * factor;
                        stack.push(v);
                        if op == OP_NUMEQUALVERIFY {
                            if cast_to_bool(top(stack, 1)) {
                                stack.pop();
                            } else {
                                return Err(E::NumEqualVerify);
                            }
                        }
                    }
                    OP_LSHIFTNUM | OP_RSHIFTNUM => {
                        need(stack, 2)?;
                        if !big {
                            return Err(E::Unknown);
                        }
                        let bits = num(top(stack, 1), max_int)?.i32_clamped();
                        if bits < 0 {
                            return Err(E::InvalidBitShift);
                        }
                        stack.pop();
                        if bits == 0 {
                            num::check_encoding(top(stack, 1), minimal, max_int)?;
                        } else {
                            let x = num(top(stack, 1), max_int)?;
                            stack.pop();
                            let r = if op == OP_LSHIFTNUM { num::shl(&x, bits as u64) } else { num::shr(&x, bits as u64) };
                            let v = r.ok_or(range_err)?.encode();
                            if v.len() > max_elem {
                                return Err(E::PushSize);
                            }
                            stack.push(v);
                        }
                        m.op_cost += top(stack, 1).len() as i64;
                    }
                    OP_WITHIN => {
                        need(stack, 3)?;
                        let x = num(top(stack, 3), max_int)?;
                        let lo = num(top(stack, 2), max_int)?;
                        let hi = num(top(stack, 1), max_int)?;
                        let v = lo.cmp_num(&x).is_le() && x.cmp_num(&hi).is_lt();
                        stack.truncate(stack.len() - 3);
                        let v = bool_item(v);
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                    }
                    OP_RIPEMD160 | OP_SHA1 | OP_SHA256 | OP_HASH160 | OP_HASH256 => {
                        need(stack, 1)?;
                        let v = stack.pop().unwrap();
                        let (h, two): (Vec<u8>, bool) = match op {
                            OP_RIPEMD160 => (crate::ripemd160(&v).to_vec(), false),
                            OP_SHA1 => (crate::sha1(&v).to_vec(), false),
                            OP_SHA256 => (crate::sha256(&v).to_vec(), false),
                            OP_HASH160 => (crate::hash160(&v).to_vec(), true),
                            _ => (crate::sha256d(&v).to_vec(), true),
                        };
                        m.tally_hash(v.len(), two);
                        m.op_cost += h.len() as i64;
                        stack.push(h);
                    }
                    OP_CODESEPARATOR => f.begin_code = f.pc,
                    OP_CHECKSIG | OP_CHECKSIGVERIFY => {
                        need(stack, 2)?;
                        let (s, pk) = (top(stack, 2), top(stack, 1));
                        sig::check_tx_sig_encoding(s, flags, Kind::Any)?;
                        sig::check_pubkey_encoding(pk, flags)?;
                        let mut ok = false;
                        if !s.is_empty() {
                            let code = cleanup_script_code(f.code.bytes()[f.begin_code..].to_vec(), s, flags);
                            let (good, n) = check_sig(s, pk, &code, ctx, n_in, flags);
                            ok = good;
                            m.sig_checks += 1;
                            if n > 0 {
                                m.tally_hash(n, true);
                            }
                            if !ok && flags & SCRIPT_VERIFY_NULLFAIL != 0 {
                                return Err(E::SigNullFail);
                            }
                        }
                        stack.truncate(stack.len() - 2);
                        let v = bool_item(ok);
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                        if op == OP_CHECKSIGVERIFY {
                            if ok {
                                stack.pop();
                            } else {
                                return Err(E::CheckSigVerify);
                            }
                        }
                    }
                    OP_CHECKDATASIG | OP_CHECKDATASIGVERIFY => {
                        need(stack, 3)?;
                        let (s, msg, pk) = (top(stack, 3), top(stack, 2), top(stack, 1));
                        sig::check_data_sig_encoding(s, flags)?;
                        sig::check_pubkey_encoding(pk, flags)?;
                        let mut ok = false;
                        if !s.is_empty() {
                            let h = crate::sha256(msg);
                            ok = sig::verify_signature(s, pk, &h);
                            m.sig_checks += 1;
                            m.tally_hash(msg.len(), false);
                            if !ok && flags & SCRIPT_VERIFY_NULLFAIL != 0 {
                                return Err(E::SigNullFail);
                            }
                        }
                        stack.truncate(stack.len() - 3);
                        let v = bool_item(ok);
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                        if op == OP_CHECKDATASIGVERIFY {
                            if ok {
                                stack.pop();
                            } else {
                                return Err(E::CheckDataSigVerify);
                            }
                        }
                    }
                    OP_CHECKMULTISIG | OP_CHECKMULTISIGVERIFY => {
                        need(stack, 1)?;
                        let n_keys = small(top(stack, 1))?;
                        if !(0..=MAX_PUBKEYS_PER_MULTISIG).contains(&n_keys) {
                            return Err(E::PubkeyCount);
                        }
                        if !vm_limits {
                            op_count += n_keys as u32;
                            if op_count > MAX_OPS_PER_SCRIPT_LEGACY {
                                return Err(E::OpCount);
                            }
                        }
                        let i_top_key = 2usize;
                        let i_sig_count = i_top_key + n_keys as usize;
                        need(stack, i_sig_count)?;
                        let n_sigs = small(top(stack, i_sig_count))?;
                        if n_sigs < 0 || n_sigs > n_keys {
                            return Err(E::SigCount);
                        }
                        let i_top_sig = i_sig_count + 1;
                        let i_dummy = i_top_sig + n_sigs as usize;
                        need(stack, i_dummy)?;
                        let mut ok = true;
                        if flags & SCRIPT_ENABLE_SCHNORR_MULTISIG != 0 && !top(stack, i_dummy).is_empty() {
                            let dummy = top(stack, i_dummy);
                            let bits = decode_bitfield(dummy, n_keys as u32)?;
                            if bits.count_ones() as i64 != n_sigs {
                                return Err(E::InvalidBitCount);
                            }
                            let code = &f.code.bytes()[f.begin_code..];
                            let i_bottom_key = i_top_key + n_keys as usize - 1;
                            let i_bottom_sig = i_top_sig + n_sigs as usize - 1;
                            let mut k = 0usize;
                            for s_i in 0..n_sigs as usize {
                                if bits >> k == 0 {
                                    return Err(E::InvalidBitRange);
                                }
                                while (bits >> k) & 1 == 0 {
                                    k += 1;
                                }
                                if k as i64 >= n_keys {
                                    return Err(E::PubkeyCount);
                                }
                                let s = top(stack, i_bottom_sig - s_i);
                                let pk = top(stack, i_bottom_key - k);
                                sig::check_tx_sig_encoding(s, flags, Kind::Schnorr)?;
                                sig::check_pubkey_encoding(pk, flags)?;
                                let (good, n) = check_sig(s, pk, code, ctx, n_in, flags);
                                if !good {
                                    return Err(E::SigNullFail);
                                }
                                m.sig_checks += 1;
                                if n > 0 {
                                    m.tally_hash(n, true);
                                }
                                k += 1;
                            }
                            if bits >> k != 0 {
                                return Err(E::InvalidBitCount);
                            }
                        } else {
                            let mut code = f.code.bytes()[f.begin_code..].to_vec();
                            for k in 0..n_sigs as usize {
                                code = cleanup_script_code(code, top(stack, i_top_sig + k), flags);
                            }
                            let (mut sigs_left, mut keys_left) = (n_sigs, n_keys);
                            while ok && sigs_left > 0 {
                                let s = top(stack, i_top_sig + (n_sigs - sigs_left) as usize);
                                let pk = top(stack, i_top_key + (n_keys - keys_left) as usize);
                                sig::check_tx_sig_encoding(s, flags, Kind::Ecdsa)?;
                                sig::check_pubkey_encoding(pk, flags)?;
                                let (good, n) = check_sig(s, pk, &code, ctx, n_in, flags);
                                if n > 0 {
                                    m.tally_hash(n, true);
                                }
                                if good {
                                    sigs_left -= 1;
                                }
                                keys_left -= 1;
                                if sigs_left > keys_left {
                                    ok = false;
                                }
                            }
                            let all_null = (0..n_sigs as usize).all(|i| top(stack, i_top_sig + i).is_empty());
                            if !ok && flags & SCRIPT_VERIFY_NULLFAIL != 0 && !all_null {
                                return Err(E::SigNullFail);
                            }
                            if !all_null {
                                m.sig_checks += n_keys;
                            }
                        }
                        stack.truncate(stack.len() - i_dummy);
                        let v = bool_item(ok);
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                        if op == OP_CHECKMULTISIGVERIFY {
                            if ok {
                                stack.pop();
                            } else {
                                return Err(E::CheckMultisigVerify);
                            }
                        }
                    }
                    OP_CAT => {
                        need(stack, 2)?;
                        if top(stack, 2).len() + top(stack, 1).len() > max_elem {
                            return Err(E::PushSize);
                        }
                        let b = stack.pop().unwrap();
                        let a = stack.last_mut().unwrap();
                        a.extend_from_slice(&b);
                        m.op_cost += a.len() as i64;
                    }
                    OP_SPLIT => {
                        need(stack, 2)?;
                        let pos = small(top(stack, 1))?;
                        let data = top(stack, 2);
                        if pos < 0 || pos as u64 > data.len() as u64 {
                            return Err(E::InvalidSplitRange);
                        }
                        stack.pop();
                        let mut a = stack.pop().unwrap();
                        let b = a.split_off(pos as usize);
                        m.op_cost += (a.len() + b.len()) as i64;
                        stack.push(a);
                        stack.push(b);
                    }
                    OP_REVERSEBYTES => {
                        need(stack, 1)?;
                        let a = stack.last_mut().unwrap();
                        a.reverse();
                        m.op_cost += a.len() as i64;
                    }
                    OP_NUM2BIN => {
                        need(stack, 2)?;
                        let size = small(top(stack, 1))? as u64;
                        if size > max_elem as u64 {
                            return Err(E::PushSize);
                        }
                        stack.pop();
                        let raw = stack.last_mut().unwrap();
                        num::minimally_encode(raw);
                        let size = size as usize;
                        if raw.len() > size {
                            return Err(E::ImpossibleEncoding);
                        }
                        if raw.len() < size {
                            let mut sign = 0u8;
                            if let Some(l) = raw.last_mut() {
                                sign = *l & 0x80;
                                *l &= 0x7f;
                            }
                            raw.resize(size - 1, 0);
                            raw.push(sign);
                        }
                        m.op_cost += raw.len() as i64;
                    }
                    OP_BIN2NUM => {
                        need(stack, 1)?;
                        let n = stack.last_mut().unwrap();
                        num::minimally_encode(n);
                        m.op_cost += n.len() as i64;
                        if !num::is_minimally_encoded(n, max_int) {
                            return Err(range_err);
                        }
                    }
                    OP_LSHIFTBIN | OP_RSHIFTBIN => {
                        need(stack, 2)?;
                        let bits = num(top(stack, 1), max_int)?.i32_clamped();
                        if bits < 0 {
                            return Err(E::InvalidBitShift);
                        }
                        stack.pop();
                        let mut d = stack.pop().unwrap();
                        bit_shift_blob(&mut d, bits as usize, op == OP_RSHIFTBIN);
                        if d.len() > max_elem {
                            return Err(E::PushSize);
                        }
                        m.op_cost += d.len() as i64;
                        stack.push(d);
                    }
                    OP_INPUTINDEX | OP_ACTIVEBYTECODE | OP_TXVERSION | OP_TXINPUTCOUNT | OP_TXOUTPUTCOUNT | OP_TXLOCKTIME => {
                        let v = match op {
                            OP_INPUTINDEX => num::encode_i64(n_in as i64),
                            OP_ACTIVEBYTECODE => {
                                let c = &f.code.bytes()[f.begin_code..];
                                if c.len() > max_elem {
                                    return Err(E::PushSize);
                                }
                                c.to_vec()
                            }
                            OP_TXVERSION => num::encode_i64(tx.version as i64),
                            OP_TXINPUTCOUNT => num::encode_i64(tx.inputs.len() as i64),
                            OP_TXOUTPUTCOUNT => num::encode_i64(tx.outputs.len() as i64),
                            _ => num::encode_i64(tx.lock_time as i64),
                        };
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                    }
                    OP_UTXOTOKENCATEGORY..=OP_OUTPUTTOKENAMOUNT | OP_UTXOVALUE..=OP_OUTPUTBYTECODE => {
                        if (OP_UTXOTOKENCATEGORY..=OP_OUTPUTTOKENAMOUNT).contains(&op) && !tokens {
                            return Err(E::BadOpcode);
                        }
                        need(stack, 1)?;
                        let index = small(top(stack, 1))?;
                        stack.pop();
                        let input = || -> Result<usize, E> {
                            if index < 0 || index as u64 >= tx.inputs.len() as u64 { Err(E::InvalidTxInputIndex) } else { Ok(index as usize) }
                        };
                        let output = || -> Result<usize, E> {
                            if index < 0 || index as u64 >= tx.outputs.len() as u64 { Err(E::InvalidTxOutputIndex) } else { Ok(index as usize) }
                        };
                        let v = match op {
                            OP_UTXOVALUE => num::encode_i64(ctx.coins[input()?].value as i64),
                            OP_UTXOBYTECODE => {
                                let b = bytecode(ctx.coins[input()?].script, tokens);
                                if b.len() > max_elem {
                                    return Err(E::PushSize);
                                }
                                b.to_vec()
                            }
                            OP_OUTPOINTTXHASH => tx.inputs[input()?].prevout.txid.0.to_vec(),
                            OP_OUTPOINTINDEX => num::encode_i64(tx.inputs[input()?].prevout.vout as i64),
                            OP_INPUTBYTECODE => {
                                let b = &tx.inputs[input()?].script_sig;
                                if b.len() > max_elem {
                                    return Err(E::PushSize);
                                }
                                b.clone()
                            }
                            OP_INPUTSEQUENCENUMBER => num::encode_i64(tx.inputs[input()?].sequence as i64),
                            OP_OUTPUTVALUE => num::encode_i64(tx.outputs[output()?].value as i64),
                            OP_OUTPUTBYTECODE => {
                                let b = bytecode(&tx.outputs[output()?].script_pubkey, tokens);
                                if b.len() > max_elem {
                                    return Err(E::PushSize);
                                }
                                b.to_vec()
                            }
                            OP_UTXOTOKENCATEGORY => token_category(&token_of(ctx.coins[input()?].script)),
                            OP_UTXOTOKENCOMMITMENT => {
                                let c = token_commitment(&token_of(ctx.coins[input()?].script));
                                if c.len() > max_elem {
                                    return Err(E::PushSize);
                                }
                                c
                            }
                            OP_UTXOTOKENAMOUNT => token_amount(&token_of(ctx.coins[input()?].script)),
                            OP_OUTPUTTOKENCATEGORY => token_category(&token_of(&tx.outputs[output()?].script_pubkey)),
                            OP_OUTPUTTOKENCOMMITMENT => {
                                let c = token_commitment(&token_of(&tx.outputs[output()?].script_pubkey));
                                if c.len() > max_elem {
                                    return Err(E::PushSize);
                                }
                                c
                            }
                            _ => token_amount(&token_of(&tx.outputs[output()?].script_pubkey)),
                        };
                        m.op_cost += v.len() as i64;
                        stack.push(v);
                    }
                    _ => return Err(E::BadOpcode),
                }
            }
            // Size limits.
            if stack.len() + alt.len() + functions.len() > MAX_STACK_SIZE {
                return Err(E::StackSize);
            }
            if vm_limits {
                if let Some((cost_limit, iters_limit)) = m.limits {
                    if m.composite_op_cost(flags) > cost_limit {
                        return Err(E::OpCost);
                    }
                    if m.hash_iters > iters_limit {
                        return Err(E::TooManyHashIters);
                    }
                }
                if !may2026 && frames[fi].exec.size as usize > may2025::MAX_CONDITIONAL_STACK_DEPTH {
                    return Err(E::ConditionalStackDepth);
                }
            }
            if may2026 {
                // EvalStack::depth: the frames below, this one's IFs and loops, and how many frames are open.
                let top_depth = match &pushed {
                    Some(_) => frames[fi].depth() + frames.len(),
                    None => frames[fi].depth() + frames.len() - 1,
                };
                if top_depth > may2026::MAX_CONTROL_STACK_DEPTH {
                    return Err(E::ControlStackDepth);
                }
            }
        }
        if let Some(code) = pushed {
            let cumulative = frames[fi].depth();
            frames.push(Frame::new(cumulative, Code::Shared(code)));
            continue;
        }
        let f = &frames[fi];
        if f.exec.size != 0 {
            return Err(E::UnbalancedConditional);
        }
        if !f.control.is_empty() {
            return Err(E::UnbalancedControlFlow);
        }
        frames.pop();
    }
    Ok(())
}

/// DecodeBitfield: the Schnorr multisig dummy as a little-endian bitfield of `size` bits.
fn decode_bitfield(v: &[u8], size: u32) -> Result<u32, E> {
    if size > 32 {
        return Err(E::InvalidBitfieldSize);
    }
    let n = size.div_ceil(8) as usize;
    if v.len() != n {
        return Err(E::InvalidBitfieldSize);
    }
    let mut bits = 0u32;
    for (i, b) in v.iter().enumerate() {
        bits |= (*b as u32) << (8 * i);
    }
    let mask = ((1u64 << size) - 1) as u32;
    if bits & mask != bits {
        return Err(E::InvalidBitRange);
    }
    Ok(bits)
}

/// bitShiftBlob: shift a byte string as one big-endian number of len*8 bits, zeros coming in.
pub fn bit_shift_blob(d: &mut [u8], nbits: usize, right: bool) {
    let n = d.len();
    if n == 0 || nbits == 0 {
        return;
    }
    if nbits >= n * 8 {
        d.fill(0);
        return;
    }
    let (bytes, bits) = (nbits / 8, (nbits % 8) as u32);
    if right {
        d.copy_within(0..n - bytes, bytes);
        d[..bytes].fill(0);
        if bits > 0 {
            let mut carry = 0u8;
            for x in d[bytes..].iter_mut() {
                let v = *x;
                *x = (v >> bits) | carry;
                carry = v << (8 - bits);
            }
        }
    } else {
        d.copy_within(bytes..n, 0);
        d[n - bytes..].fill(0);
        if bits > 0 {
            let mut carry = 0u8;
            for x in d[..n - bytes].iter_mut().rev() {
                let v = *x;
                *x = (v << bits) | carry;
                carry = v >> (8 - bits);
            }
        }
    }
}

/// VerifyScript: an input's scriptSig and the coin's locking script (and a P2SH redeem script), with what it cost.
pub fn verify_script(script_sig: &[u8], script_pubkey: &[u8], mut flags: u32, ctx: &TxContext, n_in: usize) -> Result<Metrics, E> {
    if flags & SCRIPT_ENABLE_SIGHASH_FORKID != 0 {
        flags |= SCRIPT_VERIFY_STRICTENC;
    }
    let mut push_only_known = false;
    if flags & SCRIPT_VERIFY_SIGPUSHONLY != 0 {
        if !is_push_only(script_sig) {
            return Err(E::SigPushOnly);
        }
        push_only_known = true;
    }
    let mut m = Metrics::default();
    if flags & SCRIPT_ENABLE_MAY2025 != 0 {
        m.set_limits(flags, script_sig.len());
    }
    let mut stack: Stack = Vec::new();
    eval_script(&mut stack, script_sig, flags, ctx, n_in, &mut m)?;
    let p2sh = if flags & SCRIPT_VERIFY_P2SH != 0 { p2sh_kind(script_pubkey, flags) } else { None };
    let copy = p2sh.map(|_| stack.clone());
    eval_script(&mut stack, script_pubkey, flags, ctx, n_in, &mut m)?;
    if stack.last().is_none_or(|v| !cast_to_bool(v)) {
        return Err(E::EvalFalse);
    }
    if let (Some(p2sh32), Some(copy)) = (p2sh, copy) {
        if !push_only_known && !is_push_only(script_sig) {
            return Err(E::SigPushOnly);
        }
        stack = copy;
        let redeem = stack.pop().expect("P2SH's hash check needs an item");
        if flags & SCRIPT_DISALLOW_SEGWIT_RECOVERY == 0 && !p2sh32 && stack.is_empty() && is_witness_program(&redeem) {
            return Ok(m);
        }
        eval_script(&mut stack, &redeem, flags, ctx, n_in, &mut m)?;
        if stack.last().is_none_or(|v| !cast_to_bool(v)) {
            return Err(E::EvalFalse);
        }
    }
    if flags & SCRIPT_VERIFY_CLEANSTACK != 0 && stack.len() != 1 {
        return Err(E::CleanStack);
    }
    if flags & SCRIPT_VERIFY_INPUT_SIGCHECKS != 0 && (script_sig.len() as i64) < m.sig_checks * 43 - 60 {
        return Err(E::InputSigchecks);
    }
    Ok(m)
}

/// Check input `n_in` of `ctx` as a block does (CScriptCheck): its scriptSig against the locking script of the coin
/// it spends (the script after a token prefix that parses), with `flags` (see [`crate::flags::block_flags`]).
pub fn verify_input(ctx: &TxContext, n_in: usize, flags: u32) -> Result<Metrics, E> {
    use std::sync::atomic::Ordering::Relaxed;
    let spk = cashtoken::locking(ctx.coins[n_in].script);
    let r = verify_script(&ctx.tx.inputs[n_in].script_sig, spk, flags, ctx, n_in);
    crate::stats::INPUTS.fetch_add(1, Relaxed);
    if r.is_err() {
        crate::stats::FAILED.fetch_add(1, Relaxed);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bchvm_bit_shift_blob() {
        let mut d = [0x12, 0x34];
        bit_shift_blob(&mut d, 4, false);
        assert_eq!(d, [0x23, 0x40]);
        let mut d = [0x12, 0x34];
        bit_shift_blob(&mut d, 4, true);
        assert_eq!(d, [0x01, 0x23]);
        let mut d = [0x12, 0x34, 0x56];
        bit_shift_blob(&mut d, 12, true);
        assert_eq!(d, [0x00, 0x01, 0x23]);
        let mut d = [0x12, 0x34, 0x56];
        bit_shift_blob(&mut d, 9, false);
        assert_eq!(d, [0x68, 0xac, 0x00]);
    }
}
