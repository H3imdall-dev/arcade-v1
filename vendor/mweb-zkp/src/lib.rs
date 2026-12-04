//! Litecoin MWEB's secp256k1-zkp calls (Bulletproofs, Schnorr signatures, Pedersen commitments, the
//! switch blind), from the C library Litecoin Core 0.21 ships (depend/secp256k1-zkp), made as
//! libmw makes them. See ARCADE.md for where the copy comes from and what was done to it.
//!
//! One context for the process, made on first use: it only reads after that, so the calls are safe
//! from any thread.

use std::os::raw::{c_int, c_uchar};
use std::sync::OnceLock;

/// A Bulletproof as MWEB carries it.
pub const PROOF_LEN: usize = 675;

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}

extern "C" {
    fn mwzkp_create(seed32: *const c_uchar) -> *mut Raw;
    fn mwzkp_commit(z: *const Raw, out33: *mut c_uchar, blind32: *const c_uchar, value: u64) -> c_int;
    fn mwzkp_blind_switch(z: *const Raw, out32: *mut c_uchar, blind32: *const c_uchar, value: u64, j33: *const c_uchar) -> c_int;
    fn mwzkp_bp_prove(
        z: *const Raw,
        proof: *mut c_uchar,
        plen: *mut usize,
        value: u64,
        blind32: *const c_uchar,
        rewind_nonce32: *const c_uchar,
        private_nonce32: *const c_uchar,
        extra: *const c_uchar,
        extra_len: usize,
    ) -> c_int;
    fn mwzkp_bp_verify(z: *const Raw, proof: *const c_uchar, plen: usize, commit33: *const c_uchar, extra: *const c_uchar, extra_len: usize) -> c_int;
    fn mwzkp_schnorr_sign(z: *const Raw, sig64: *mut c_uchar, msg32: *const c_uchar, seckey32: *const c_uchar) -> c_int;
    fn mwzkp_schnorr_verify(z: *const Raw, sig64: *const c_uchar, msg32: *const c_uchar, pub33: *const c_uchar) -> c_int;
}

struct Ctx(*mut Raw);
// The context is only read after it is made (no randomize, no destroy).
unsafe impl Send for Ctx {}
unsafe impl Sync for Ctx {}

fn ctx() -> *const Raw {
    static CTX: OnceLock<Ctx> = OnceLock::new();
    CTX.get_or_init(|| {
        let seed = random32();
        let z = unsafe { mwzkp_create(seed.as_ptr()) };
        assert!(!z.is_null(), "secp256k1-zkp context");
        Ctx(z)
    })
    .0
}

/// 32 bytes from the operating system's random source.
pub fn random32() -> [u8; 32] {
    let mut b = [0u8; 32];
    getrandom::getrandom(&mut b).expect("random bytes");
    b
}

/// A Pedersen commitment `blind·G + value·H` (33 bytes), or None for a blind that is not a key.
pub fn commit(blind: &[u8; 32], value: u64) -> Option<[u8; 33]> {
    let mut out = [0u8; 33];
    (unsafe { mwzkp_commit(ctx(), out.as_mut_ptr(), blind.as_ptr(), value) } == 1).then_some(out)
}

/// libmw's `Pedersen::BlindSwitch`: `blind + SHA-256(commit(blind, value) ‖ blind·J)`, J given compressed.
pub fn blind_switch(blind: &[u8; 32], value: u64, j: &[u8; 33]) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    (unsafe { mwzkp_blind_switch(ctx(), out.as_mut_ptr(), blind.as_ptr(), value, j.as_ptr()) } == 1).then_some(out)
}

/// libmw's `Bulletproofs::Generate`: the range proof of `value` under `blind`, committing to `extra`
/// (an output's serialized message). The nonces are the caller's (libmw draws both at random).
pub fn prove(value: u64, blind: &[u8; 32], rewind_nonce: &[u8; 32], private_nonce: &[u8; 32], extra: &[u8]) -> Option<[u8; PROOF_LEN]> {
    let mut proof = [0u8; PROOF_LEN];
    let mut len = PROOF_LEN;
    let ok = unsafe {
        mwzkp_bp_prove(ctx(), proof.as_mut_ptr(), &mut len, value, blind.as_ptr(), rewind_nonce.as_ptr(), private_nonce.as_ptr(), extra.as_ptr(), extra.len())
    };
    (ok == 1 && len == PROOF_LEN).then_some(proof)
}

/// Whether `proof` proves the commitment's value is in 0..2^64, committing to `extra`.
pub fn verify_proof(proof: &[u8], commitment: &[u8; 33], extra: &[u8]) -> bool {
    unsafe { mwzkp_bp_verify(ctx(), proof.as_ptr(), proof.len(), commitment.as_ptr(), extra.as_ptr(), extra.len()) == 1 }
}

/// libmw's `Schnorr::Sign` of a 32-byte message hash.
pub fn sign(seckey: &[u8; 32], msg: &[u8; 32]) -> Option<[u8; 64]> {
    let mut sig = [0u8; 64];
    (unsafe { mwzkp_schnorr_sign(ctx(), sig.as_mut_ptr(), msg.as_ptr(), seckey.as_ptr()) } == 1).then_some(sig)
}

/// libmw's `Schnorr::Verify`, as Core checks an input, output or kernel signature.
pub fn verify(sig: &[u8; 64], msg: &[u8; 32], pubkey: &[u8; 33]) -> bool {
    unsafe { mwzkp_schnorr_verify(ctx(), sig.as_ptr(), msg.as_ptr(), pubkey.as_ptr()) == 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const J: [u8; 33] = [
        0x02, 0xb8, 0x60, 0xf5, 0x67, 0x95, 0xfc, 0x03, 0xf3, 0xc2, 0x16, 0x85, 0x38, 0x3d, 0x1b, 0x5a, 0x2f, 0x29, 0x54, 0xf4, 0x9b, 0x7e, 0x39, 0x8b,
        0x8d, 0x2a, 0x01, 0x93, 0x93, 0x36, 0x21, 0x15, 0x5f,
    ];

    #[test]
    fn proofs_and_signatures_check() {
        let blind = [7u8; 32];
        let c = commit(&blind, 1_234_567).unwrap();
        assert!(c[0] == 0x08 || c[0] == 0x09);
        let extra = b"an output message";
        let p = prove(1_234_567, &blind, &[1; 32], &[2; 32], extra).unwrap();
        assert!(verify_proof(&p, &c, extra));
        assert!(!verify_proof(&p, &c, b"another message"));
        assert!(!verify_proof(&p, &commit(&blind, 1_234_568).unwrap(), extra));

        let key = [9u8; 32];
        let pk = secp256k1::PublicKey::from_secret_key(secp256k1::SECP256K1, &secp256k1::SecretKey::from_slice(&key).unwrap()).serialize();
        let msg = [3u8; 32];
        let s = sign(&key, &msg).unwrap();
        assert!(verify(&s, &msg, &pk));
        assert!(!verify(&s, &[4u8; 32], &pk));

        let sw = blind_switch(&blind, 5, &J).unwrap();
        assert_ne!(sw, blind);
    }

    #[test]
    fn no_name_of_the_library_is_left_unrenamed() {
        // Checked in the build: csrc/prefix.h renames each identifier of include/; this keeps the list whole.
        let headers = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/depend/secp256k1-zkp/include")).unwrap();
        // Line ends as checked out (CRLF on Windows) don't matter.
        let prefix = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/csrc/prefix.h")).unwrap().replace('\r', "");
        for h in headers {
            let text = std::fs::read_to_string(h.unwrap().path()).unwrap();
            for (i, _) in text.match_indices("secp256k1_") {
                let before = text[..i].chars().last();
                if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    continue;
                }
                let name: String = text[i..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                if name.chars().all(|c| !c.is_ascii_uppercase()) {
                    assert!(prefix.contains(&format!("#define {name} mwzkp_{name}\n")), "{name} not renamed");
                }
            }
        }
    }
}
