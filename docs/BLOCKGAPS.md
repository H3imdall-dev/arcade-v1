# Long gaps between ARCADE testnet blocks: plan

Status: 2026-12-03, **A and E built** in GitHub PR #448 (branch claude/block-gaps, on v0.1.201's main). B, C and D not started. Owner: the Arcade v1 session (GX10). Coordinated with the Inference labs session (Kikos), which has nothing in these files; see "Coordination" below.

## What we see

Over blocks 9160–10160 (1,000 blocks):

- The average gap is **150 s**, which is the target (`BLOCK_SECONDS`). The median is 107 s.
- **28 gaps are over 10 min and 16 are over 15 min.** If gaps followed the exponential spread a fair draw gives, we would expect about 18 and 2.5.
- The worst gaps:
  - 10158: 31 min
  - 9638: 27 min
  - 9714: 21 min
  - 9979: 19 min
  - 9432: 19 min
- The chain never stopped. The tail is just too long: a person waiting on a send sees "nothing is happening" for a quarter of an hour.

## Why

1. **On unlucky heights the keepers sit idle.** A writer announces its draw (`cand`) only when `arckeep::plausible` holds, meaning its score is under 3 times the best expected from the whole network's weight. Keepers also take only such draws. About 1 height in 20 has no plausible draw at all. On those heights every writer proves alone, at its own speed, and the gap is set by whichever writer's own steps/speed is lowest.
   - Block 10158: the best draw needed 148M steps. The GX10's own draw needed 706M.
   - Block 10159: 260M steps; the GX10 wrote it alone after 16 min.
   - A keeper running at ~277k steps/s would have made 10158 in about 9 min.
2. **Slow provers.** @darrellfiori (30% of the draw weight) proves at about **75–85k steps/s** on Windows. Keeper-made proofs and the GX10 run at about 277k. Four of the five most delayed blocks are his. Tracked in GitHub issue #443 (Darrell tests natively on Windows against WSL/Linux; the Windows build links MPIR and may lack chiavdf's fast x86-64 path).
3. **Only one keeper.** Only the GX10 runs `arc.keeper`, so every keeper-served block depends on it being up and idle.
4. **Difficulty went up** about 19% at blocks 10000 and 10100, because the epochs before ran fast (121–127 s). This is working as designed, and it makes the slow tail worse.

## What changes (no consensus change)

A keeper's proof is checked like any other proof, so none of this touches the chain's rules. No rules version and no fork are needed; arcades that don't update just don't take part.

### A. Late candidates: keepers serve the unlucky heights too

- Each writer remembers when its tip arrived. If **no `cand` for that tip has been seen within `LATE_CAND_SECS` (90 s)** of the tip's time (taken as the later of the block's own time and when it arrived here), the writer announces its draw anyway, when its score is under `LATE_FACTOR` (12) times the expected best.
- Keepers take a late `cand` under the same rule, using their own clock against the tip's time with 30 s of slack.
- The existing limits stay: `MAX_CANDS` (64) per tip, each frame passed on once, and the lowest count proven first. The cost is bounded, because a keeper proves only up to the lowest candidate it has and then on to the next.
- Writers keep running their own proof as now, and write with whichever proof is ready first.

### B. Keepers start at once, before any candidate arrives

The challenge is the same for every candidate (the block before), so a keeper doesn't need to know the counts to start:

- On every new tip, the keeper runs the VDF from the start and saves checkpoints at fixed counts: 8M, 16M, 32M, 64M, 128M, 256M, 512M (7 runs, under `MAX_POT_RUNS` = 8).
- When a candidate with count S arrives, the keeper takes the highest checkpoint at or below S and starts one more run from there to S, on a second thread. The proof is the checkpoints' runs plus that run, joined with `time::join` as now.
- A late candidate is then served about S/2 ÷ speed after it is announced at most, instead of S ÷ speed.
- **Checkpoint:** a proof cut this way verifies with `verify_pot` under the current rules, since the runs are ≤ 8 and each starts where the last ended. The existing keeper tests cover joins; add one with checkpoint cuts.
- Cost: one core per keeper all the time, which a keeper already gives today while it has candidates, plus a second core for a few minutes per late candidate.

### C. More keepers

- Turn `arc.keeper` on wherever a fast core is idle. The candidates:
  - **@testwallet** (i7-11700F)
  - **@the_wizard** (Ryzen 9 5950X)
- The GX10 stays on.
- Keepers aren't paid (ARCADECHAIN §14 decision 3), so this means asking the operators. It's cheap for them: one core.

### D. Prover speed on Windows (issue #443, Darrell)

Darrell measures and fixes the Windows build, then sends a PR. The fix must keep proofs identical across platforms, checked both ways: a proof made on Windows verifies on Linux, and a proof made on Linux verifies on Windows.

### E. Seeing it

- `arc.status` gets a `gaps` section:
  - for the last 200 blocks: the median gap, the 95th and 99th percentiles, and the count over 10 min
  - per writer: blocks, how many were made with a keeper's proof, and its own proof speed (steps per second of its last own proofs, measured here when it runs, announced in its `cand`)
  - the keepers heard from in the last hour
- The Explorer app can show the gap chart from that section.

## Tests

- **Unit tests:**
  - a late cand is accepted only after `LATE_CAND_SECS`, and only under `LATE_FACTOR`
  - plausible cands are still taken at once
  - checkpoint selection
  - join plus verify of a proof cut at checkpoints
- **Closed-net test** (`tests/regtest/keepnet.py`, new): three arcades on `--arc-local` with `"time": "vdf"`.
  - A writer with `ARCADE_ARC_TEST_NO_OWN_PROOF` and a forced unlucky draw (test hook) must get a keeper's proof and write within 90 s + S/2 ÷ speed.
  - Without A and B (the env switches off), the same height must wait for the writer's own proof. This shows what the change is for.
- **Live:** after release, compare `gaps` over 1,000 blocks with the numbers above.
  - Goal: no gap over 12 min where a keeper is up.
  - Fewer than 5 gaps per 1,000 over 10 min.

## Order and release

1. A and E, as one PR. They are small, they lift most of the tail, and no one needs to change anything to benefit.
   **Built: PR #448.** Martin said yes to the defaults (90 s, 12×). One change from the plan: only *likely* draws count as heard, so a writer's late announcement doesn't silence the others' and the keeper still gets the lowest.
   - The writers' prover speed is measured here and shown in `arc.keeper` `speed`, but not announced in `cand` yet.
   - Closed-net test `tests/regtest/keepgaps.py` passes: one fast keeper and two writers proving 4× slower, every height unlucky. The keeper made 4 proofs, and the slow writers wrote 4 blocks with them. With the switch off, nothing changes from before.
2. B, as a second PR, after A has run for a day.
3. C, by asking the operators. That can start now and needs no code.
4. D, on Darrell's own schedule (#443).

Each PR goes through GitHub CI (Windows checks green before merging), then a network release signed with the release key. Martin signs the release himself (`~/arcade-release.sh vX`).

## Coordination

- **Inference labs session (Kikos)** answered on 2026-12-03:
  1. **No collision.** It isn't touching arckeep.rs, arcsvc.rs or the "ac" frames. Its work since v0.1.199 is v0.1.200 (dial-back, LAN retry, network release d4cb1091) and v0.1.201 (PR #447: a second "bulk" service lane). Both touch svclane/svcmesh/meshsvc/udpsvc/shares/meshview, not this plan's files. Build A, B and E on top of v0.1.201's main (1a9e718). It parked an idea, moving "ac" chain data onto the bulk lane, and offers it to us. It isn't part of this plan.
  2. **Kikos run arcaded defaults:** they write blocks as any arcade does and run no keeper, so A and B help them without any Kiko OS change. The Kiko VPS has no spare core (load 7.7–8.5 on 6 vCPU: models, arcaded and the streamer), so it is **not** a keeper candidate for C. Kiko OS ships arcade v0.1.199 and will move to 200/201.
  3. **Kiko OS releases are the Inference labs session's.** Public is v0.1.141. The old @strawberry/arcade-os-kiko-beta items #5–#18 are superseded: #10–#16, #18 and #17 were released in v0.1.85/v0.1.87, and #5 and #7 are already in. They will be closed with that note.
  4. **The `kiko-plan` reposts are a bug**, to be fixed in the next Kiko build. The version line counts as a change, and a failed install attempt forgets the last post.
- **Network releases:** Martin signs them himself (`~/arcade-release.sh vX`), because `code-publish.py` needs `--allow-leaks`. v0.1.201 isn't network-published yet. The PRs here would follow it.
- **Darrell:** #443, and his open PR #438 (sealed segments store subtree roots). #438 touches sealing, not proofs, so it doesn't conflict, but it has no copy on @strawberry/arcade-v1 yet.
- **sadfrogltc:** ten open PRs (#430–#444) on install, MWEB and reads. None of them touch the keeper.

## Open questions for Martin

- **`LATE_CAND_SECS` 90 and `LATE_FACTOR` 12.** Lower values mean shorter gaps but more keeper work on hopeless draws. These are proposed defaults.
- **Should B's always-on core be optional per keeper?** Proposed: on by default for keepers, with an `arc.keeper {eager: false}` switch to turn it off.
