# Keeper lane: blobs whose bytes skip the blocks (plan, not built)

Status: **proposal, nothing built, no rule change approved.** From Martin's conversation on 2026-11-19 about putting
large AI models on ARCADE (notes: `@maya_mesh/inference-labs`, PR #6 from `@claude_bugs/inference-labs`). Decisions
are Martin's. Checked against main at aca4cd7 (v0.1.139) and the rules v6 work in progress (`claude/rules-v6`).

## The problem

Martin: "It's gonna take months to put up a model like Qwen 3.8 Next Flash? We're probably going to have to raise blob
size."

- Qwen3.8-Flash-Next NVFP4 is 132.6 GB (measured on the GX10). CSM-1B is 7.14 GB.
- A block takes at most 4,000,000 bytes of new blob bytes, every 150 seconds: about 27 kB/s, about 2.3 GB a day for
  the whole chain. Qwen would take about 33,150 blocks, about **58 days**, with nothing else stored. CSM about 74 hours.
- Large blobs (v0.1.136) let one file be 100 MB, but its parts still go one per block.

## How blobs travel today (checked)

The **transaction references the blob**: it carries a blob record (`blob::Record`: root, len, class, encoding, kind;
`len` at most 4,000,000, checked when the record is parsed). The blob id is `id_of(root, len)`. A block's header
commits to the ids of the new blobs its transactions bring (`blob_root`). The chain keeps only the ids
(`arcaded/src/arcblob.rs`), and since rules v5 a block is valid without any blob bytes (`Chain::accept`).

But the **bytes still travel with the transaction and the block**, through every node:

- A transaction enters the pool only with its blobs' bytes held in memory beside it (`arcblob.rs`, waiting blobs, at
  most `MAX_WAITING` = 64 MB). Relaying arcades send the bytes ahead of the transaction ("bl" frames).
- A new block is handed on with its new blobs' bytes (`arcblob::attach`); `Block::check` refuses more than
  `MAX_BLOB_BYTES` of carried blob bytes (`block.rs`).
- The block writer picks transactions so their new blob bytes fit `MAX_BLOB_BYTES` (`Pool::pick_with`).
- Every arcade keeps every new blob for 7 days (`fogstore::grace_secs`).

So the 4 MB is a limit on what every node must move and hold, not on what the chain stores.

## Why not just raise the 4 MB

At 40 MB per block Qwen takes about 6 days, but every node then takes in about 2 Mbit/s of blobs around the clock, sends
that again to each peer it relays to, and needs about 160 GB of disk for the 7-day grace. Every node pays to carry a model only a few want: the opposite of fog of war.

## Proposal: a keeper lane

A blob sent on the keeper lane is **referenced by its transaction as today, but its bytes don't travel with the
transaction or the block.** They go over the mesh straight to keepers that offer room for them.

1. The publisher announces the blob (id, length, class) and keepers with room in their keep share claim it, ranked as
   fog storage already ranks short segments.
2. The publisher sends the bytes directly to those keepers (mesh, relay or UDP, as large transfers already go). Keepers
   check the bytes against the id and seal them.
3. The transaction with the record goes into the pool **without the bytes**. Relays carry only the record.
4. Blocks bring the record; the writer doesn't count keeper-lane bytes against its 4 MB.
5. No 7-day grace copy on every arcade for these blobs. Arcades that view them still cache them (fog of war).

Publishing speed is then the publisher's upload, not block space: 132.6 GB at 100 Mbit/s is about 3 hours per copy, and
less once keepers re-share among themselves. The chain side is small: about 33,150 records for Qwen (one per 4 MB part),
written as fast as the chain takes small transactions, plus large-blob manifests.

## Decisions for Martin

1. **Which blobs use the lane: ALL of them (Martin, 2026-11-19).** "All blobs should be separate, no blobs should have
   instant spread. All blobs should have to be requested." So there is no second path: no blob's bytes travel with a
   transaction or a block, and no arcade gets bytes just because a block brought them. The 7-day grace copy on every
   arcade goes away. Every arcade gets a blob's bytes only by asking: to view it (fog-of-war cache) or to keep it
   (keepers claiming room). What follows from that, to settle in the later decisions:
   - **The publisher and the first keepers are the only copies at first.** If the publisher goes offline before
     keepers have the bytes, the blob is gone. This makes decision 2 (when a record counts) the key one.
   - **First views are fetches.** Apps, posts, repos and avatars open after a fetch from a holder instead of from the
     local store. The holder announcements (bloom filters, "sh hold") are how an arcade finds one.
   - **Carried blob bytes in blocks go to zero.** The 4 MB carried-bytes check stays harmless, and the declared-bytes
     cap (rules v6) becomes the chain's only blob rate limit, to be re-sized for the lane (decision 4).
   - **Validation doesn't need bytes**, as rules v5 already allows, so nothing in block validity changes.
   - **Existing blobs** already on the chain keep their copies; only new blobs follow the lane.
2. **A record counts only after keepers prove it (Martin, 2026-11-19).** A new blob's record sits on the chain as
   **pending** until enough keepers have taken the bytes from the publisher, sealed them and passed a first audit. Then
   it **counts**: reads, apps and other records may use it. The chain never points at bytes nobody holds; publishing
   waits for keepers, and the publisher must stay online and serve until then. To settle with it:
   - **How many proofs:** the class's copy floor (rules v6: Permanent 3, Release 5, Temporary 3). **With three arcades
     running, a Release blob (floor 5) could never count.** Either the "counts" threshold is its own number (e.g. 3, or
     2 for the first step) below the floor, or the Release floor drops while the network is small, as Permanent's did.
   - **How long a record may stay pending** before it lapses, and whether its fee comes back if keepers never prove it.
   - **What proves it:** a keeper's registered, sealed replica of the blob's segment passing an audit is today's proof
     (`Registry::holders_of`), but segments are ranges of blobs and fill over time; a new blob may need a per-blob
     first proof (a keeper signs an audit answer for that blob's leaves, checked on the chain) so it can count before
     its segment is complete.
3. **Price and floor:** the v5 fee is about 523,500 ARCADE for Qwen as Permanent (about 56,100 as Temporary, then the
   v6 upgrade at the difference). Does the lane pay the same, or more (keepers take all the load), or less (no node
   moves the bytes but the keepers)?
4. **A per-block limit on the lane's declared bytes.** Confirmed by ARCADE core 2026-11-19: through v0.1.140 nothing
   capped the total `len` the records in one block declare (`Block::check` counts only carried bytes, `blobs_brought`
   charges fees per record but never sums), and since rules v5 a block may come without bytes, so only fees and the
   4 MB per record limited it. **Rules v6 closes that** (same activation height): the declared `len` of a block's new
   blobs must be at most `MAX_BLOB_BYTES`, refused as `TooBig("declared blobs")`, and `pick_with` counts declared
   bytes too. The lane would get its own separate cap (its own constant): how big is Martin's call.
5. **Abuse:** with block space no longer the limit, the fee or a deposit has to stop someone claiming keeper space
   cheaply.

## Fits with

- Rules v5 fog storage (`docs/FOGSTORE.md`): blocks already valid without bytes; keepers, floors, audits.
- Rules v6 (in progress): Permanent floor 3; Temporary-to-Permanent upgrade (publish cheap, upgrade if worth keeping).
- Martin's one-copy rule (Inference Labs notes): a PC holds each byte once, sealed or plain; the runtime reads through a
  FUSE view of the blob store, unsealing on read.
- 100 MB large blobs: their manifests stay normal blobs; the parts would go on the lane.

Not part of rules v6. A rules version after it, if Martin approves.
