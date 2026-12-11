# Dunes (Dogecoin)

Dunes are Dogecoin's runes-style tokens. A transaction carries a *dunestone*: its first output whose script is
`OP_RETURN` followed by a push of exactly `"D"`. The pushes after it, joined together, are the payload. A dunestone
can etch a new dune, mint one, and move balances between the transaction's outputs. Balances live on coins.

This arcade's **Dunes** index (`dune.v2`, `crates/arcade-ledger/src/dunes.rs`) reads them on Dogecoin from block
5,084,000, the first dune height. Turn it on in Chains & Coins, or with `chains.index_add doge dunes`. It does not need
the ord index. With ord kept too, a dune's page names the inscription that etched it.

## Rules: the reference's, quirks included

The parser and allocation follow the reference implementation (ord-with-dunes) exactly, including the places where it
differs from an older port. Each of these changes balances:

| # | Case | What the index does |
|---|---|---|
| R1 | Edict with `output == number of outputs` | Skipped: the out-of-range check comes first, so the "split" branch never runs |
| R2 | Bad or truncated varint | Decoding saturates and never fails; a truncated last integer counts as read |
| R3 | `OP_RETURN` whose next element isn't the push `"D"` | That output is skipped and the next one tried |
| R4 | A candidate output's script doesn't parse | No dunestone at all |
| R5 | Edict id delta overflow | `saturating_add`, then the edict is validated |
| R6 | Edict validity | Height must fit; `height == 0 && index > 0` is invalid; `output > outputs` is invalid; any invalid edict makes a cenotaph |
| R7 | Premine | An edict `{id: 0, amount: premine, output: 1}` is appended |
| R8 | Cenotaph | Flagged, overflowing premine + cap × limit, leftover flags, or an unknown even tag |
| R9 | Mintable | Terms required; within the height window (offset and height bounds); `mints < cap` |
| R10 | Claims | Collected, sorted and deduplicated, then each looked up once |
| R11 | Etching | `premine` = the id-0 edicts' sum; terms dropped on a cenotaph; `number` = dunes so far |
| R12 | Unallocated | On a cenotaph, all burned. Otherwise to `pointer` if in range, else the first non-`OP_RETURN` output, else burned. Anything sent to an `OP_RETURN` is burned. |

Constants: `CLAIM_BIT = 1 << 48`, divisibility at most 38, limit at most `u64::MAX`, spacers at most `0x07FFFFFF`,
`RESERVED = 6402364363415443603228541259936211926`. The minimum name length steps down from block 5,084,000 over 12
steps of 175,000 blocks: 2,100,000 blocks in all, the reference's `SUBSIDY_HALVING_INTERVAL × 10`. It starts at
thirteen letters and loses one a step, sliding evenly within a step; from block 7,183,999 any name is long enough.
A dune id is `BLOCK:TX` (`height << 16 | tx index`). A coinbase is read like any transaction (its dune is `BLOCK:0`).

## Tables (keys start with the chain number)

| Table | Key | Value |
|---|---|---|
| `dune.v2.meta` | dune id | the entry: name, spacers, symbol, divisibility, premine, terms, supply, burned, mints, number, block |
| `dune.v2.name` | name | dune id (names are unique) |
| `dune.v2.num` | etch number | dune id (the list in etch order) |
| `dune.v2.out` | `txid \| vout` | the coin's balances, `(id, amount)` pairs sorted by id |
| `dune.v2.hold` | `id \| txid \| vout` | amount (holders per dune) |
| `dune.v2.etch_tx` | txid | dune id |
| `dune.v2.ev` | `height \| tx \| n` | event: `kind \| id \| txid \| amount [\| vout]` (kind: etch, mint, transfer, burn, cenotaph; `vout` on a transfer only) |
| `dune.v2.by_dune` | `id \| !height \| !tx \| !n` | (points at `ev`; each number's bits are flipped, so a dune's newest event comes first) |
| `dune.v2.stat` | dune id | `holders \| events`: the coins holding it, and its `by_dune` rows |
| `dune.v2.state` | `count`, `reserved` | counters |

Every write is logged, so a reorg undoes it (`tests/dunes_chain.rs` undoes and redoes a run of blocks with etchings,
mints, a transfer, a cenotaph and a burn, comparing every row at every step).

## Events, and what a transaction costs

An event is written for:

- an **etching** (amount: the premine) and a **mint** (amount: what was minted);
- a **transfer**: each amount an edict put on an output, with that output. This includes where a mint and a premine
  land;
- a **burn**, per dune burned; and a **cenotaph** (no dune: it has no `by_dune` row).

A balance that only **passes through** leaves no event: what goes to the pointer or default output without an edict
naming it, and everything a transaction without a dunestone moves. Holders shows where it is now.

That is the difference from the first index (`dune.v1`), which wrote an event and a `by_dune` row for every dune on
every coin spent. A coin can hold any number of dunes, and an unnamed dune costs one small transaction to etch. With
100,000 of them merged on one coin, each 200-byte spend of that coin wrote 200,000 event rows that were kept for
good.

What one transaction can make the index write now, with `K` the dune balances on the coins it spends and `E` its
edicts (each takes at least three bytes of the transaction):

| What | Rows | Kept after the coin moves on? |
|---|---|---|
| The balances move | `K` `hold` rows deleted, up to `K + E` written; one `out` row per coin spent deleted, one per output holding dunes written (`K` pairs in all) | No: they replace the ones deleted |
| Events | at most `E` transfers + one per dune minted + one etching + one cenotaph + one per dune burned, each with its `by_dune` row | Yes |
| Counts | one `stat` row per dune whose number of coins changed or that got an event | No (one row per dune, rewritten) |

So the rows that stay grow with the transaction's own edicts, and with the dunes it burns (a burn also rewrites that
dune's entry, and those balances are gone afterwards). The work of a spend still grows with `K`: a spend of a coin
holding 100,000 dunes deletes and writes 100,000 `hold` rows and a balance row of about a megabyte, and the block's
journal record lists them (about 15 MB for that one spend). That part is the protocol's: the reference keeps a
coin's balances the same way, and the balances have to follow the coin. `tests/dunes_chain.rs` holds the numbers
for a coin with 60 dunes.

## Reading

- A dune's **holder count** and **event count** are read from `stat`; nothing is counted when a page is asked for.
  Holders are coins: an address with three coins of a dune counts three times.
- **Activity** is read newest first from a seek into `by_dune`, 200 rows a page at most.
- **Holders** are read in coin order, 500 a page at most.
- An `offset` skips at most 10,000 rows; past that the answer has no rows. A deeper page is read from the last row
  seen (`dunes::events_before`, `dunes::holders_after`), which costs the same at any depth. An event row carries
  `height`, `tx_index` and `n` for that.
- The **list** reads 200 dunes a page at most, each by its number.

## Version 2

`dune.v2` replaced `dune.v1` on 2026-12-07, three days after the first index went out. The rows changed (events,
the `by_dune` key, `stat`), and a bulk build now reads coinbases, so an index built under the old name is not
carried over. An arcade that ran `dune.v1`:

1. builds `dune.v2` from block 5,084,000 again, by itself (in bulk where it keeps every block);
2. first forgets the journals of family 14 the old index wrote, and removes that family's sealed and open segments
   (they hold the old rows; family 14 is listed and registered nowhere, so nobody counts on them);
3. deletes the `dune.v1.*` rows in the background.

Until the new index has caught up, dune balances come from another arcade, and coins made since block 5,084,000
are held back from plain sends, as while any index catches up (below).

## Bulk build

The index is built in one pass from the stored blocks, right after the ord build, like ord (`impl Bulk`):
- A candidate is a transaction with an `OP_RETURN` whose first element is the push `D`, in any encoding.
- The live table is `dune.v2.out`.
- The pass is slim.
- With ord on the same chain, a read shared with the address build writes ord's stream, whichever index was added
  first; the dunes build then reads the blocks from 5,084,000 itself. A build of one that fails, or is asked for by
  hand, leaves the other's as it was.
- The coinbase is read too (`Bulk::coinbase`). The reference reads every transaction of a block, and so does the walk:
  a coinbase whose output is a dunestone can etch (dune `BLOCK:0`), which takes a dune number and, without a name, a
  reserved name. A candidate coinbase is carried in the stream and handed over at position 0. Indexes that don't ask
  for it (ord) get the stream they always got.

A bulk build and a block-by-block walk write the same rows, journal records and state, byte for byte
(`tests/dunes_chain.rs`, with an etching in a coinbase among its blocks).

## Journal family and the catalog

Dunes journals are family **14** (`journal::DUNES`, `segment::FAMILY_DUNES`). An arcade seals them and keeps the
segments as for any journal family.

The catalog takes family 14 only from rules version **10** (`params::RULES_DUNES`, `params::dunes_listed`), the
version that also brings arc roots (docs/ARC-ROOTS.md). Before it, dune segments are sealed and kept here, unlisted and
unpaid. Listing switches on at the height a network schedules version 10 at (the testnet: block 15,000); no rebuild is needed: the segments
sealed before it are offered, attested and registered from then on as any family's.

Until then a dunes segment is named nowhere outside this arcade. It has no catalog entry, it is in no registration
batch, and at a network's genesis it is left out of the entries and of the one commit (`arcgenesis::take_part`): a
commit naming a segment that isn't on the list would have the owner's whole batch struck.

## Coins holding dunes stay out of plain sends

On Dogecoin, `ordsafe::views` also asks the dunes index (`dune_views`) and keeps the most careful answer. For each
coin (`ordsafe::dune_view`):

1. **This arcade's own word stands.** A coin its Dunes index has read (an `out` row or none), or a waiting
   transaction it can see (one with a dunestone, or spending a coin that holds dunes, makes coins that hold dunes).
2. **"Holds dunes" is believed from any one arcade** keeping the index (`explorer.dune_outpoints`), and when arcades
   disagree: the coin stays out.
3. **"Holds none" from the mesh** is never taken where the Dunes index is kept here (this arcade waits for its own
   index). Where it isn't kept, it frees a coin only from two independent arcades that agree.
4. **A coin nobody could check** follows the inscriptions' size rule: dunes sit on coins of 0.001 DOGE, so a coin of
   0.01 or less stays out, and a bigger one is spent with a caution in the send's preview (grey: nobody could tell,
   with how far the index here has read; yellow: one arcade said it holds none). A bigger coin that does hold dunes
   and that nobody could check can so go out in a plain send: the price of not freezing a wallet while the index builds.

Coin control shows "dunes · locked" for a coin holding dunes and "may hold dunes · locked" (status `dunes_unchecked`)
for a small coin nobody could check. A `wallet.send` that comes up short says how many coins are kept back for dunes
and where the index stands ("the Dunes index here has read to block X of Y"). Only `dunes.send` spends a coin holding
dunes.

The mesh is asked once a call, never about a coin whose answer couldn't change anything (a small coin where the index
is kept here), and what was heard, "nobody could tell" included, is kept 5 minutes per coin. The walk back through
waiting transactions works each one out once and reads at most 20,000 a call; past that a coin is unknown.

`ord.send` sends an inscription's coin whole. When that coin also holds dunes it is refused, naming them, unless
`with_dunes: true` (the desktop has no button for that yet); when nobody could check the coin, the preview says so. A
swap doesn't lock such a coin.

## Commands

| Command | Who | What |
|---|---|---|
| `explorer.dunes` | public | Dunes, newest first, a page at a time; `q` finds by name or `BLOCK:TX` |
| `explorer.dune` | public | One dune: entry, mint terms (open or closed, and why), holders, etching inscription |
| `explorer.dune_holders` | public | The coins holding a dune, with owners and amounts (500 a page, `offset` up to 10,000) |
| `explorer.dune_events` | public | A dune's activity, newest first (200 a page, `offset` up to 10,000): etchings, mints, transfers by edict, burns |
| `explorer.dune_outpoints` | public | Which outpoints hold dunes, as this arcade knows |
| `explorer.address` | public | Also `dunes`: the address's balances, and `dunes_indexed_to` |
| `explorer.tx` | public | Also the decoded `dunestone` and each output's dunes |
| `dunes.send` | local | Send a dune (below) |
| `dunes.sends` | read | This wallet's dune sends: pending, confirmed or not seen |

## Sending (`dunes.send`)

`dunes.send {dune, to, amount | recipients: [{to, amount}], all?, send?, client_ref?}` sends from this wallet. Without `send`, it
only builds the transaction and previews it.

The transaction uses the same layout as `dunes-cli`'s multi-send:

| Output | What |
|---|---|
| 0 | `OP_RETURN "D" <payload>`, value 0. The payload is `Pointer = 1`, `Body`, then the edicts sorted by id with delta ids. |
| 1 | The wallet's own address, 100,000 sat. Every dune not sent explicitly comes back here: the rest of this one, and any other dunes on the same coins. |
| 2… | One per recipient, 100,000 sat each, with edict `{id, amount, output}` |
| last | DOGE change |

- **How many recipients:** the dunestone's script must fit the 83 bytes Dogecoin nodes relay for an OP_RETURN output
  (the whole script). 20 fit when the amounts are short, about 10 when each is like 12.5 of a dune with 8 decimals,
  fewer for longer amounts. A list that doesn't fit is refused before anything is signed, saying how many do.
- **Inputs:** the wallet's coins holding the dune (the fewest that cover the amount, or all of them for `all`), plus
  fee coins that hold no dunes and no inscription. A coin holding the dune is left out, and listed in `left_out` with
  why, when it carries or may carry an inscription, is frozen in coin control, is spent by a waiting transaction, or
  isn't read by the index yet.
- **Checks before broadcast:** the payload must read back as built; output 0 is the dunestone, output 1 pays this
  wallet's own script, outputs 2… pay the recipients' scripts in order, the change comes back to the wallet; and the
  index's own allocation (`apply`) over the chosen inputs must show no cenotaph, nothing burned, each recipient
  exactly its amount, and no dunes on the DOGE change. Otherwise the send is refused.
- **Retries:** with `client_ref`, asking again answers the first send and signs nothing (as other sends).
- **After broadcast:** all of a waiting send's outputs count as holding dunes until the index reads its block.

## Screens

- **Explorer.** Tokens has a **DRC-20 | Dunes** switch on Dogecoin, which leads to:
  - the dunes list, with a find box;
  - a dune's page, with Holders and Activity tabs;
  - dunes on address and transaction pages, and on the overview.
- **Wallet.** Tokens has **DRC-20 | Dunes** sub-tabs on Dogecoin. Each dune row opens the Explorer and has a **Send**
  button, and the Send panel lists the wallet's dunes as assets. While this arcade's index is catching up, balances
  come from an arcade on the mesh whose index has read further.
- **Chains & Coins.** The Dunes box can be ticked on Dogecoin. Its status shows the "Index init · dunes" and "Dunes"
  stages.
