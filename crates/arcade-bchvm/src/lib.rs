//! Bitcoin Cash's script machine, as Bitcoin Cash Node runs it (BCHN master 4d080a730, 2026-12-27, src/script):
//! every opcode and rule through the May 2026 upgrade, each switched by the flags of the height a block is at, so
//! the whole history checks with one machine.
//!
//! - [`interp`]: EvalScript and VerifyScript (P2SH and P2SH32, CLEANSTACK, SIGPUSHONLY, the segwit-recovery
//!   exception), the 2025 VM limits (operation cost, hash iterations) and big integers, the 2026 loops, functions,
//!   shifts and OP_INVERT, native and CashTokens introspection.
//! - [`sighash`]: the legacy signature hash and FORKID's (BIP143-like, token data before the script code,
//!   SIGHASH_UTXOS).
//! - [`sig`]: signature and key encodings; ECDSA (lax DER, as libsecp256k1 reads it) and Bitcoin Cash's own Schnorr
//!   (not BIP340: SHA256(R.x | compressed P | m), R.y a quadratic residue).
//! - [`num`]: script numbers, 64-bit and big (up to 10,000 bytes).
//! - [`flags`]: which flags a block at a height runs with, per network (validation.cpp GetNextBlockScriptFlags).
//! - [`policy`]: the standardness rules (policy.cpp), for the conformance tests and anything relaying.
//! - [`asm`]: Bitcoin Cash Node's test script notation (core_read.cpp ParseScript).

pub mod asm;
pub mod flags;
pub mod interp;
pub mod num;
pub mod opcodes;
pub mod policy;
pub mod sig;
pub mod sighash;

pub use flags::*;

/// Running counts since the process started (relaxed, for reports): inputs verified, of them failed, signatures
/// checked as ECDSA and as Schnorr.
pub mod stats {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    pub(crate) static INPUTS: AtomicU64 = AtomicU64::new(0);
    pub(crate) static FAILED: AtomicU64 = AtomicU64::new(0);
    pub(crate) static ECDSA: AtomicU64 = AtomicU64::new(0);
    pub(crate) static SCHNORR: AtomicU64 = AtomicU64::new(0);

    /// (inputs, failed, ECDSA checks, Schnorr checks).
    pub fn get() -> (u64, u64, u64, u64) {
        (INPUTS.load(Relaxed), FAILED.load(Relaxed), ECDSA.load(Relaxed), SCHNORR.load(Relaxed))
    }
}
pub use interp::{verify_input, verify_script, Coin, Metrics, TxContext};

/// Bitcoin Cash Node's ScriptError (script_error.h), in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScriptError {
    Ok,
    Unknown,
    EvalFalse,
    OpReturn,
    ScriptSize,
    PushSize,
    OpCount,
    StackSize,
    SigCount,
    PubkeyCount,
    InputSigchecks,
    InvalidOperandSize,
    InvalidNumberRange32Bit,
    ImpossibleEncoding,
    InvalidSplitRange,
    InvalidBitCount,
    Verify,
    EqualVerify,
    CheckMultisigVerify,
    CheckSigVerify,
    CheckDataSigVerify,
    NumEqualVerify,
    BadOpcode,
    DisabledOpcode,
    InvalidStackOperation,
    InvalidAltstackOperation,
    UnbalancedConditional,
    UnbalancedControlFlow,
    DivByZero,
    ModByZero,
    InvalidBitfieldSize,
    InvalidBitRange,
    NegativeLocktime,
    UnsatisfiedLocktime,
    SigHashtype,
    SigDer,
    MinimalData,
    SigPushOnly,
    SigHighS,
    PubkeyType,
    CleanStack,
    MinimalIf,
    SigNullFail,
    MinimalNum,
    SigBadLength,
    SigNonSchnorr,
    DiscourageUpgradableNops,
    IllegalForkid,
    MustUseForkid,
    SigchecksLimitExceeded,
    InvalidNumberRange64Bit,
    ContextNotPresent,
    LimitedContextNoSiblingInfo,
    InvalidTxInputIndex,
    InvalidTxOutputIndex,
    OpCost,
    TooManyHashIters,
    ConditionalStackDepth,
    InvalidNumberRangeBigInt,
    ControlStackDepth,
    InvalidFunctionIdentifier,
    FunctionOverwriteDisallowed,
    InvokedUndefinedFunction,
    InvalidBitShift,
}

impl ScriptError {
    /// The name Bitcoin Cash Node's script_tests.json uses for it (script_tests.cpp script_errors).
    pub fn test_name(self) -> &'static str {
        use ScriptError::*;
        match self {
            Ok => "OK",
            Unknown => "UNKNOWN_ERROR",
            EvalFalse => "EVAL_FALSE",
            OpReturn => "OP_RETURN",
            ScriptSize => "SCRIPT_SIZE",
            PushSize => "PUSH_SIZE",
            OpCount => "OP_COUNT",
            StackSize => "STACK_SIZE",
            SigCount => "SIG_COUNT",
            PubkeyCount => "PUBKEY_COUNT",
            InputSigchecks => "INPUT_SIGCHECKS",
            InvalidOperandSize => "OPERAND_SIZE",
            InvalidNumberRange32Bit => "INVALID_NUMBER_RANGE_32_BIT",
            InvalidNumberRange64Bit => "INVALID_NUMBER_RANGE_64_BIT",
            InvalidNumberRangeBigInt => "INVALID_NUMBER_RANGE_BIG_INT",
            ImpossibleEncoding => "IMPOSSIBLE_ENCODING",
            InvalidSplitRange => "SPLIT_RANGE",
            InvalidBitCount => "INVALID_BIT_COUNT",
            Verify => "VERIFY",
            EqualVerify => "EQUALVERIFY",
            CheckMultisigVerify => "CHECKMULTISIGVERIFY",
            CheckSigVerify => "CHECKSIGVERIFY",
            CheckDataSigVerify => "CHECKDATASIGVERIFY",
            NumEqualVerify => "NUMEQUALVERIFY",
            BadOpcode => "BAD_OPCODE",
            DisabledOpcode => "DISABLED_OPCODE",
            InvalidStackOperation => "INVALID_STACK_OPERATION",
            InvalidAltstackOperation => "INVALID_ALTSTACK_OPERATION",
            UnbalancedConditional => "UNBALANCED_CONDITIONAL",
            UnbalancedControlFlow => "UNBALANCED_CONTROL_FLOW",
            NegativeLocktime => "NEGATIVE_LOCKTIME",
            UnsatisfiedLocktime => "UNSATISFIED_LOCKTIME",
            SigHashtype => "SIG_HASHTYPE",
            SigDer => "SIG_DER",
            MinimalData => "MINIMALDATA",
            SigPushOnly => "SIG_PUSHONLY",
            SigHighS => "SIG_HIGH_S",
            PubkeyType => "PUBKEYTYPE",
            CleanStack => "CLEANSTACK",
            MinimalIf => "MINIMALIF",
            SigNullFail => "NULLFAIL",
            MinimalNum => "MINIMALNUM",
            SigBadLength => "SIG_BADLENGTH",
            SigNonSchnorr => "SIG_NONSCHNORR",
            DiscourageUpgradableNops => "DISCOURAGE_UPGRADABLE_NOPS",
            IllegalForkid => "ILLEGAL_FORKID",
            MustUseForkid => "MISSING_FORKID",
            DivByZero => "DIV_BY_ZERO",
            ModByZero => "MOD_BY_ZERO",
            InvalidBitfieldSize => "BITFIELD_SIZE",
            InvalidBitRange => "BIT_RANGE",
            OpCost => "OP_COST",
            TooManyHashIters => "HASH_ITERS",
            ConditionalStackDepth => "CONDITIONAL_STACK_DEPTH",
            ControlStackDepth => "CONTROL_STACK_DEPTH",
            SigchecksLimitExceeded => "SIGCHECKS_LIMIT_EXCEEDED",
            ContextNotPresent => "CONTEXT_NOT_PRESENT",
            LimitedContextNoSiblingInfo => "LIMITED_CONTEXT_NO_SIBLING_INFO",
            InvalidTxInputIndex => "INVALID_TX_INPUT_INDEX",
            InvalidTxOutputIndex => "INVALID_TX_OUTPUT_INDEX",
            InvalidFunctionIdentifier => "INVALID_FUNCTION_IDENTIFIER",
            FunctionOverwriteDisallowed => "FUNCTION_OVERWRITE_DISALLOWED",
            InvokedUndefinedFunction => "INVOKED_UNDEFINED_FUNCTION",
            InvalidBitShift => "INVALID_BIT_SHIFT",
        }
    }
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.test_name())
    }
}

impl std::error::Error for ScriptError {}

/// The most bytes in a script (MAX_SCRIPT_SIZE).
pub const MAX_SCRIPT_SIZE: usize = 10_000;
/// The most bytes in a stack item before May 2025 (MAX_SCRIPT_ELEMENT_SIZE_LEGACY).
pub const MAX_SCRIPT_ELEMENT_SIZE_LEGACY: usize = 520;
/// The most opcodes in a script before May 2025 (MAX_OPS_PER_SCRIPT_LEGACY).
pub const MAX_OPS_PER_SCRIPT_LEGACY: u32 = 201;
pub const MAX_PUBKEYS_PER_MULTISIG: i64 = 20;
/// Stack, alt stack and function table together (MAX_STACK_SIZE).
pub const MAX_STACK_SIZE: usize = 1000;
pub const LOCKTIME_THRESHOLD: u32 = 500_000_000;
/// The most SigChecks in one transaction (MAX_TX_SIGCHECKS), from Phonon (May 2020).
pub const MAX_TX_SIGCHECKS: u64 = 3000;
/// A block's SigChecks: at most its size limit over this (BLOCK_MAXBYTES_MAXSIGCHECKS_RATIO).
pub const BLOCK_MAXBYTES_MAXSIGCHECKS_RATIO: u64 = 141;

/// May 2025 (Upgrade 11, CHIP-2021-05-vm-limits) constants, vm_limits.h.
pub mod may2025 {
    pub const MAX_SCRIPT_ELEMENT_SIZE: usize = super::MAX_SCRIPT_SIZE;
    pub const OPCODE_COST: i64 = 100;
    pub const MAX_CONDITIONAL_STACK_DEPTH: usize = 100;
    pub const SIG_CHECK_COST_FACTOR: i64 = 26_000;
    pub const HASH_ITER_BONUS_FOR_NONSTD_TXNS: u64 = 7;
    pub const OP_COST_BUDGET_PER_INPUT_BYTE: u64 = 800;
    pub const HASH_COST_PENALTY_FOR_STD_TXNS: i64 = 3;
    pub const HASH_BLOCK_SIZE: i64 = 64;
    pub const INPUT_SCRIPT_SIZE_FIXED_CREDIT: u64 = 41;

    pub fn hash_iters_limit(standard: bool, script_sig_size: u64) -> i64 {
        let factor = if standard { 1 } else { HASH_ITER_BONUS_FOR_NONSTD_TXNS };
        (((script_sig_size + INPUT_SCRIPT_SIZE_FIXED_CREDIT) * factor) / 2) as i64
    }

    pub fn op_cost_limit(script_sig_size: u64) -> i64 {
        ((script_sig_size + INPUT_SCRIPT_SIZE_FIXED_CREDIT) * OP_COST_BUDGET_PER_INPUT_BYTE) as i64
    }

    pub fn hash_iter_op_cost_factor(standard: bool) -> i64 {
        if standard { HASH_BLOCK_SIZE * HASH_COST_PENALTY_FOR_STD_TXNS } else { HASH_BLOCK_SIZE }
    }

    pub fn hash_iters(message_len: u64, two_round: bool) -> i64 {
        two_round as i64 + 1 + ((message_len + 8) / HASH_BLOCK_SIZE as u64) as i64
    }
}

/// May 2026 (Upgrade 12) constants.
pub mod may2026 {
    pub const MAX_CONTROL_STACK_DEPTH: usize = super::may2025::MAX_CONDITIONAL_STACK_DEPTH;
    pub const MAX_FUNCTION_IDENTIFIER_SIZE: usize = 7;
}

pub(crate) fn sha256(b: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(b).into()
}

pub(crate) fn sha256d(b: &[u8]) -> [u8; 32] {
    sha256(&sha256(b))
}

pub(crate) fn ripemd160(b: &[u8]) -> [u8; 20] {
    use ripemd::Digest;
    ripemd::Ripemd160::digest(b).into()
}

pub(crate) fn sha1(b: &[u8]) -> [u8; 20] {
    use sha1::Digest;
    sha1::Sha1::digest(b).into()
}

pub(crate) fn hash160(b: &[u8]) -> [u8; 20] {
    ripemd160(&sha256(b))
}

pub(crate) fn write_compact(o: &mut Vec<u8>, n: u64) {
    arcade_chain::encode::write_varint(o, n);
}
