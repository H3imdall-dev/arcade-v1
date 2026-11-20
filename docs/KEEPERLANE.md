# Keeper lane: blobs whose bytes skip the blocks (plan, not built)

Status: **plan with Martin's decisions (2026-11-19), nothing built.** All five decisions below are made; it needs a rules version after v6 and Martin's go-ahead to build. From Martin's conversation on 2026-11-19 about putting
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
   - **How many proofs: 3, for every class (Martin, 2026-11-19).** The class floors (rules v6: Permanent 3, Release 5,
     Temporary 3) stay as targets that fog storage keeps working toward after the record counts; they no longer decide
     when it counts (a Release blob's floor of 5 can't be met while three arcades run). **The publisher's own sealed,
     proven copy is one of the 3** (Martin, 2026-11-19): publisher + 2 other keepers. With three arcades today, every
     publish needs the other two to take it, so both must have room in their keep share (today `keep_mb` is 0).
   - **A pending record lapses after 7 days, with no refund (Martin, 2026-11-19).** If the publisher + 2 keepers haven't
     proven it within 7 days of its block (4,032 blocks at 150 seconds), the record lapses: it never counts, and its
     blob fee stays in the pot. To publish again, send a new record. This discourages publishing what nobody will keep.
   - **What proves it:** a keeper's registered, sealed replica of the blob's segment passing an audit is today's proof
     (`Registry::holders_of`), but segments are ranges of blobs and fill over time; a new blob may need a per-blob
     first proof (a keeper signs an audit answer for that blob's leaves, checked on the chain) so it can count before
     its segment is complete.
3. **Price: the same as today (Martin, 2026-11-19).** The rules v5 class prices stay (`blob::fee_at`, 47 ARCADE per GB
   per copy per month for the class's priced copies: Permanent about 3,948 ARCADE/GB, Release 2,820, Temporary 423), and
   the rules v6 Temporary-to-Permanent upgrade at the difference stays. Qwen3.8-Flash-Next is about 523,500 ARCADE as
   Permanent, or about 56,100 as Temporary and then the upgrade. Keepers now do all the work the fee pays for.
4. **No separate byte cap for the lane (Martin, 2026-11-19).** Large files are split into chunks (each record at most
   4 MB, `MAX_BLOB_BYTES`), grouped by large-blob and model manifests, so the load spreads: different chunks go to
   different keepers (fog storage ranks keepers per segment), and a loader fetches chunks from many keepers at once,
   checking each hash, so reassembly speed adds up across keepers (10 keepers at 100 Mbit/s: about 1 Gbit/s, so the
   GX10's ~75 GiB boot read in about 11 minutes). What limits a block without a byte cap:
   - **Block size:** a record is about 90 bytes in its transaction and a block holds at most 1 MB of transactions
     (`params::MAX_TX_BYTES`), so about 11,000 records, at most about 40 GB declared per block. Qwen's ~33,150
     chunk records fit in about 3-4 blocks and add about 3 MB to the chain.
   - **Price:** every declared byte pays its class price (decision 3), and a lapsed record's fee isn't refunded
     (decision 2).
   - **Keepers:** a record counts only once the publisher and 2 keepers prove it; declaring more than keepers have room
     for just lapses.

   History of the declared-bytes rule: Confirmed by ARCADE core 2026-11-19: through v0.1.140 nothing
   capped the total `len` the records in one block declare (`Block::check` counts only carried bytes, `blobs_brought`
   charges fees per record but never sums), and since rules v5 a block may come without bytes, so only fees and the
   4 MB per record limited it. **Rules v6 closes that** (same activation height): the declared `len` of a block's new
   blobs must be at most `MAX_BLOB_BYTES`, refused as `TooBig("declared blobs")`, and `pick_with` counts declared
   bytes too. That cap is right while bytes still ride in blocks; **the lane lifts it** (the rules version that brings
   the lane drops the declared-bytes cap, leaving the limits above).
5. **Abuse: the price, plus keepers choose what to take (Martin, 2026-11-19).** The non-refundable class price stays the
   main deterrent, and each keeper may set what it takes into its keep share, for example only blobs from tags it
   follows, only some classes, only up to a size, or nothing from tags it blocks. A blob no keeper wants just lapses
   after 7 days and its fee stays in the pot. To settle when building: what the choices are (in the Storage app's
   keep settings), and that the ranking of who steps in skips keepers whose choices exclude a blob. With three arcades
   today, if one of the other two won't take a publisher's blobs, nothing that publisher sends can count.

## Fits with

- Rules v5 fog storage (`docs/FOGSTORE.md`): blocks already valid without bytes; keepers, floors, audits.
- Rules v6 (in progress): Permanent floor 3; Temporary-to-Permanent upgrade (publish cheap, upgrade if worth keeping).
- Martin's one-copy rule (Inference Labs notes): a PC holds each byte once, sealed or plain; the runtime reads through a
  FUSE view of the blob store, unsealing on read.
- 100 MB large blobs: their manifests stay normal blobs; the parts would go on the lane.

Not part of rules v6. A rules version after it, if Martin approves.
