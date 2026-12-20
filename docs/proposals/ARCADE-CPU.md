# Lighter ARCADE chain CPU (proposal)


## Description
tbuuol raised that the ARCADE chain keeps an arcade's processor busy all the time, even after its data is sealed, and asked whether unsealing to share pieces between arcades is the cause. We measured where the CPU actually goes. **Sealing and unsealing are not the constant cost. The block-writing race (proof of time) is.** This proposal lists ways to cut that cost without weakening what sealing and the draw protect.

This is a proposal for discussion. Each part can land as its own PR, and the first three are independent.

## What we measured
An 8-core arcade running v0.1.233 that keeps about a dozen chains, with Earn ARCADE on for most of them. CPU per thread over two minutes, read from `/proc/<pid>/task/*/stat`:

| Thread | CPU |
|---|---|
| `arc proof of time` (2 threads) | **200%: two full cores** |
| `arc catalog` | 5.5% |
| `arc writer` | 2.2% |
| `arc blob pruner` | 0.7% |
| `arc serving` (includes unsealing for peers) | **0.3%** |
| `arc sealing` | short bursts, at the lowest priority |

The same arcade logged 11 "stopped a proof of time for a block whose tip moved on" in one hour: it races a proof for nearly every height and nearly always loses.

The design's own figures agree (ARCADECHAIN.md §3.4):
- **Sealing**: 1.03 core-hours per GiB, **once** per segment.
- **Unsealing**: one squaring per 127-byte leaf, 11.6 s per GiB on one core. Reading a 1 MiB block takes about 11 ms.
- **Audits**: each sealed GiB is read once every 2 days on average, 10–15 s per GiB.
- **Proof of time**: up to `PROOF_THREADS` = 2 (1 on the Low CPU level), for every height, at normal priority while the proof is for the tip (arcsvc.rs, after the testnet stall at block 1,061). The draw seed adds one proof per epoch, about 40 minutes of a fast core at the lowest priority.

### How sharing works today
Sealed copies are never sent between arcades: a copy sealed under one key is useless under another. A peer that asks for blocks gets **plain** blocks, unsealed from this arcade's `sealed.bin` leaf by leaf (`arcseal::sealed_unit`). The receiving arcade then seals its own copy with its own key. So sharing costs the sender very little, and the receiver pays the one-time sealing.

## Proposed changes

### 1. Don't race draws that can't win (the biggest saving)
- Today a draw that can't be the height's best (ARCADECHAIN.md §14.23: score at least 3× the best expected from the whole network's weight) still runs its own proof at normal priority while it is for the tip.
- Proposal: such a draw starts its proof only when the height has gone **longer than `k` × 150 s without a block** (for example `k` = 3). Before that, it waits.
- This keeps the reason for the change after block 1,061: if every likely writer is away, the unlikely ones still write, just later. Difficulty retargets per epoch as it does now.
- What it costs: an unlikely draw almost never wins while a likely one is online, so the expected loss is a small part of the 1 ARCADE writer's share. No storage pay is lost.
- Test: a local three-arcade net where the likely writer is stopped. The chain must keep moving after `k` × 150 s, and an arcade with only unlikely draws must use near-zero CPU while the likely writer is up.

### 2. Lean on time keepers for likely draws
- One calculation per height already serves every candidate (§6.2, §14.23). Today a likely writer announces its `cand` **and** runs its own proof.
- Proposal: when a keeper has answered on this arcade's links within the last few heights, a likely writer announces and waits for the keeper's `tp`. It starts its own proof only if no `tp` arrives within a grace time (for example 60 s past its expected count).
- This needs §13 question 3 (keepers aren't paid) settled, or at least enough keepers running. A small share for keepers could come from the writer's 1 ARCADE.
- Test: the existing keeper net (`ARCADE_ARC_TEST_NO_OWN_PROOF`), plus a case where the keeper goes away mid-height.

### 3. "Earn storage pay, don't write blocks" option
*Built (2026-12-19, team/arc-write): `arc.race`, Options → Mine; off by default at the low CPU level, on at balanced and full (Martin); a time keeper's proof still writes its block; docs/EARN.md "Racing for blocks".*
- Storage pay (49 of each block's 50, plus fees) comes from passing audits (§7). Writing only earns the writer's 1 ARCADE.
- Proposal: an operator switch next to Earn ARCADE: **Write ARCADE blocks** (on by default for Full, off for Low). With it off, the arcade keeps its replicas, passes audits and gets paid, but runs no proofs of time and announces no draws.
- Its weight still counts in the network total, so the best score among the arcades that do write is a little worse and blocks come a little later until the next retarget brings them back to 150 s. Only the writer's share goes to others.
- Guard: if a node sees no block for a long time (for example 10 × 150 s), it may write anyway, so a network of mostly-off arcades can't stall.

### 4. A CPU budget the operator can see
- `arc.status` reports CPU per ARCADE job (proof of time, draw seed, sealing, audits, serving), so operators and reviewers see the same numbers as above without reading `/proc`.
- The CPU level setting (Low / Balanced / Full) also caps sealing threads, not just proof threads: for example Low = 1 sealing thread, Balanced = half the cores.
- Optional: a sealing window (for example 00:00–07:00) for machines that are used in the daytime.

### 5. Pace a new arcade's first sealing
- A new arcade with 500 GB to seal needs about 500 core-hours. Today the backlog seals on every core, at the lowest priority.
- Proposal: a daily sealing budget (GB per day, from the CPU level), so a small machine reaches full weight over days instead of keeping all cores busy until done. Its weight, and so its pay, grows as segments finish, as now.

### 6. A small cache of served blocks (tbuuol's idea, measured as low priority)
- Keeping unsealed pieces open on disk for a while would add a second plain copy, which §3 rules out, and it would save very little: serving measured 0.3% of a core.
- A small in-memory cache (for example 256 MB, least recently used) of plain blocks recently sent to peers is harmless and can help when many arcades install the same chain at once. Worth adding only if per-job CPU figures (part 4) show serving matters on some arcades.

## What doesn't change
- Sealing, its key-bound copies, audits and the pay rules (§3–§5, §7).
- The draw, scores, the proof of time's steps and difficulty (§6, §14.4). Parts 1–3 change only **when an arcade bothers to run a proof**, never what makes a block valid, so they need no rules version.

## Questions
1. Is `k` × 150 s (part 1) acceptable as the wait before unlikely writers step in, and what `k`?
2. Should keepers get a share (part 2), and from where?
3. Should "Write ARCADE blocks" (part 3) be off by default on Low machines?
