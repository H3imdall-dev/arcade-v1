# Ord packs: a coin's move recorded once

Status: in arcade-ledger `ordpack.rs`, **scheduled on Dogecoin from block 5,780,000** (ARCADE rules
version 9) and **on every other ord chain** (ARCADE rules version 12, testnet block 24,000), Taproot ord
(Litecoin, Bitcoin, Junkcoin) included (`ordpack::PACKS_FROM`). Scheduling it is a consensus change:
see "Rollout" and "Every chain (rules version 12)".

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
- **A split pack:** its members are counted by where they land: those of one output (or the fee) are
  one stretch of rows, and the stretches are read side by side until only one is left, which has the
  rest of the pack's count. The output that gets the most of them keeps the
  pack, with `lo`/`hi` narrowed to theirs; on a tie, the first such output keeps it. Every other
  member leaves and is placed exactly as a loose inscription, including going to the fee. The rows
  read and written grow with the members that leave, not with the pack.
- **A pack that goes to the fee whole** is read once. Each member is burned as a loose inscription
  is (its place removed, its record marked, the riders told), so that block's journal record and
  undo record still hold a few rows for each member: about 360 bytes of journal each, as before packs. The
  members themselves are never in memory together, and both records are written in parts of about 32 MB
  (`undo::PART`).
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
  - The block at the pack height (the index's first block where packs start below it: Litecoin, Bitcoin,
    Junkcoin) writes a marker (`ord.v1.state` `packs`); an index carried past the
    height by an older release has none (`ord::packed_rows_ok`).
  - Without the marker the arcade makes no root of an ord segment from the height
    (`arcseg::root_of`): it neither seals, offers nor checks those segments.
  - The operator is told on the chain's ord index row (`chains.status`, the stage's `before_packs`
    field; the Chains page shows it): "remove and add the Dogecoin inscription index to keep and
    seal its rows from block 5,780,000". Nothing is rebuilt by itself.
  - A fresh install builds packed from the start.
- **Where it applies:** every ord chain: scriptSig ord (Doginals, Pepinals and the rest) and, from
  rules version 12, Bitcoin-kind ord (Taproot envelopes: Litecoin, Bitcoin, Junkcoin). See "Every
  chain (rules version 12)" below.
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

## Every chain (rules version 12)

Packs on Dogecoin alone left the worst case where it was: Litecoin's ord journals ran to about
12.5 MB a block past block 2,930,000 (an unsealed install on a test arcade: 768 GB of journals for
blocks 2,606,554 to 2,968,250), nearly all of it moves of a few coins carrying tens of thousands of
inscriptions each, written down one row per inscription.

**Bitcoin-kind ord** (`ord.rs` `connect_ord`) packs the same way, with ord's own rules kept:

- A pack whose span lands in one output (not a burn) moves as one row, as on scriptSig ord.
- A pack wholly past the outputs goes to the fee as one: on to the coinbase's value space (ord's
  flotsam), where it lands as one when its span fits a coinbase output, or splits there.
- A split pack: the output (not a burn) that gets the most members keeps it, narrowed to them; every
  other member leaves as a loose inscription and lands exactly as before: in another output, a burn
  output (OP_RETURN, marked burned, each), the fee and the coinbase, or nowhere (lost).
- A pack that would land whole in a burn output splits instead, so each member is marked burned.
- A new inscription's curse and reinscription mark ask what sits at its place, packed members
  included: by that place's `rel`, two member rows at most (`ord::seen_at`). The first one there is
  the one that came first (ord's `inscribed_offsets`): the earlier input; from one input, the carried
  before the revealed; among the carried at one place, the lowest id.
- Packs form when at least 1,000 carried inscriptions land in one output, the coinbase's outputs
  included. Riders see members only while loose, as on scriptSig ord (LTC-20 transfers act on a
  transfer inscription's first move, and a member has always moved at least once).
- The block's move lines (`P`, `F`, `M`, `B`, `X`, `U`) are hashed as they come; the hash is the same
  as of them all as one string, so per-inscription blocks keep their `ord.v1.block` rows.

**Heights** (`arcade_chain::params::ORD_PACKS_FROM`, placed 2026-12-21 so that nothing the ARCADE
testnet lists or waits on changes form):

| Chain | From | Why there |
|---|---|---|
| Litecoin | 2,420,000 | its ord index's first segment (first inscription 2,424,429); no ord segment listed |
| Litecoin testnet | 2,740,000 | first segment past what is listed (to 2,739,999) |
| Bitcoin | 760,000 | its ord index's first segment (inscription #0 at 767,430) |
| Bitcoin testnet4 | 160,000 | its ord index's first segment |
| Junkcoin | 1,150,000 | its ord index's first segment (Taproot from 1,155,000) |
| Dogecoin testnet | 68,100,000 | its ord index's first segment; nothing listed |
| Pepecoin | 1,370,000 | ahead of the tip (1,344,603) by about two weeks |
| Pepecoin testnet | 1,630,000 | ahead of the tip (1,601,119) |
| DigiByte | 24,860,000 | ahead of the tip (24,777,730; 15-second blocks) |
| DigiByte testnet | 920,000 | ahead of the tip (833,860) |
| Flopcoin | 1,010,000 | ahead of the tip (979,888) |
| Shibacoin | 1,030,000 | ahead of the tip (1,007,874) |
| Wojak | 290,000 | ahead of the tip (266,168) |
| Luckycoin | 1,260,000 | ahead of the tip (1,234,921 on 2026-12-23) |
| Bellscoin | 1,400,000 | ahead of its tip as last seen (about 1,370,000) |
| Dogecoin | 5,780,000 | unchanged (rules version 9) |

The Bitcoin-kind chains (and Dogecoin's testnet) start packed from the beginning of their ord index,
so the piles already inscribed are packed too. An arcade that built one of those ord indexes with an
older release gets the operator's note above ("remove and add the inscription index") and seals none of
its ord segments from the height until it does. The chains whose ord indexes are listed and widely
built start ahead of their tips, so nobody rebuilds anything.

**The ARCADE chain lists them from rules version 12** (`params::rules_v12`,
`arcade_chain::params::ord_packs_rules`; `RULES_KNOWN = 12`). Releases before this one know 11 at most
and stop at version 12's first block. Until then they and this release share one chain, and they take an
ord entry of these chains at any height, so this one takes it too (a refusal would split the chain
between releases). What changes is what an arcade with packs does and what holds from version 12:

- **Before version 12** it neither offers nor attests an ord segment that reaches a chain's pack height
  (`segment::ord_rows_wait`).
- **From version 12** an entry offered before it that reaches the pack height can't be confirmed any
  more, and a listing of one gives way to an entry of the same heights offered since, whether or not
  someone holds it: its rows may be one for each inscription, which no arcade with packs can make or
  check. The same bytes may be offered again from then on. The line goes on from where its listed
  segments end.

Dogecoin's entries stay refused below version 9, as in every release.

- **Testnet:** from ARCADE block **24,000** (`params::RULES_V12_HEIGHT`; first set at 25,000, moved
  to 24,000 in v0.1.246 on 2026-12-26).
- **Mainnet:** not scheduled here. A mainnet that starts at a later rules version (the launch
  branches start it at 11 from block 0) should start at 12, so every chain's packed ord segments
  can be listed there from the start.
