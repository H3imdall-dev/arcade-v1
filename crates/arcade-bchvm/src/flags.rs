//! Script flags (script_flags.h) and the ones a block runs with at a height (validation.cpp
//! GetNextBlockScriptFlags), per Bitcoin Cash network.

pub const SCRIPT_VERIFY_NONE: u32 = 0;
pub const SCRIPT_VERIFY_P2SH: u32 = 1 << 0;
pub const SCRIPT_VERIFY_STRICTENC: u32 = 1 << 1;
pub const SCRIPT_VERIFY_DERSIG: u32 = 1 << 2;
pub const SCRIPT_VERIFY_LOW_S: u32 = 1 << 3;
pub const SCRIPT_VERIFY_SIGPUSHONLY: u32 = 1 << 5;
pub const SCRIPT_VERIFY_MINIMALDATA: u32 = 1 << 6;
pub const SCRIPT_VERIFY_DISCOURAGE_UPGRADABLE_NOPS: u32 = 1 << 7;
pub const SCRIPT_VERIFY_CLEANSTACK: u32 = 1 << 8;
pub const SCRIPT_VERIFY_CHECKLOCKTIMEVERIFY: u32 = 1 << 9;
pub const SCRIPT_VERIFY_CHECKSEQUENCEVERIFY: u32 = 1 << 10;
pub const SCRIPT_VERIFY_MINIMALIF: u32 = 1 << 13;
pub const SCRIPT_VERIFY_NULLFAIL: u32 = 1 << 14;
pub const SCRIPT_ENABLE_SIGHASH_FORKID: u32 = 1 << 16;
pub const SCRIPT_DISALLOW_SEGWIT_RECOVERY: u32 = 1 << 20;
pub const SCRIPT_ENABLE_SCHNORR_MULTISIG: u32 = 1 << 21;
pub const SCRIPT_VERIFY_INPUT_SIGCHECKS: u32 = 1 << 22;
pub const SCRIPT_ENFORCE_SIGCHECKS: u32 = 1 << 23;
pub const SCRIPT_ENABLE_P2SH_32: u32 = 1 << 24;
pub const SCRIPT_ENABLE_TOKENS: u32 = 1 << 25;
pub const SCRIPT_ENABLE_MAY2025: u32 = 1 << 26;
pub const SCRIPT_VM_LIMITS_STANDARD: u32 = 1 << 27;
pub const SCRIPT_ENABLE_MAY2026: u32 = 1 << 28;

/// policy.h MANDATORY_SCRIPT_VERIFY_FLAGS.
pub const MANDATORY_SCRIPT_VERIFY_FLAGS: u32 = SCRIPT_VERIFY_P2SH
    | SCRIPT_VERIFY_STRICTENC
    | SCRIPT_ENABLE_SIGHASH_FORKID
    | SCRIPT_VERIFY_LOW_S
    | SCRIPT_VERIFY_NULLFAIL
    | SCRIPT_VERIFY_MINIMALDATA
    | SCRIPT_ENABLE_SCHNORR_MULTISIG
    | SCRIPT_ENFORCE_SIGCHECKS;

/// policy.h STANDARD_SCRIPT_VERIFY_FLAGS.
pub const STANDARD_SCRIPT_VERIFY_FLAGS: u32 = MANDATORY_SCRIPT_VERIFY_FLAGS
    | SCRIPT_VERIFY_DERSIG
    | SCRIPT_VERIFY_SIGPUSHONLY
    | SCRIPT_VERIFY_MINIMALDATA
    | SCRIPT_VERIFY_DISCOURAGE_UPGRADABLE_NOPS
    | SCRIPT_VERIFY_CLEANSTACK
    | SCRIPT_VERIFY_CHECKLOCKTIMEVERIFY
    | SCRIPT_VERIFY_CHECKSEQUENCEVERIFY
    | SCRIPT_DISALLOW_SEGWIT_RECOVERY
    | SCRIPT_VERIFY_INPUT_SIGCHECKS;

pub const STANDARD_NOT_MANDATORY_VERIFY_FLAGS: u32 = STANDARD_SCRIPT_VERIFY_FLAGS & !MANDATORY_SCRIPT_VERIFY_FLAGS;

/// The first block of each rule on a Bitcoin Cash network. Bitcoin Cash Node keeps the BIP heights as the first
/// block, and the upgrades (UAHF on) as the block before (`pindexPrev->nHeight >= H`): those are one more here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heights {
    pub p2sh: u32,
    pub dersig: u32,
    pub cltv: u32,
    pub csv: u32,
    /// Aug 2017: FORKID, STRICTENC.
    pub uahf: u32,
    /// Nov 2017: LOW_S, NULLFAIL.
    pub daa: u32,
    /// Nov 2018 (Magnetic Anomaly): SIGPUSHONLY, CLEANSTACK (CHECKDATASIG and CTOR need no flag).
    pub magnetic_anomaly: u32,
    /// Nov 2019 (Graviton): Schnorr multisig, MINIMALDATA.
    pub graviton: u32,
    /// May 2020 (Phonon): SigChecks enforced.
    pub phonon: u32,
    /// May 2023 (Upgrade 9): CashTokens, P2SH32, SIGHASH_UTXOS.
    pub upgrade9: u32,
    /// May 2025 (Upgrade 11): VM limits, big integers.
    pub upgrade11: u32,
    /// May 2026 (Upgrade 12): loops, functions, bitwise, P2S.
    pub upgrade12: u32,
}

/// chainparams.cpp CMainParams.
pub const MAIN: Heights = Heights {
    p2sh: 173_805,
    dersig: 363_725,
    cltv: 388_381,
    csv: 419_328,
    uahf: 478_559,
    daa: 504_032,
    magnetic_anomaly: 556_767,
    graviton: 609_136,
    phonon: 635_259,
    upgrade9: 792_773,
    upgrade11: 898_374,
    upgrade12: 951_145,
};

/// chainparams.cpp CTestNet4Params.
pub const TEST4: Heights = Heights {
    p2sh: 1,
    dersig: 4,
    cltv: 3,
    csv: 5,
    uahf: 7,
    daa: 3_001,
    magnetic_anomaly: 4_001,
    graviton: 5_001,
    phonon: 1,
    upgrade9: 148_044,
    upgrade11: 253_319,
    upgrade12: 305_848,
};

/// chainparams.cpp CChipNetParams (its upgrades six months ahead of the others).
pub const CHIPNET: Heights = Heights { upgrade9: 121_957, upgrade11: 227_229, upgrade12: 279_792, ..TEST4 };

/// The heights of a Bitcoin Cash network, by its v1 key.
pub fn heights(key: &str) -> Option<Heights> {
    match key {
        "bch" => Some(MAIN),
        "bchtest" => Some(TEST4),
        "bchchip" => Some(CHIPNET),
        _ => None,
    }
}

/// GetNextBlockScriptFlags: the flags a block at `height` runs its scripts with.
pub fn block_flags(h: &Heights, height: u32) -> u32 {
    let mut f = SCRIPT_VERIFY_NONE;
    let on = |x: u32| height >= x;
    if on(h.p2sh) {
        f |= SCRIPT_VERIFY_P2SH;
    }
    if on(h.dersig) {
        f |= SCRIPT_VERIFY_DERSIG;
    }
    if on(h.cltv) {
        f |= SCRIPT_VERIFY_CHECKLOCKTIMEVERIFY;
    }
    if on(h.csv) {
        f |= SCRIPT_VERIFY_CHECKSEQUENCEVERIFY;
    }
    if on(h.uahf) {
        f |= SCRIPT_VERIFY_STRICTENC | SCRIPT_ENABLE_SIGHASH_FORKID;
    }
    if on(h.daa) {
        f |= SCRIPT_VERIFY_LOW_S | SCRIPT_VERIFY_NULLFAIL;
    }
    if on(h.magnetic_anomaly) {
        f |= SCRIPT_VERIFY_SIGPUSHONLY | SCRIPT_VERIFY_CLEANSTACK;
    }
    if on(h.graviton) {
        f |= SCRIPT_ENABLE_SCHNORR_MULTISIG | SCRIPT_VERIFY_MINIMALDATA;
    }
    if on(h.phonon) {
        f |= SCRIPT_ENFORCE_SIGCHECKS;
    }
    if on(h.upgrade9) {
        f |= SCRIPT_ENABLE_TOKENS | SCRIPT_ENABLE_P2SH_32;
    }
    if on(h.upgrade11) {
        f |= SCRIPT_ENABLE_MAY2025;
    }
    if on(h.upgrade12) {
        f |= SCRIPT_ENABLE_MAY2026;
    }
    f
}

/// GetMemPoolScriptFlags: the block's flags and the standard ones (and the stricter VM limits once they are on).
pub fn mempool_flags(block: u32) -> u32 {
    let extra = if block & SCRIPT_ENABLE_MAY2025 != 0 { SCRIPT_VM_LIMITS_STANDARD } else { 0 };
    block | STANDARD_SCRIPT_VERIFY_FLAGS | extra
}

/// The most SigChecks in a block whose size limit is `max_block_size` (GetMaxBlockSigChecksCount).
pub fn max_block_sigchecks(max_block_size: u64) -> u64 {
    max_block_size / crate::BLOCK_MAXBYTES_MAXSIGCHECKS_RATIO
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bchvm_flags_by_height() {
        assert_eq!(block_flags(&MAIN, 173_804), 0);
        assert_eq!(block_flags(&MAIN, 173_805), SCRIPT_VERIFY_P2SH);
        let uahf = block_flags(&MAIN, 478_559);
        assert!(uahf & SCRIPT_ENABLE_SIGHASH_FORKID != 0 && uahf & SCRIPT_VERIFY_LOW_S == 0);
        assert_eq!(block_flags(&MAIN, 478_558) & SCRIPT_ENABLE_SIGHASH_FORKID, 0);
        assert_eq!(block_flags(&MAIN, 792_772) & SCRIPT_ENABLE_TOKENS, 0);
        assert_ne!(block_flags(&MAIN, 792_773) & SCRIPT_ENABLE_TOKENS, 0);
        assert_ne!(block_flags(&MAIN, 951_145) & SCRIPT_ENABLE_MAY2026, 0);
        // Testnet4: Phonon from genesis, so SigChecks are enforced from block 1.
        assert_ne!(block_flags(&TEST4, 1) & SCRIPT_ENFORCE_SIGCHECKS, 0);
        assert_eq!(block_flags(&TEST4, 305_847) & SCRIPT_ENABLE_MAY2026, 0);
        assert_ne!(block_flags(&TEST4, 305_848) & SCRIPT_ENABLE_MAY2026, 0);
        // The upgrades' first blocks agree with arcade_chain::bch's.
        for (k, h) in [("bch", MAIN), ("bchtest", TEST4)] {
            let up = arcade_chain::bch::upgrades(k).unwrap();
            assert_eq!((up.ctor, up.tokens, up.may2026), (h.magnetic_anomaly, h.upgrade9, h.upgrade12));
        }
        assert_eq!(max_block_sigchecks(32_000_000), 226_950);
    }
}
