# Litecoin MWEB in ARCADE

MWEB (MimbleWimble Extension Blocks, Litecoin LIP-0002/0003/0004) has been active on Litecoin
mainnet since block 2,265,984 and on testnet4 since 2,215,584. Every MWEB-era Litecoin block
ends with a HogEx ("integration") transaction and carries an extension block after its
transactions. Junkcoin (AUXPOW_MWEB format) uses the same layout.

## What the node does (all arcades, whatever the switch says)

| Part | Where | State |
|---|---|---|
| Ask peers for blocks with the extension block (`MSG_MWEB_FLAG`) | `arcade-chain/src/format.rs` | before this branch |
| Read the HogEx flag (tx flag 0x08, empty MWEB part) | `arcade-chain/src/tx.rs` | before this branch |
| Keep the extension bytes with the block, byte for byte | `Block::extra` | before this branch |
| Peg-out maturity (6 blocks) | `arcade-chaindb/src/db.rs`, `rules.rs` | before this branch |
| **Read the extension block** (header, inputs, outputs, kernels; ids by BLAKE3) | `arcade-chain/src/mweb.rs` | **this branch** |
| **Tie it to the block**: HogEx last and only there, HogAddr (witness v8) = BLAKE3 of the MWEB header, HogEx inputs = the block's peg-in outputs (witness v9) in order, kernel peg-ins and peg-outs match those outputs and the HogEx outputs | `mweb::check_block`, run by `check_block_body` on every MWEB chain | **this branch**; a failure is a damaged copy (another peer's copy may be fine), as Core marks most of these "mutated" |
| **HogEx amounts**: MWEB header height, input 0 spends the HogEx before, HogEx fee = MWEB fees, HogAddr value = pool before + supply change | `mweb::check_hogex_amounts`, in `rules::check_info` | **this branch**; runs with Litecoin's other value rules (the replay; not at connect until Litecoin's rules are `enforced`) |
| **Kernel root**: the kernels are the ones the MWEB header names (an MMR over the block's own kernels) | `mweb::check_kernel_root`, in `check_block` | **2026-11-29**; a context-free check like the ones above |
| **Output and leafset roots**: every MWEB output ever made in order (output MMR), and which are unspent (leafset), as each header commits to them | `mweb::Roots::apply`, run by `arcade_chaindb::mwebpass` over the stored chain from MWEB's first block (the arcade's "mweb roots" thread, row "MWEB roots" in chain status) | **2026-11-29**; follows reorgs with undo rows; a block that doesn't match stops the pass under it, with the reason |

Not checked (needs secp256k1-zkp): range proofs, owner and kernel signatures, the kernel sum
(excess balance) and the stealth offset. A body that matches its header's three roots is the one the
header names, and the header is the one the proof of work names (through the HogEx), so those are
the miners' and the network's checks, much as Core trusts scripts under its assume-valid block.

The roots (libmw `mmr::`, `CoinsViewCache::ApplyBlock`): leaf hash = BLAKE3(position u64 LE, the
leaf as a byte vector with its compact size); parent = BLAKE3(position, left, right); the root bags
the peaks right to left with the node count as the position. Kernel leaves are the kernels' bytes;
output leaves are the output ids (BLAKE3 of commitment, sender key, receiver key, BLAKE3(message),
BLAKE3(range proof), signature: the id an input names); the leafset root is BLAKE3 of the leafset
bits, most significant first. Checked on real blocks with `examples/mwebroots.rs`: every Litecoin
testnet4 MWEB block, 2,215,584 to 5,060,951 (2,845,368 blocks, 7,860 outputs), 0 failures;
Litecoin mainnet block 2,844,114's kernel root in the unit tests.
Before this branch a peer could hand us cut or made-up extension bytes and we would store and
serve them to other peers (Litecoin Core bans a peer that serves a mutated block); now such a
copy fails its checks and is fetched again elsewhere.

Tested on real blocks with `examples/mwebscan.rs`: mainnet activation (2,265,980-2,266,280),
the 601 blocks to the tip (3,218,956) and 300 random blocks in between: 0 failures, every HogEx
amount checked on the contiguous ranges (pool at the tip 512,572.75 LTC). Testnet4: every block
from 2,215,500 to 5,050,468 (2,834,885 with an MWEB block, all amount-checked): 0 failures. Unit tests use mainnet block 2,844,114 (one kernel with a peg-in and a peg-out)
and damage it in each way the checks must catch.

## Init installs (docs/INITSYNC.md)

Since 2026-11-29 ltc, ltctest and jkc take init installs (checkpoints 3,200,000, 5,000,000 and
1,220,000). The stored-block checks tie every extension block to its header and its kernels to the
kernel root; `rules::replay` (the init build's step 3) checks the HogEx amounts; the roots pass
checks every MWEB block's outputs and unspent set against its header from MWEB's first block (the
same pass checks a chain synced block by block, or synced before it existed). Until it reaches the
tip, the install's "MWEB roots" row is under 100 %.

## The operator switch (`mweb.status`, `mweb.set`)

Off by default. Turning it on needs `accept: <notice version>`: the Options tab shows the notice
and asks the operator to accept it first. The notice says MWEB is a privacy feature, rules differ
by country, the operator is responsible, and the developers give no legal advice and no warranty.
A new notice version turns the switch off until it is accepted again. While on, Options shows
the MWEB pool of each installed Litecoin chain. Wallet code must call `mwebsvc::is_on()` before
it offers any MWEB feature.

## Wallet: view only (steps 1 and 2 built; 3 and 4 not)

Behind the switch above. Every UI change ships to both the desktop app and the browser `/ui/`
(one dist, built by build-all.sh): Wallet → **MWEB**, a tab shown on Litecoin chains.

1. **Keys and addresses** (`arcade_wallet::mweb`). The scan secret `a` and spend key `B` come from
   the account's 12 words at **`m/1000'/0'` (scan) and `m/1000'/1'` (spend)**, the layout of the
   wallets that derive MWEB keys from BIP39 words (Cake Wallet, mwebd), so the same words show
   the same MWEB addresses and coins there. Litecoin Core's own path (`m/0'/100'/0'` and `/1'`)
   belongs to a legacy wallet's HD seed, not to BIP39 words; `Keychain::from_core_seed` keeps it
   for Core's test vectors. Subaddress `i` is libmw's: `m_i = H('A', LE32(i) ‖ a)`,
   `B_i = B + m_i·G`, `A_i = a·B_i`; index 0 is change, 1 peg-in, receive addresses from 2.
   An address is classic bech32 (not bech32m) of version 0 and `A_i ‖ B_i`: `ltcmweb1…`
   (121 characters) on mainnet, `tmweb1…` on testnet and regtest.
2. **Receiving** (`arcaded/src/mwebwallet.rs`, thread "mweb wallet"). libmw's
   `Keychain::RewindOutput` on every extension-block output with standard fields: `S = a·Ke`,
   the view tag, `t`, `B_i = H('O', t)⁻¹·Ko` looked up among the first 1,002 subaddresses, the
   value and nonce unmasked, then both of Core's integrity checks: the switch commitment re-made
   (`x' = x + SHA-256(commit(x, v) ‖ x·J)`, generators H and J hard-coded, the 0x08/0x09
   quadratic-residue byte) must equal the output's, and `H('S', A_i ‖ B_i ‖ v ‖ n)·B_i` must equal
   `Ke`. A coin is spent when a later block's input names its output id. The scan walks each kept
   Litecoin chain from MWEB's first block, then each new block; a reorganization takes it back.
   Kept per account and chain (META `mweb_wallet/<key id>/<chain>`): each coin's output id,
   value, subaddress and heights. The keys are derived from the words at each pass and never stored.
   Commands: `mweb.wallet` (address, balance, coins, scan progress), `mweb.address` (another
   subaddress), `mweb.rescan`. Not shown yet: MWEB coins still in the mempool.

   Tests: Core's StealthAddresses vectors (keys and the addresses at 0, 1, 2); outputs made by
   libmw's send formulas (ours, another wallet's, past the lookahead, a wrong value, bad points);
   and outputs Litecoin Core 0.21.5.8 made itself on regtest: its wallet sent 1.23456789 and
   0.5 LTC to two `tmweb1` addresses of a test phrase; `examples/mweb_rewind.rs` found both at
   the right subaddresses with the right values, its output ids equal Core's, and another phrase
   finds neither.

### Not built: sending (steps 3 and 4)

3. **Peg-in** (canonical LTC into MWEB): a transaction with a witness v9 output naming the
   kernel id, plus the MWEB part (an output to ourselves, a kernel with the peg-in amount and
   the stealth excess). Needs Pedersen commitments, a Bulletproof range proof (675 bytes,
   secp256k1-zkp's bulletproof), Schnorr kernel and owner signatures, and the relay of a
   transaction with an MWEB part (today `Tx::decode_with` refuses one: it must learn to carry
   the MWEB part for the mempool and relay).
4. **MWEB to MWEB sends and peg-outs** (kernel with peg-out coins; the coins mature 6 blocks
   after the HogEx pays them). The spend key of coin i is `(b + m_i)·H('O', t)`.

Options for steps 3-4: bind secp256k1-zkp (the Grin/Litecoin C library; `cc` build, like
`bitcoinconsensus` in `vendor/`), or let an operator's own Litecoin Core 0.21.2+ wallet hold the
MWEB coins (the arcade only shows and asks). Steps 3-4 move money and need an outside review
before release.
