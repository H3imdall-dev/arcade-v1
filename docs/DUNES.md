# Dunes (Dogecoin)

Dunes are Dogecoin's runes-style tokens. A transaction carries a *dunestone*: its first output whose script is
`OP_RETURN` followed by a push of exactly `"D"`. The pushes after it, joined together, are the payload. A dunestone
can etch a new dune, mint one, and move balances between the transaction's outputs. Balances live on coins.

This arcade's **Dunes** index (`dune.v1`, `crates/arcade-ledger/src/dunes.rs`) reads them on Dogecoin from block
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
steps of 2,100,000 blocks (the reference's `SUBSIDY_HALVING_INTERVAL × 10`). A dune id is `BLOCK:TX`
(`height << 16 | tx index`).

## Tables (keys start with the chain number)

| Table | Key | Value |
|---|---|---|
| `dune.v1.meta` | dune id | the entry: name, spacers, symbol, divisibility, premine, terms, supply, burned, mints, number, block |
| `dune.v1.name` | name | dune id (names are unique) |
| `dune.v1.num` | etch number | dune id (the list in etch order) |
| `dune.v1.out` | `txid \| vout` | the coin's balances, `(id, amount)` pairs sorted by id |
| `dune.v1.hold` | `id \| txid \| vout` | amount (holders per dune) |
| `dune.v1.etch_tx` | txid | dune id |
| `dune.v1.ev` | `height \| tx \| n` | event: kind (etch, mint, transfer, burn, cenotaph), id, amount, txid |
| `dune.v1.by_dune` | `id \| height \| tx \| n` | (points at `ev`) |
| `dune.v1.state` | `count`, `reserved` | counters |

Every write is logged, so a reorg undoes it.

## Bulk build

The index is built in one pass from the stored blocks, right after the ord build, like ord (`impl Bulk`):
- A candidate is a transaction with an `OP_RETURN` whose first element is the push `D`, in any encoding.
- The live table is `dune.v1.out`.
- The pass is slim.

- The coinbase is read too (`Bulk::coinbase`). The reference reads every transaction of a block, and so does the walk:
  a coinbase whose output is a dunestone can etch (dune `BLOCK:0`), which takes a dune number and, without a name, a
  reserved name. A candidate coinbase is carried in the stream and handed over at position 0. Indexes that don't ask
  for it (ord) get the stream they always got.

A bulk build and a block-by-block walk write the same rows, journal records and state, byte for byte
(`tests/dunes_chain.rs`, with an etching in a coinbase among its blocks).

## Journal family and the catalog

Dunes journals are family **14** (`journal::DUNES`, `segment::FAMILY_DUNES`). An arcade seals them and keeps the
segments as for any journal family.

The catalog takes family 14 only from rules version **10** (`params::RULES_DUNES`, `params::dunes_listed`). That
version is scheduled on no network yet, so dune segments are sealed and kept here, unlisted and unpaid. Version 9 is
ord packs. Listing switches on with a rules version that names its height; no rebuild is needed.

## Coins holding dunes stay out of plain sends

On Dogecoin, `ordsafe::verdicts` also asks the dunes index (`dune_verdicts`) and keeps the most careful answer. A coin
is held back from ordinary sends, swaps and picks when:

1. **It holds dunes** (a `dune.v1.out` row).
2. **It comes from a waiting transaction that may carry dunes**: one with a dunestone, or one spending a coin that
   holds dunes.
3. **The index is kept but hasn't read the coin's block** (a coin from 5,084,000 on): held whatever its size.

Where the index isn't kept at all, a coin nobody can check follows the inscriptions' size rule (held at 0.01 or less).
Dune coins carry 0.001 DOGE, so they stay held. An arcade without the index can ask one that has it
(`explorer.dune_outpoints`).

Coin control marks such coins "dunes · locked". Only `dunes.send` spends them.

## Commands

| Command | Who | What |
|---|---|---|
| `explorer.dunes` | public | Dunes, newest first, a page at a time; `q` finds by name or `BLOCK:TX` |
| `explorer.dune` | public | One dune: entry, mint terms (open or closed, and why), holders, etching inscription |
| `explorer.dune_holders` | public | The coins holding a dune, with owners and amounts |
| `explorer.dune_events` | public | A dune's activity, newest first |
| `explorer.dune_outpoints` | public | Which outpoints hold dunes, as this arcade knows |
| `explorer.address` | public | Also `dunes`: the address's balances, and `dunes_indexed_to` |
| `explorer.tx` | public | Also the decoded `dunestone` and each output's dunes |
| `dunes.send` | local | Send a dune (below) |
| `dunes.sends` | read | This wallet's dune sends: pending, confirmed or not seen |

## Sending (`dunes.send`)

`dunes.send {dune, to, amount | recipients: [{to, amount}], all?, send?}` sends from this wallet. Without `send`, it
only builds the transaction and previews it.

The transaction uses the same layout as `dunes-cli`'s multi-send:

| Output | What |
|---|---|
| 0 | `OP_RETURN "D" <payload>`, value 0. The payload is `Pointer = 1`, `Body`, then the edicts sorted by id with delta ids. |
| 1 | The wallet's own address, 100,000 sat. Every dune not sent explicitly comes back here: the rest of this one, and any other dunes on the same coins. |
| 2… | One per recipient, 100,000 sat each, with edict `{id, amount, output}` |
| last | DOGE change |

- **Inputs:** the wallet's coins holding the dune (the fewest that cover the amount, or all of them for `all`), plus
  fee coins that hold no dunes and no inscription. Coins that carry, or may carry, an inscription are left out.
- **Checks before signing:** the payload must read back as built, and the index's own allocation (`apply`) over the
  chosen inputs must show no cenotaph, nothing burned, each recipient exactly its amount, and no dunes on the DOGE
  change. Otherwise the send is refused.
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
