/* The few secp256k1-zkp calls Litecoin's libmw makes to build MWEB transactions (Bulletproofs,
 * Schnorr signatures, Pedersen commitments, the switch blind), as Litecoin Core 0.21 makes them
 * (src/libmw/src/crypto/{Bulletproofs,Schnorr,Pedersen}.cpp). The library is compiled here in one
 * unit with every public name renamed (prefix.h), so only these mwzkp_* functions are visible. */
#include "prefix.h"
#include "src/secp256k1.c"

#include <stdlib.h>
#include <string.h>

typedef struct {
    secp256k1_context *ctx;
    secp256k1_bulletproof_generators *gens;
} mwzkp;

/* libmw's scratch space: 256 * 2^20 bytes at most, taken as the proof needs it. */
#define MWZKP_SCRATCH (256u * (1u << 20))

mwzkp *mwzkp_create(const unsigned char *seed32) {
    mwzkp *z = (mwzkp *)malloc(sizeof(mwzkp));
    if (z == NULL) return NULL;
    z->ctx = secp256k1_context_create(SECP256K1_CONTEXT_SIGN | SECP256K1_CONTEXT_VERIFY);
    if (z->ctx == NULL) { free(z); return NULL; }
    if (seed32 != NULL && !secp256k1_context_randomize(z->ctx, seed32)) {
        secp256k1_context_destroy(z->ctx);
        free(z);
        return NULL;
    }
    /* libmw's Context: 256 generators with G as the blinding generator. */
    z->gens = secp256k1_bulletproof_generators_create(z->ctx, &secp256k1_generator_const_g, 256);
    if (z->gens == NULL) { secp256k1_context_destroy(z->ctx); free(z); return NULL; }
    return z;
}

void mwzkp_destroy(mwzkp *z) {
    if (z == NULL) return;
    secp256k1_bulletproof_generators_destroy(z->ctx, z->gens);
    secp256k1_context_destroy(z->ctx);
    free(z);
}

/* Commitment::Blinded: blind*G + value*H, serialized (33 bytes). */
int mwzkp_commit(const mwzkp *z, unsigned char *out33, const unsigned char *blind32, uint64_t value) {
    secp256k1_pedersen_commitment c;
    if (!secp256k1_pedersen_commit(z->ctx, &c, blind32, value, &secp256k1_generator_const_h, &secp256k1_generator_const_g)) return 0;
    return secp256k1_pedersen_commitment_serialize(z->ctx, out33, &c);
}

/* Pedersen::BlindSwitch with J given compressed (33 bytes). */
int mwzkp_blind_switch(const mwzkp *z, unsigned char *out32, const unsigned char *blind32, uint64_t value, const unsigned char *j33) {
    secp256k1_pubkey j;
    if (!secp256k1_ec_pubkey_parse(z->ctx, &j, j33, 33)) return 0;
    return secp256k1_blind_switch(z->ctx, out32, blind32, value, &secp256k1_generator_const_h, &secp256k1_generator_const_g, &j);
}

/* Bulletproofs::Generate: a 64-bit range proof of one value, the output message as extra data and
 * an all-zero 20-byte proof message. proof holds at least 675 bytes; *plen is set to its length. */
int mwzkp_bp_prove(const mwzkp *z, unsigned char *proof, size_t *plen, uint64_t value, const unsigned char *blind32,
                   const unsigned char *rewind_nonce32, const unsigned char *private_nonce32,
                   const unsigned char *extra, size_t extra_len) {
    unsigned char message[20];
    const unsigned char *blinds[1];
    secp256k1_scratch_space *scratch;
    int ok;
    memset(message, 0, sizeof(message));
    blinds[0] = blind32;
    scratch = secp256k1_scratch_space_create(z->ctx, MWZKP_SCRATCH);
    if (scratch == NULL) return 0;
    ok = secp256k1_bulletproof_rangeproof_prove(z->ctx, scratch, z->gens, proof, plen, NULL, NULL, NULL, &value, NULL,
                                                blinds, NULL, 1, &secp256k1_generator_const_h, 64, rewind_nonce32,
                                                private_nonce32, extra_len ? extra : NULL, extra_len, message);
    secp256k1_scratch_space_destroy(scratch);
    return ok;
}

/* Bulletproofs::BatchVerify for one proof. */
int mwzkp_bp_verify(const mwzkp *z, const unsigned char *proof, size_t plen, const unsigned char *commit33,
                    const unsigned char *extra, size_t extra_len) {
    secp256k1_pedersen_commitment c;
    secp256k1_scratch_space *scratch;
    int ok;
    if (!secp256k1_pedersen_commitment_parse(z->ctx, &c, commit33)) return 0;
    scratch = secp256k1_scratch_space_create(z->ctx, MWZKP_SCRATCH);
    if (scratch == NULL) return 0;
    ok = secp256k1_bulletproof_rangeproof_verify(z->ctx, scratch, z->gens, proof, plen, NULL, &c, 1, 64,
                                                 &secp256k1_generator_const_h, extra_len ? extra : NULL, extra_len);
    secp256k1_scratch_space_destroy(scratch);
    return ok;
}

/* Schnorr::Sign: 64 bytes. */
int mwzkp_schnorr_sign(const mwzkp *z, unsigned char *sig64, const unsigned char *msg32, const unsigned char *seckey32) {
    secp256k1_schnorrsig sig;
    if (!secp256k1_schnorrsig_sign(z->ctx, &sig, NULL, msg32, seckey32, NULL, NULL)) return 0;
    return secp256k1_schnorrsig_serialize(z->ctx, sig64, &sig);
}

/* Schnorr::Verify: as Core checks one signature. */
int mwzkp_schnorr_verify(const mwzkp *z, const unsigned char *sig64, const unsigned char *msg32, const unsigned char *pub33) {
    secp256k1_pubkey pk;
    if (!secp256k1_ec_pubkey_parse(z->ctx, &pk, pub33, 33)) return 0;
    return secp256k1_aggsig_verify_single(z->ctx, sig64, msg32, NULL, &pk, &pk, NULL, 0);
}
