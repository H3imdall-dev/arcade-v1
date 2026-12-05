# Blob space: what a block takes, and what happens when more is asked for

Martin 2026-12-04: "tx are not being included in the blocks", then "at this rate the congestion is going to stall
the chain and it will never work at mass". Plan only, except step 1, which is built. Steps 3 and 4 change the
rules and wait for his decision.

## What happened (ARCADE testnet, 2026-12-04, blocks 11,390 to 11,410)

- @darrellfiori pushed a repository to Arcade Git: about 60 MB of git packs, about 3 MB each, 21 transactions paying
  246 ARCADE in fees.
- A block takes at most 4 MB of new blobs (`blob::MAX_BLOB_BYTES`, by the records' declared lengths, rules version 6:
  FOGSTORE.md). One 3 MB pack fits, a second doesn't, so each block carried the coinbase, one pack and now and then a
  small transaction. 40 transactions waited; 66 MB of blobs in 49 pieces.
- @strawberry's release push (a 2 MB pack, then the push record, then 13 merge and close records) waited behind
  them. The records carry no blob. They waited because each spent the change of the one before, back to the pack.
- Every arcade's pool holds at most 64 MB of waiting blobs. It was full, so new blobs were refused ("no room for
  more waiting blobs") at every arcade, for everyone.

Blocks kept coming (median gap 95 s over the last 200, the longest 986 s). Plain transactions were never short of
room: a block has 1 MB for them beside the blob budget.

## How the limits relate

| Space in a block | Limit | What it bounds |
|---|---|---|
| Transactions | 1 MB (`MAX_TX_BYTES`) | payments, records, the blob *records* (about 110 bytes each) |
| New blobs | 4 MB by declared length | how much storage one block commits the network to |
| Storage items | 4 MB | registrations, audits, verdicts |

Since rules version 5 a block is valid without its blobs' bytes, so the blob limit is not about block size or relay.
It bounds growth: at the median gap, 4 MB a block is about 150 MB an hour, 3.6 GB a day, for the whole network, and
each Permanent blob must be kept by at least 3 arcades.

The limit is right to exist. What is missing is everything around it: when more is asked for than fits, the only
answer today is a queue ordered by fee per byte, a pool that fills, and refusals.

## Step 1 (built, no rule change): records don't wait behind the sender's own blobs

Branch `claude/records-clear-coins` (commit bf8246e, on v0.1.203).

- Records were built from confirmed coins plus all waiting change, and the builders pick the largest coin. After a
  blob, the largest coin is usually that blob's change, so the next record chained behind the blob.
- Now `arcledger::send_on`, `send_paying` and `pay_with_memo` (every `arcd` record: repository pushes, merges,
  comments, tags, profiles; tips; memo payments) try confirmed coins first, then those plus waiting change nothing
  holds back, and the change behind a blob only when nothing else pays.
- "Behind a blob": the transaction brings a blob the chain doesn't hold, or spends from one that does, however far
  back in the pool (`arcsvc::waiting_outputs_by_blob`).
- Tests: the split of the pool's change; the order the lots are tried in.

What it doesn't fix: a wallet whose only coin went into a blob has nothing else to spend. Left for step 2.
Not changed yet: wallet sends (`walletsvc`, `coinsend`) and messages (`msgsvc`), which build their coin lists
themselves; the same lots would apply.

## Step 2 (no rule change): fair turns, and a coin kept for records

What a writer puts in its block and what a pool keeps are each arcade's own choice, so none of this needs a rules
version.

1. **Turns between senders for the blob budget. BUILT (v0.1.204, commit dd24f32):** `Pool::pick_fair`; the sender that
   got least blob space in the 20 blocks before goes first. It was more urgent than first rated: the uploader kept
   sending, so the backlog never drained and another sender's pack was passed every block for hours. The original note:
    `Pool::pick_with` fills the 4 MB by fee per byte alone, so one
   uploader paying a little more takes every block until done. Proposed: among transactions that bring new blobs,
   take the best of each sender in turn (sender: the first input's key), then go round again while room is left.
   Fee per byte still orders one sender's own, and still decides between senders when only one can fit.
2. **A share of the pool per sender.** Of the 64 MB of waiting blobs, no sender holds more than a part (proposed: a
   quarter) while others are waiting to get in. A large upload then meters itself (the publisher already resends
   parts over successive blocks: `largeblob.rs`) instead of locking everyone out.
3. **Publishers pace themselves.** `git-publish.py` and the app publisher send the next pack when the one before is
   in a block, not all at once, and say how many blocks the upload will take before starting.
4. **A coin kept for records.** A wallet with one confirmed coin splits it first (a plain transaction, in the next
   block) and publishes the blob from one part, so the other stays free for records. Two change outputs on the blob
   transaction wouldn't help: both wait behind the blob. Small; needs a rule for when to bother.

## Step 3 (rules change): a blob price that moves with demand

A limit without a price is a queue. Proposed, as Ethereum prices its blob space (EIP-4844) and in the same shape:

- A **target** of new blob bytes per block below the limit (proposed: half of it).
- A **multiplier** on the blob fee, kept by the chain: it rises when blocks are over the target and falls when
  under, by at most a fixed share per block (proposed: 12.5%), never below 1. At 1 the fees are today's
  (`BLOB_FEE_PER_KB` and the class rates).
- A blob transaction states the most it will pay; it is taken once the multiplier is at or below that.

Effect: a burst raises the price within a few blocks, uploads that can wait do, urgent ones pay, and the price falls
back when the burst is over. Nobody is refused; the pool no longer has to be the brake.

To decide: where the extra goes (the pot, as fees do now, or burned); whether Temporary blobs pay the same
multiplier; the target and the step.

## Step 4 (rules change): how much blob space the network should offer

4 MB dates from rules version 3, when the bytes rode in the block. It now bounds storage growth only, so it should be
set from what the network means to keep:

- Measure first: bytes sealed per day now, what the earning arcades hold and have free (`arc.fog`,
  `explorer.arc_storage_summary`), how long sealing a segment takes.
- Then a figure with its reason, e.g. "N GB a day at 3 copies fits M arcades with K GB each". 16 to 32 MB a block
  looks plausible and is unmeasured.
- Raise it together with step 3, not before: more room without a price is the same queue, later.

## Not proposed

- Blobs outside consensus altogether (records only, no per-block bound): then nothing bounds what the network is
  asked to keep, and a writer could declare any amount, which is what rules version 6 closed.
- A bigger pool: it lengthens the queue and changes nothing else.

## Order

1. Step 1 into a release (built; one more Linux aarch64 rebuild if it joins v0.1.203).
2. Step 2.1 and 2.2 (writers' and pools' own choice; a day's work with a pool test net).
3. Measurements for step 4.
4. Steps 3 and 4 as one rules version, with Martin's decisions above.
