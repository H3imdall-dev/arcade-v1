# Fog-of-war storage and borrowed = installed (plan, 2026-11-18)

Status: plan. Part 2's batch 1 is being built (PR to come). Nothing in part 1 is built or decided beyond what's
marked. A PDF explaining today's storage vs. this design was given to Martin on 2026-11-18.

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

Open questions for Martin:
- K (copies that count as "somewhat redundant")?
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
