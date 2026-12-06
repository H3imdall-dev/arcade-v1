# Ord packs: a coin's move recorded once

Status: built on `team/ord-packs` (arcade-ledger `ordpack.rs`), **not scheduled on any chain**
(`ordpack::PACKS_FROM` is empty). Scheduling it is a consensus change: see "Rollout".

## The problem

Some Dogecoin coins carry millions of inscriptions. The largest known one, the change output of
`DDz1H7AcqPgmKzFEP3pBHW5b1GWuWEoAAP`, carries about 3.3 million. Without packs, every move of a coin
rewrites three rows per inscription:

- its `ord.v1.at` place;
- its old `ord.v1.loc` row, deleted;
- its new one, added.

That is about 301 bytes of journal per inscription, so one move of that coin is about 995 MB. A
contributor's arcade measured this on Dogecoin, December 2026:

| Ord range | Sealed size |
|---|---|
| 5,780,000 to 5,789,999 | 70.0 GB (41 moves of about 995 MB) |
| 5,790,000 to 5,799,999 | 4.3 GB (a normal range) |
| 5,820,000 onwards | 146.6 GB after half its blocks |

There is also a hard limit: one block's journal record (block 5,823,131) reached 1.32 GB, past the
1 GiB record limit.

Compressing the sealed copy can't help, because the seal makes it random. Compressing before
sealing is a rules change too, and saves 3 to 14 times at best.

## Packs

Sats move in order. A transaction lines up its inputs' units one after another and hands them to
its outputs in that order. So inscriptions that sit together on a coin keep their distances from
each other for as long as they land in one output.

A pack is such a group. Each member sits at a fixed `rel` from the pack's `base`. While the pack's
span `lo..=hi` lands inside one output, only the pack's row changes.

| Table | Key | Value |
|---|---|---|
| `ord.v1.pack` | C · pack id | txid · vout · base i64 · lo · hi · count |
| `ord.v1.member` | C · pack id · rel · iid | () |
| `ord.v1.at` | C · iid | `P` · pack id · rel (45 bytes) for a member; a loose one's 44 bytes as before |
| `ord.v1.loc` | C · txid · vout · u64::MAX · pack id | () — the pack's anchor on its coin |

The anchor row means everything that asks "what does this coin carry" or "is this coin live" works
unchanged. That covers the bulk build's live set, `carries`, and wallets keeping inscribed coins
apart. The readers (`on_coin`, `on_coin_at`, `location`, `held_by`, `coin_rows`, the explorer)
unfold packs.

### A spend

- **A pack whose whole span lands in one output:** its row is rewritten and its anchor moves.
  Journal line: `P <pack> <txid>:<vout>:<base> <lo> <hi>`.
- **A split pack:** its members are read. The output that gets the most of them keeps the pack,
  with `lo`/`hi` narrowed to theirs; on a tie, the first such output keeps it. Every other member
  leaves and is placed exactly as a loose inscription, including going to the fee. The cost grows
  with the members that leave, not with the pack.
- **Forming:** at least `PACK_MIN` (1,000) carried inscriptions landing in one output form a pack,
  whose id is that output's (txid, vout). Births and Pepecoin parents don't count. Their moves are
  journaled as before (an `M` line each), plus `F <pack> <txid>:<vout>:<base> <count>`.
- **A Pepecoin parent in a pack** leaves it when its child is inscribed. It then goes to output 1,
  offset 0, as before.

### Riders

Pack moves don't call `OrdHook::moved`, and nothing is lost by that:

- Names and maps don't read moves.
- Tokens read only an inscription's first move after its reveal: a transfer note pays out once.
- A member has always moved before, because packs form from carried inscriptions, never from births.
- An inscription that leaves a pack goes to the riders again as a loose move.

## Measured (tests/ord_packs.rs)

The test chain is in the Doginals dialect: 2,600 inscriptions, three of them DRC-20-style transfer
notes, gathered on one coin, then moved, split, reinscribed, merged and burned.

The packed index tells exactly what the per-inscription index tells:

- every inscription's place;
- every record, including the burned and reinscription marks;
- what every coin carries;
- every rider table.

Its bulk build equals its walk, row for row and journal for journal, and a wind-back across forming,
splits and burns reconnects to the same rows.

| Ord journal of the block | Per inscription | Packed |
|---|---|---|
| Gather (forms the pack) | 782,700 B | 793,329 B |
| Whole move of 2,600 | 782,700 B | 427 B |
| Split in three, 97 to the fee | 788,358 B | 406,314 B |
| Reinscription on the packed coin | 361,872 B | 999 B |
| Split in half | 752,901 B | 198,655 B |
| Merge two packs and loose ones | 753,804 B | 197,608 B |

A whole move costs the same few hundred bytes whatever the pack holds. One move of the 3.3 million
coin goes from about 995 MB to under 1 KB once it is packed.

## Rollout

Packs change the ord rows, and so the journals and sealed segments, from the height they start at.
Rows before that height are unchanged, so segments already sealed stay valid.

- `ordpack::PACKS_FROM` (chain key → height) is the switch. It is empty, so nothing changes until a
  release sets it.
- **The height:** for Dogecoin, a start at or before 5,780,000 covers the heavy stretch. An arcade
  that indexed past the chosen height with an older release must rebuild its ord index from there.
- **Where it applies:** scriptSig ord only (Doginals, Pepinals and the rest). Bitcoin-kind ord
  (Bitcoin, Litecoin) keeps per-inscription rows.
- **For Martin:** the height per chain, and how the catalog takes ord segments from that height on
  (a rules version on the testnet; mainnet could have it from genesis).
