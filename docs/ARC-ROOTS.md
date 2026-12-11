# Arc roots: canonical roots for merge-mined blocks, and orphan listings

Status: **rules version 10, scheduled on the testnet from block 15,000** (`params::RULES_V10_HEIGHT`,
Martin 2026-12-10); mainnet has no height for it. Dunes (docs/DUNES.md) is listed from version 10
too (one version for both); it was never scheduled anywhere before.

## The problem

A tester found 94 Dogecoin blocks segments that are listed but can never be held. They are in
family 0, in the 10,000-block ranges 370,000 to 989,999 and 1,640,000 to 1,959,999. One arcade
posted them all, and no other arcade makes the same root:

- the byte length is the same, but the root is different;
- the first range that differs starts at block 371,337, Dogecoin's first merge-mined (AuxPoW)
  block.

An AuxPoW block's id covers only its 80-byte header. The same valid block can travel with another,
equally valid AuxPoW (another parent coinbase, another branch). A segment's root hashes the bytes as
they are, so two honest copies of the same blocks give two roots.

The takeover in 9ced3b9ab ("take over the listed form when only the AuxPoW differs") needs a holder
that hands out the listed leaves. These segments have **0 holders**, so the takeover can never run,
nobody else can register them, and nobody earns on those heights.

## How things work today (the parts this touches)

- **Segment bytes** (`segment.rs`). For a blocks segment, each block is stored as its chain sends
  it (header, AuxPoW if any, transactions), in height order. A table of u64 start offsets follows.
  The root is the Merkle root over 127-byte leaves, with the last leaf padded with zeros.
- **Catalog** (`catalog.rs`). Each (chain, family) is a line of spans. An arcade with draw weight
  offers the next span, and others attest. An entry is confirmed when the weight behind it passes
  half of all weight. From rules version 3, blocks and coins need only a tenth, followed by a
  100-block challenge window. From version 4, every family needs only a tenth. A removed entry
  leaves its span open for another entry with the same first and last heights.
- **Registry** (`registry.rs`, rebuilt from the blocks).
  - **Registering a replica:** a commit, then a proof opening 16 leaves. The proof checks three
    things: the sealed leaf is in the replica root, the data leaf is in the catalog root, and the
    sealed leaf unseals to the data.
  - **Audits:** one turn per owner per audit period (1,152 blocks). The turn samples replicas and
    opens 4 leaves each, against the same two roots.
  - **Missed audits:** after `MAX_MISSED_AUDITS` (3) audits missed in a row, the replica is
    removed.
  - **Registration limit:** an owner registers at most one batch per audit period.
  - **Holder count:** `holders_of(segment)` counts registered replicas.
- **Rules versions** (`params.rs`). `Net::rules` is a list of (version, first height) pairs.
  `rules_vN(net, h)` is `rules_at(h) >= N`. A release ships a version ahead of its height, and an
  arcade that doesn't know the version stops at that height. Version 9 (ord packs) is the model:
  `RULES_V9_HEIGHT`, an entry in `TESTNET.rules`, and a gate in `Catalog::offer`.
- **Takeover** (`arcfraud.rs`, 9ced3b9ab). This runs in the fraud watch, for a merge-mined chain
  whose listed blocks segment differs from this arcade's own. It applies only when this arcade has
  sealed the same heights in its own form. The steps:
  1. Fetch the listed bytes from the holders, checked run by run against the listed root.
  2. Check that every differing block is the same block (`same_block_other_auxpow`).
  3. Seal the listed form (`seal_with`).
  4. Set this arcade's own replica aside.

## Option B: a canonical root for merge-mined blocks (commit 1)

**The canonical unit.** On a merge-mined chain (`Format::auxpow`: doge, dogetest, pep, peptest,
flop, shic, bel, lky, jkc), the unit of a block whose header carries the AuxPoW flag is its bytes
with the AuxPoW cut out:

    header (80) ‖ tx count ‖ transactions ‖ [signature] ‖ [trailing bytes]

Everything else is the same as before:

- A block without AuxPoW (Dogecoin below 371,337) is unchanged.
- Every non-merge-mined chain is unchanged.
- Every family other than blocks (0) is unchanged.

So a segment with no AuxPoW block has the same root in both forms.

**Why it is the same for every valid copy.**

- The block id fixes the header.
- The header's Merkle root fixes every txid. A mutated tree (CVE-2012-2459) fails `Block::check`.
- Witness data is fixed by the coinbase's witness commitment (Bellscoin, Junkcoin).
- MWEB data is fixed by the HogEx output (Junkcoin).
- No merge-mined chain has a block signature.
- A valid block has no trailing bytes except MWEB's.
- Varints are canonical in every node's decoder.

What is left is the AuxPoW, and the AuxPoW is what this form drops.

**Auditing still proves the data is held.** The root covers every header and transaction byte.
Registration proofs and audits open sealed leaves against that root, so a holder must keep all of
it. The AuxPoW is not audited. It proves itself: any proof that is valid for the header is as good
as any other. It is also kept with the header: chaindb's block meta holds it after the body is
pruned, because the coin's `headers` messages need it.

**Gating.** The canonical form applies under rules version 10 (`params::rules_v10`). An entry's
form is fixed by the height of the block that **offered** it:

- An entry offered at or after v10 for a merge-mined chain's blocks is canonical.
- An entry offered before v10 is raw (`Candidate::canon`, `Listed::canon`).
- From v10, a raw candidate for a merge-mined blocks line can no longer be confirmed: it would be
  judged by the wrong form. It also no longer counts as its poster "standing behind" those heights,
  so the poster can offer the canonical entry.
- Before v10, nothing changes.

**What happens to old listings at activation.**

- Every listing confirmed before v10 keeps its raw root and stays valid. Its replicas keep
  registering, being audited and earning as before.
- A raw listing of a merge-mined chain's blocks with **no registered replica at all** may be
  superseded by a canonical entry for exactly the same heights. The usual weight rule applies. The
  full-segment floor is not asked again, because the span is fixed and canonical bytes are fewer,
  but a replacement must still hold its table and 80 bytes (a header) per block (see "Size floor of
  a replacement"). This frees the 94 stuck Dogecoin segments as soon as v10 starts.
- A batch waiting for its proof that names the listing counts as a holder until its proof window
  is over, so the listing isn't superseded under it (see "Batches waiting for their proof").
- The superseded id is recorded as superseded, not as proved wrong, and can't be offered again.
- A raw listing that **does** have holders stays, and the takeover keeps working for it. If its
  holders vanish, Option C applies.

**Daemon (arcaded).** From the next ARCADE block at or after v10:

- **Roots, offers and attestations.** For a merge-mined chain's blocks, these use the canonical
  units. The canonical units have their own cuts and kept sums and roots, under the internal unit
  kind `arcseg::UNIT_CANON` (never on chain).
- **Where new spans are cut.** New spans are cut from the catalog's next height with canonical
  sizes (`segment::cut_from`). Spans already listed stay where they are.
- **Superseding.** The catalog round offers canonical supersedes for listed raw segments with no
  holder.
- **The fraud watch.** It judges each listing in its own form (`Listed::canon`).
- **The takeover** (`adopt_listed`) runs for raw listings only. A canonical listing can't differ by
  AuxPoW.
- **Resealing.** A canonical listing whose root this arcade makes, but which it holds only in raw
  form (sealed before v10), is sealed again in canonical form. This reuses `seal_with`, and the raw
  replica of exactly those heights is set aside in quarantine/, never deleted.
- **Sealing new segments.** Opens and replicas record their form (`"canon": true` in open.json and
  replica.json). A segment that was open at activation closes in the form it started in. New opens
  of a merge-mined chain's blocks start canonical.
- **Reading blocks back.** The sealed-block reader puts each block's AuxPoW back from the block
  meta. A canonical replica therefore still serves whole blocks to the coin's peers, to installs
  and to serving checks.

## Option C: orphan listings can be replaced (commit 2)

This applies to every chain and family.

**When a listing is orphaned.** From v10, a listing is orphaned at block h when no registered
replica of it, owned by any key other than its poster, has existed since block `s`, and
`h >= s + orphan_periods × audit_period`. Here `s` is the later of two blocks:

- the block that confirmed the listing;
- the block in which the last such replica went.

The registry keeps `last_held` per segment, with each change journaled, so a block taken back
restores it. While at least one non-poster replica is registered, or a batch of another key that
names the listing waits for its proof (its window not over), the listing is not orphaned.

**How a replacement is confirmed.** Once a listing is orphaned, a different entry for the same
heights may be offered (the same first and last; the smaller size floor of a replacement, below). It is confirmed only at a block
where all three of these hold:

1. The old listing is still orphaned at that block.
2. At least **2 distinct keys** with draw weight back it, by offering or attesting, within the last
   **audit period** (`ORPHAN_RECENT` = `net.audit_period` blocks). Older backing doesn't count.
3. The weight of those recent backers alone passes the usual rule for its family and height: half,
   or a tenth with a challenge window where `light_family` applies.

The old listing is then superseded. If its poster held a replica of it, that replica goes with it,
as a removed segment's replicas do.

**Abuse guards.**

- *Is the old listing really empty?* The chain itself tracks this, for the whole window. It is
  checked again at the confirming block, not only at the offer.
- *Are the attestations recent?* Each backer's height is kept (`Candidate::at`), and only backing
  from the last audit period counts.
- *Can the old poster block it alone?* No:
  - its own replica doesn't count as a holder, so it can't keep the listing alive by holding it
    privately and never serving it;
  - there are no votes against;
  - an entry it offers for the same heights is one more candidate with its own weight.
- *Can one large arcade replace a listing alone?* No. It needs a second, independent key with
  draw weight, which itself has to register real replicas.

**N = 4 audit periods (about 8 days at 1,152 blocks × 150 s).** There are three reasons:

- A holder that stops answering stays registered for up to 3 periods
  (`MAX_MISSED_AUDITS`) before it is removed. 4 periods means the listing has been unheld for at
  least one whole audit cycle beyond that.
- An owner can register one batch per period. A holder that wants to (re)register a listing has
  several chances inside the window.
- It is short enough that a stuck segment is free again within about a week.

N is `Net::orphan_periods`. A local test chain can set it with the `orphan_periods` setting.

## Fixes from #128's review

**Size floor of a replacement.** An entry that would replace a listing isn't held to the
full-segment floor (its span is fixed; its canonical form, or the honest bytes of heights an orphan
claimed too much for, can be fewer), but it must hold at least its table and the least unit of its
family per height (`segment::least_unit`): 80 bytes (a header) per block, 1 byte per index or blobs
record. Without it a replacement could claim 1 byte: `bad_header_item` and `block_in` fail on an
entry shorter than its table, and a reveal demand on it has one leaf its poster can always answer,
so it could never be taken out.

**Batches waiting for their proof.** A registration commit names segments; its proof comes
`CHALLENGE_DELAY` to `CHALLENGE_DELAY + ANSWER_WINDOW` blocks later. Until that window is over the
batch counts as holding each segment it names: for "no registered replica" (any owner) and for the
orphan rule (any owner but the poster). If a segment of a batch is superseded all the same (an orphan
whose poster committed it), the proof is still checked against the superseded entry (the catalog
keeps it, `Catalog::superseded_entry`) and that segment is left out: the rest of the batch registers.
A batch with every segment superseded registers nothing; its commit goes. Before v10 a missing
segment fails the batch, as it always did.

**Open challenges and demands.** When a listing is superseded, open transaction challenges and
reveal demands on it close at once (nothing taken out, no one silenced), as at their expiry, so
their arcades may post others.

A waiting batch counts only while its owner has draw weight. A commit costs a work stamp and a fee
but nothing once it lapses unproved, so without that a key with no weight could commit and never
prove, window after window, and keep a listing from ever being orphaned or superseded. A known
limit remains: an owner with draw weight can still do it, mining a registration work stamp each
time, and can commit again only after the window it left open is over. A newcomer's first batch
(no weight yet) doesn't hold its segments; if one is superseded under it, only that segment is
left out of the batch.

## Rollout

- **The testnet height: 15,000** (`RULES_V10_HEIGHT`, `(10, RULES_V10_HEIGHT)` in `TESTNET.rules`
  after `(9, 13_000)`; Martin 2026-12-10). It doesn't end in 80 to 99. The release must be out well
  before it:
  - an arcade older than v0.1.221 doesn't know version 10: it refuses block 15,000 ("a block made
    under newer rules than this arcade knows: update this arcade") and, from the schedule other
    arcades tell the mesh, says "update it before block 15000" ahead of time;
  - v0.1.221 and v0.1.222 know version 10 but have no height for it: they expect version 9 at
    15,000, refuse the block (`ChainError::RulesVersion`) and stop following there too, **without**
    the update notice (they know every version the mesh names). Their operators must be told.
  Mainnet has no height yet.
- **Defaults:** `ORPHAN_PERIODS` = 4, `ORPHAN_MIN_BACKERS` = 2, and the recent window of one audit
  period.
- **Superseding raw listings that have holders.** Should a raw listing of a merge-mined chain that
  *has* holders also be superseded by a canonical one? This branch says no: its holders would lose
  their replicas, and the takeover already reconciles held raw listings.
- **Dunes is listed from rules version 10 too** (`params::RULES_DUNES` = 10, `params::dunes_listed`):
  one version brings arc roots and the dunes family.

## Not in this branch

- **Tx challenges inside an AuxPoW.** A raw-form listed segment of a merge-mined chain has an
  AuxPoW between a block's header and its transactions. A transaction challenge must point past the
  header and name bytes that parse as one whole transaction. The parent coinbase inside the AuxPoW
  is such a transaction, and it is not in the block's tree, so it can't be answered. I believe a
  challenge there would take a correct raw segment out. This was read from the code, not tried. The
  canonical form has no such bytes. A guard for raw listings, skipping the AuxPoW in
  `tx_challenge_item`, is left for Martin to decide on.
- **No new block or item encoding.** The form lives in registry and catalog state derived from
  heights.
