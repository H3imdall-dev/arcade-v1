# Post-quantum hardening: plan

Status: 2026-12-03.
- **Step 1 built**: GitHub PR #449, release signatures with ML-DSA-65 beside ed25519.
- The rest is a plan. Martin said yes to the rundown and to starting step 1.

## The threat

A large enough quantum computer would break every elliptic-curve and class-group system the arcade uses. No such machine exists yet, and estimates run from the 2030s to never. NIST plans to deprecate elliptic-curve cryptography by 2030 and disallow it by 2035.

Hashes and symmetric ciphers stay safe at the sizes used here. Grover's algorithm only halves their strength in theory:
- SHA-256, BLAKE2/3 and scrypt
- ChaCha20-Poly1305 and AES-256-GCM

There are two kinds of risk:

- **Recorded now, read later.** Anything encrypted with X25519 today can be saved and decrypted once such a machine exists. This is the only risk that is live today.
- **Forgery later.** Signatures can't be forged until that day. But any public key already visible becomes stealable then: reused or spent-from addresses, node ids, the release key.

## What the arcade uses (main at e1a28b5)

| Where | Primitive | What a quantum computer would allow | Exposure |
|---|---|---|---|
| Mesh links (arcade-mesh `link.rs`, `udp.rs`) | X25519 key exchange + XChaCha20-Poly1305 | Reading recorded traffic: DMs, service calls, voice | **Live today** (recorded now, read later) |
| WSS/TLS (`transport.rs`, rustls with ring) | Classic TLS key exchange | The same | Live today |
| **Releases** (`arccode.rs`, Strawberry's ed25519 key) | ed25519 | A forged release: every arcade runs the attacker's code | **The worst one**; the public key is already public |
| Mesh identity / node ids (`node.rs`, link auth) | ed25519 | Posing as any arcade | High |
| ARCADE transactions and ledger records (arcade-arc `script.rs`) | secp256k1 pay-to-key-hash (Bitcoin-style) | Spending any coin whose public key is visible (spent from or reused); forging tags, repos and records | High |
| Writer draw (arcade-arc `vrf.rs`) | ECVRF-EDWARDS25519-SHA512-TAI on the ed25519 owner key | Predicting and forging draws, so winning every height | High; **there is no standard post-quantum VRF** |
| Proof of time (chiavdf class groups, Wesolowski) | Class groups of unknown order | Quantum algorithms can compute the group's order, which gives shortcuts and forged proofs | High; **post-quantum VDFs are immature** |
| Site accounts (`sitesign`, `siteid`: X25519 + AES-256-GCM) | X25519 key agreement | Recorded now, read later, for a captured exchange | Medium |
| Dogecoin, Litecoin, Pepecoin, DigiByte wallets | secp256k1 | As ARCADE coins | Not ours to change; the defense is not reusing addresses |

## Steps

### 1. Release signatures: ML-DSA-65 beside ed25519 (BUILT, PR #449)

- **The signature:** a release may carry `pq_sig`, an ML-DSA-65 (FIPS 204) signature over the same message as `sig`, with the context string `"ARCADE code release ML-DSA-65"`. It must check against a pinned key, `RELEASE_PQ_KEYS`: Strawberry's, made 2026-12-03 with `code-publish.py --new-pq-key`.
- **Where the key is:** the seed is kept with the ed25519 release key, and backed up.
- **Why ML-DSA, not SLH-DSA** (the rundown proposed SLH-DSA): `scripts/code-publish.py` signs with Python `cryptography`, which has ML-DSA (through OpenSSL) but not SLH-DSA. ML-DSA is NIST's primary signature standard, and its signatures are smaller (3,309 bytes against about 7,856). Arcades verify with RustCrypto `ml-dsa` 0.1.2, and a unit test checks that a Python/OpenSSL signature verifies in Rust.
- **Stage 1 (now, `REQUIRE_PQ = false`):** a release without `pq_sig` is taken. A `pq_sig` it does carry must check, and ed25519 is always checked first.
- **Stage 2:** set `REQUIRE_PQ = true` once every arcade runs a build that checks `pq_sig`, and releases have been signed both ways for a while. From then on, ed25519 alone installs nothing.
- **Older arcades** drop `pq_sig` when they pass releases on. An arcade that hears such a stripped copy first replaces it with the signed one when that comes, and tells its links again.
- **After merging:** the release script passes `--pq-key`, so every release from then on is signed both ways.

### 2. Mesh links: hybrid key exchange (next; ends "recorded now, read later")

- **The handshake:** X25519 and ML-KEM-768 (FIPS 203) together, with both secrets mixed into the session keys. It's the design Chrome, Cloudflare and Signal use, and it stays at least as strong as today if ML-KEM turns out weak.
- **Rollout:** link protocol version 3. Older arcades keep version 2 until a cutoff release.
- **The crate:** RustCrypto `ml-kem`, pure Rust, so the Windows build needs nothing new.
- **WSS/TLS:** rustls can do the hybrid X25519MLKEM768 exchange with the aws-lc-rs provider (C and assembly, heavier on Windows), or with `rustls-post-quantum`, which is still a pre-release. Decide separately.
- **About 1–2 weeks**, with closed-net tests covering version 2↔3, 3↔3, and downgrade refusal once the cutoff is set.

### 3. Post-quantum ARCADE addresses

- **The address type:** pay to the hash of an ML-DSA-44 key, as a new script type in a rules version. ML-DSA-44 keys are 1,312 bytes and signatures 2,420 bytes, about 10× a secp256k1 input's size and fee.
- **Also needed:** wallet support, and a way to move coins over before stage 2 of the chain's own migration.
- **Until then:** the wallet never reuses an ARCADE address, so public keys stay hidden until spent from.
- **About 2–3 weeks.**

### 4. Mesh identity: hybrid signatures

The node id becomes a hash of both an ed25519 and an ML-DSA key, and the link's auth is signed by both. It builds on step 2's version 3 handshake.

### 5. The draw and the proof of time (design study first)

There is no ready-made replacement for either. These are consensus changes, best settled **before mainnet**.

- **The draw.** No standard post-quantum VRF exists, and ML-DSA can't stand in: a signer can make many valid signatures for the same input and keep the luckiest one. The leading idea is a hash-based design:
  - at registration, each writer commits to the root of a hash tree of per-height secrets;
  - each block reveals that height's secret with its tree path;
  - the result is unique by construction and uses hashes only.
  - Open questions: tree size, refreshing a tree that runs out, and the proof size per block.
- **The proof of time.** Class-group VDFs fall to quantum attacks. The candidate is a sequential hash or field-operation chain proven with a STARK, which uses hashes only. Prover cost, proof size and verification time still need measuring. Keepers (docs/BLOCKGAPS.md) carry over: one calculation still serves every candidate.

## Caveats

- **The pure-Rust crates are young:** `ml-dsa` 0.1.x and `ml-kem` 0.3.x, and their audit history wasn't checked. In the hybrid stages that's acceptable, because ed25519/X25519 still protect if a crate is flawed. Before a post-quantum key carries weight alone (step 1's stage 2, or step 3), prefer an audited implementation such as aws-lc-rs, or get one reviewed.
- **The release key's seed** lives as a plain file like the ed25519 one, and a stolen seed forges releases just the same. A hardware or offline signer for both keys would be the real fix. It's out of scope here.
