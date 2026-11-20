# Fog-of-war storage and borrowed = installed (plan, 2026-11-18)

## Status (2026-11-20)

**Part 1 (fog of war) is built and live.** Rules v5 started at block 2150 (v0.1.133) and rules v6 at block 2725
(v0.1.141). The whitepaper's section 7 (draft of 2026-11-20) describes it as built.

- **Live:**
  - Fingerprint-only blocks.
  - Publisher pins.
  - A 7-day grace window.
  - View = keep, fading after 30 days unused.
  - Keep-by-choice segments, sealed, audited and paid.
  - Copy floors counting only audited replicas.
  - Short segments filled by rank.
  - Lost-keeper replacement.
  - Fetching from any holder.
  - A Temporary blob family that expires.
  - 100 MB large blobs (v0.1.136).
- **Rules v6:**
  - Permanent floor 3.
  - Upgrades by anyone for the difference.
  - A 4 MB cap on declared new-blob bytes per block.
- **Keep, forget, undo and pin:** fog.keep, fog.forget, fog.undo and fog.mine, through the approval card (v0.1.141).
- **Live state at block 2819:**
  - 6.7 MB of blob data in two open segments (blocks 0–9999).
  - Two arcades announce keeping both.
  - Nothing counts toward the floor until that segment completes at block 10,000 and can be registered and audited.
- **Still open:**
  - Release floor 5, +2 per boost, 30-day fade and 7-day grace: built as proposed, not yet confirmed by Martin.
  - The issuance-vs-storage-pay question.
  - The #327 bug: the approval card can overwrite the stored fog result.
  - The Storage app settings move (#328) and the app update.
  - The keeper lane (KEEPERLANE.md), needing a rules version after v6.

**Part 2 (borrowed = installed):** batches 1–6 live (v0.1.137). Batch 7 (swaps) isn't built.

## Part 1: data spreads by demand ("fog of war")

Martin 2026-11-18, his words:

> We have to make sure that data kept on arcade coin is kept somewhat redundant, but not on every node that is
> running. It should be like a fog of war in certain RPG games, where the map reveals itself the deeper you go into
> the world. In the same way the data stored on the arcade chain is only saved in your blockchain database after you
> have chosen to view it. So data gets propagated by demand. It will start with data on one node, and if someone else
> looks at it through their arcade, then that data will be stored on two nodes and so on, scaling to fit the demand.
> Also, if you haven't viewed the data, or it hasn't been viewed through your node in some time, it should be dropped
> out of your database, reclaiming the hard drive space as free. If you are the initial publisher of the data, the
> data should remain on your node indefinitely.

### Today (main 460dd09, v0.1.128)

- Every arcade running ARCADE stores every blob a block brings (arcblob.rs keep_block). A block under `blob_window`
  (30 days) is refused without all its blob bytes (arcade-arc chain.rs).
- Every such arcade seals Permanent and Release blobs (the blob family, FAMILY_BLOBS) and earns for them. There's no
  copy target, so the copy count equals the number of full arcades.
- Pruning (arcsvc.rs prune_blobs, every 300 s):
  - Temporary and Boost: deleted after 90 days.
  - Permanent and Release: the plain copy is dropped after 30 days once a sealed copy exists here or 5 replicas are
    registered. The newest 5 of each release line stay plain. Sealed copies are never deleted.
  - `arc.archive` (API only) keeps everything.
- Viewer cache (arcblob.rs view/cache_put): on by default, 2 GB, LRU. It fetches blobs the arcade lacks from linked
  arcades, keeps them and serves them. It has no idle expiry, and a full arcade rarely uses it.
- The publisher has no pinning.
- Borrowing arcades have no blob store and no cache (only Git, through a lender).
- Classes: Permanent 0, Release 1, Temporary 2, Boost 3 (arcade-arc blob.rs).

### Proposed shape (to decide with Martin)

1. **Blocks carry fingerprints; bytes are optional.** Every arcade keeps every block and every ~110-byte blob record.
   Blob bytes are no longer something every node must hold. Consensus change: drop or soften the blob_window
   "carry your bytes" rule. Data availability then comes from the publisher plus viewers, not every node.
2. **Publisher pins.** Blobs this arcade published are marked mine and never pruned here. It serves them to the mesh.
3. **View = keep.** The viewer cache becomes the store: fetch on view, check against the fingerprint, keep, serve.
   Borrowing arcades and phones get a cache too, so every viewer helps spread.
4. **Fade by idle time.** Drop what this arcade hasn't served or viewed for N days (Options), as well as the size cap.
5. **Safety floor.** Don't drop a blob if fewer than K copies are known on the mesh (holders announced as offers).
   Scarce copies could earn more (registry weight per copy is already B/n).
6. **Classes reinterpreted.** Permanent = publisher pin + floor K. Temporary = no floor, fades freely. Release = the
   newest few per line keep the floor. Boost = pay to raise the floor (copy count) for a time (the original §15
   step 4 idea).
7. **Earning** covers what an arcade actually holds and proves (sealing and audits of its held blobs), not
   everything.

### Martin's rules, 2026-11-18 (later the same day)

- **Permanent data is kept only by arcades that choose to keep it.** It's sealed, and they're paid to store it. No
  arcade has to keep it.
- **No arcade has to store all of the chain's data.** It must stay redundant across the network, but each operator
  picks what they hold, in one of two ways:
  1. **By demand** (fog of war): what was viewed through this arcade, as above.
  2. **By choice**: backing up a portion, for example some range of the chain, and earning for it.
  Portions are split among the arcades, so together they cover everything with enough copies (Martin confirmed:
  "should be split").
- **Copy floors by cost** (Martin, 2026-11-18: "a min of three copies for lower level blobs and more copies for higher
  cost blobs"):
  - Every blob has at least 3 copies on the network.
  - Blobs that pay more get more copies.
  - Proposed mapping, not yet confirmed:
    - Temporary: 3 copies.
    - Release: 5 copies.
    - Permanent: 7 copies.
    - Boost: adds copies for as long as it pays (each boost buys, say, +2 copies for 90 days).
  - The price per kB scales with the copy count (a Permanent blob pays about 7/3 of a Temporary one per month kept),
    so each keeper is paid the same per GB-month whatever the class.
  - An arcade never drops a blob whose known copies are at or below its floor. The mesh lists blobs and segments
    under their floor, so keepers fill those first.
- How this fits what's built: sealed **segments** (10,000-block ranges, about 16 MB per segment, per family) are the
  natural "portions". Today every arcade seals every ARCADE segment (arcseg.rs auto_seal, "always for the ARCADE
  chain itself"). Instead: an operator picks segments to keep (Options: "Keep a share of the chain", by size or
  range), seals and earns for those, and the mesh shows which segments are short of keepers so new keepers pick
  those first. Registry weight is already B/n per copy, so a scarce segment pays its few keepers more, which pulls
  keepers toward gaps by itself.
- Pricing (Martin): each VPS should be paid for twice a month at 1 ARCADE = $0.01. First figures (to confirm with
  Martin's bills): Ashburn about $7 a month, the txtok.app Contabo about $8, so about 3,000 ARCADE a month to the two.
  That works out to about 47 ARCADE per GB per copy per month (set by Ashburn's 30 GB disk). Note: 150 s blocks × 50
  ARCADE = about 864,000 ARCADE a month of new coins ($8,640 at a cent), which dwarfs storage fees. Either issuance or
  the price target has to give.

- **Fetch from whoever has it** (Martin 2026-11-18: "If one arcade doesn't have a blob, it should be able to access it
  directly through the mesh api from an arcade that has the blob. Then they would both have the blob to serve."):
  - Any arcade, installed or borrowing, that lacks a blob asks the mesh. It checks the bytes against the fingerprint,
    keeps them, and from then on serves them too.
  - Today an installed arcade does this with its linked arcades (arcblob.rs view, "bq" frames).
  - PR #292 adds fetching for borrowing arcades. The follow-up (in progress) gives them a blob folder and makes them
    answer other arcades' requests.
  - Still to build: finding any holder on the mesh, not only linked arcades. This comes with holder announcements,
    build step 3.

- **Use the existing audits** (Martin 2026-11-18: "We already have data auditing for share allocation. Can't we use
  that same process to audit all of the on chain data?"):
  - Copy floors count only registered, audited replicas (registry holders_of; 3 missed audits drop a replica).
  - Holder announcements are only for finding holders.
  - Temporary data gets its own sealed, audited blob family, which expires.
  - Keep-by-choice works by whole segment. Viewer copies are a bonus that doesn't count toward the floor.
  - When a keeper goes down it misses its audits and drops out of the count. The segment is then below its floor,
    and arcades with keep room take it over.
- **Single blobs up to 100 MB, after fog of war** (Martin 2026-11-18): once blocks carry fingerprints only, one blob can
  be up to 100 MB (today 4 MB per blob and per block; bigger files use a manifest of 4 MB parts, up to 1 GB). Needs:
  streaming to and from disk (no whole-blob memory), range fetches proven against the root (127-byte leaves),
  seal/audit across segments, and pricing by the copy floors.

Open questions for Martin:
- K: settled as a floor of 3, more for higher-cost classes (exact numbers per class to confirm).
- N (days until unviewed data fades)?
- A short grace window where new data sits on more than the publisher (guards against the publisher vanishing
  before anyone views it)?
- Do Permanent blobs still get sealed everywhere?

## Part 2: borrowed = installed (Martin 2026-11-18)

"There should be mesh API for all operations on all chains." Martin chose "Borrowed = installed": every command
works the same whether its chain is installed or borrowed; what the local copy can't answer goes to an arcade that
keeps the chain. Audit 2026-11-18 (every command in commands.rs), batches in order:

1. **Sends reach the network through lenders** (LIVE BUG on new arcades since v0.1.126: home-chain token sends, trades,
   swaps and market orders on a borrowed Pepecoin testnet are never broadcast). Also tx.coins/fee/broadcast for
   ARCADE and the default home, a forwardable tx.activity, and mempool and profile on borrowed chains. IN PROGRESS.
2. **Other people's @tags** when tag tables are borrowed: lend the tag table (lentrows) or ask the mesh. This fixes
   msg.who/send @x, follow @x, wallet.link, vault.put (safety: it could reserve a claimed tag), the feed tag filter,
   explorer.search @x and profile.
3. **Feed and messages polish:** lend msg.v1.file (feed.file); msg.announce re-announcing every 30 min on a borrowed
   home (wastes fees); profile.publish_addresses; msg.stats.
4. **ARCADE ledger reads** forwarded to keepers (arcledger.rs reads, walletproofs, svc.paid, arc.blob). A:// writes
   from a borrowed ARCADE are IN PROGRESS (claude/a-writes-borrowed).
5. **Token, ord and explorer reads:** ord/name/map/token/tokens forward; needed_index per explorer read;
   explorer.search; token.send holdings; dd.coins.
6. **Build locally, broadcast through lenders:** ord.send, token20.send, dogefeed.post/act, approvals, trades, prizes.
7. **Swaps** (largest): coins from borrow; the other side's lock depth from lender-checked blocks that 2 hosts agree
   on.

Not possible borrowed, by nature: mining, staking, earning and sealing, lending and serving copies, the chain's own
indexes and admin.

### Martin's decisions, 2026-11-19 (rules v6)

- **Permanent copy floor: 3 now, raised later.** While the network has about 14 arcades, a Permanent blob counts as
  safe with 3 audited copies. Raise it toward 7 as the network grows. Prices stay as in v5.
- **Upgrade a Temporary blob to Permanent:**
  - **Anyone may do it** (the publisher or anyone who values it); the blob stays the publisher's.
  - **It costs the difference:** the Permanent price minus the Temporary price already paid, today
    394,800 − 42,300 = 352,500 base units per kB.
  - After the upgrade, the blob follows the Permanent floor and class from the block the upgrade is in.
- **A single pinned blob** (Storage app, "Pin just this blob") uses the keep share and earns nothing. Pay stays tied
  to whole counted segments.
- **Both rule changes need rules version 6,** activated at a set height like v4 (block 1000) and v5 (block 2150).
