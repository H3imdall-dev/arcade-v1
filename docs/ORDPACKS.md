# Ord packs: a coin's move recorded once

Status: in arcade-ledger `ordpack.rs`, **scheduled on Dogecoin from block 5,780,000**
(`ordpack::PACKS_FROM`); no other chain yet. Scheduling it is a consensus change: see "Rollout".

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
apart. The readers (`on_coin`, `on_coin_at`, `location`, `inscription`, `held_by`, `coin_rows`, the
explorer) unfold packs, and give a coin's inscriptions in the order the per-inscription rows have:
by offset, then by id.

### A spend

- **A pack whose whole span lands in one output:** its row is rewritten and its anchor moves.
  Journal line: `P <pack> <txid>:<vout>:<base> <lo> <hi>`.
- **A split pack:** its members are read a page at a time (4,096 rows), twice: once to count where
  they land, once to place the ones that leave. The output that gets the most of them keeps the
  pack, with `lo`/`hi` narrowed to theirs; on a tie, the first such output keeps it. Every other
  member leaves and is placed exactly as a loose inscription, including going to the fee. The rows
  written grow with the members that leave, not with the pack; the reads grow with the pack.
- **A pack that goes to the fee whole** is read once. Each member is burned as a loose inscription
  is (its place removed, its record marked, the riders told), so that block's journal record and
  undo record still hold a few rows for each member: about 360 bytes of journal each, as before packs. Only the
  members themselves are never in memory together.
- **A reinscription** is marked when an inscription is already at the transaction's first unit,
  loose or a pack's member, whichever input carries it (a pack on a later input behind zero-value
  inputs starts at the first unit too).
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

The packed index tells exactly what the per-inscription index tells, after every block, wound back
block by block, and connected again (two more test chains cover a pack on a later input behind a
zero-value one, whole packs sent to the fee, and three inscriptions at one place):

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

- `ordpack::PACKS_FROM` (chain key → height) is the switch. Dogecoin is listed from **5,780,000**:
  the first 10,000-block ord segment of the heavy stretch, so a whole segment is either
  per-inscription or packed. Everything below it is unchanged.
- **An arcade already past the height** (an older release that built Dogecoin's ord index beyond
  5,780,000; every arcade that had the index when packs were released) still answers right after it
  updates: its loose rows form packs the next time their coin moves. But its rows and journals from
  5,780,000 to its update are one per inscription where every packed index has packs, so:
  - The block at the pack height writes a marker (`ord.v1.state` `packs`); an index carried past the
    height by an older release has none (`ord::packed_rows_ok`).
  - Without the marker the arcade makes no root of an ord segment from the height
    (`arcseg::root_of`): it neither seals, offers nor checks those segments.
  - The operator is told on the chain's ord index row (`chains.status`, the stage's `before_packs`
    field; the Chains page shows it): "remove and add the Dogecoin inscription index to keep and
    seal its rows from block 5,780,000". Nothing is rebuilt by itself.
  - A fresh install builds packed from the start.
- **Where it applies:** scriptSig ord only (Doginals, Pepinals and the rest). Bitcoin-kind ord
  (Bitcoin, Litecoin) keeps per-inscription rows.
- **The ARCADE chain lists packed rows from rules version 9** (`arcade_arc::params::rules_v9`,
  `RULES_KNOWN = 9`). A catalog entry for the ord family of a pack-scheduled chain whose range reaches
  the pack height is refused, as a rule of block validity, wherever version 9 is not in force
  (`catalog.rs`). Releases from before packs can't read packed rows (they would take a pack's anchor
  row for an inscription); they know version 8 at most, so they stop at version 9's first block and
  never take such a segment.
  - **Testnet:** version 9 from ARCADE block **13,000** (`params::RULES_V9_HEIGHT`, set ahead of the
    tip of about 12,500 on 2026-12-06). The release that carries it must be out well before that
    block. Until 13,000 every arcade, old or new, refuses such an entry; from 13,000 the updated
    ones take it and the others have stopped.
  - **Mainnet:** not scheduled. Mainnet lists no packed ord rows until a release gives version 9 a
    height there.
  - **Work stamps (version 8) are not switched on by it.** The testnet's schedule goes from 7 to 9;
    `rules_v8` holds only where a network schedules 8 itself.
