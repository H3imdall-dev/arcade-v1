# mweb-zkp

The C library Litecoin Core 0.21 builds MWEB with (`src/secp256k1-zkp` of litecoin-project/litecoin,
master at 9fe73a4), for building MWEB transactions the way libmw does: Bulletproof range proofs,
Schnorr signatures, Pedersen commitments and the switch blind. MIT, see `depend/secp256k1-zkp/COPYING`.

What was done to the copy:

- Only `include/`, `src/` (no tests, benchmarks, Java or `gen_context.c`) and `COPYING` were kept. No
  source file was changed.
- `csrc/prefix.h` renames every `secp256k1_*` identifier in `include/` (and the five functions and
  `CURVE_B` that `src/` defines without `static`, found with `nm` on the built library) to `mwzkp_*`, and
  `csrc/mwzkp.c` compiles the library in that one unit. The arcade already links Bitcoin's
  libsecp256k1 (bitcoinconsensus) under the plain names; this copy differs (aggsig, schnorrsig,
  commitment), so the two must not share names. A test checks that the list covers every name in
  `include/`.
- `csrc/mwzkp.c` adds the `mwzkp_*` calls, each made as libmw's `Bulletproofs.cpp`, `Schnorr.cpp`
  and `Pedersen.cpp` make them (256 generators with G, 64-bit proofs, value generator H, an empty
  20-byte proof message, Core's single-signature check).

To refresh the copy: replace `depend/secp256k1-zkp/{include,src,COPYING}` with Litecoin's, delete the
same files again and remake `csrc/prefix.h` from the identifiers in `include/`.
