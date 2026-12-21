# Dogecraft on Dogecoin

Arcade keeps an index for Dogecraft (the on-chain Minecraft-style game on Dogecoin): its saves, its crates, their
openings, a crate market and its 1% fee. It rides in the maps add-on (`maps.dogecraft.v1.*` tables), so turning it on
doesn't rebuild ord. Code: `crates/arcade-ledger/src/dogecraft.rs`; reads: `explorer.dogecraft*` (docs/API.md), open to
a light client that proved its @handle, like the other index reads.

All documents are JSON inscriptions with `"p": "dogecraft"`.

## Constants (Dogecoin main)

- Creator: `DFfG4T1xqjPFh6rNc3wdJhjp4BTTw8rsDN`.
- Saves are read from block 6,500,000; crates from 6,508,000.
- Market fee: at least 1% of the price (rounded up) and 0.01 DOGE.
- A chain whose net ends in `reg` takes its creator from `ARCADE_DOGECRAFT_CREATOR`, from block 0 (tests).

## Saves (`op: "save"`)

A map's save counts when it was made to the address that holds the map's claim now, after the claim last moved, and is
held by that address still; the highest `rev`, then the newest. A map sold starts afresh. Saves inscribed before the
index came are filled in from the ord rows the first time it runs (`saves_complete` says when that is done).

## Crates

- A crate is any inscription first sent to the creator from the crates block on.
- `op: "crates"` by the creator names the crates (`items: [{id, n, kind, tier}]`); the first list naming a crate wins.
  `test: true` lists count until the first real list, after which test crates don't count (`real: false`).
- `op: "open"` (a receipt) by the crate's holder, made to that holder, with the crate's `n`: the first one counts.
  Not the creator; not while it is listed or owes a market fee. A supply crate's supplies count (`mapOk`) when its
  opener holds the named map's claim. A character crate's character is rolled from the crate, the receipt and the
  receipt's block hash, as the game does.
- `op: "list"` by the holder, made to the holder: `price`, `fee` (koinu), `psbt`. The offer spends the crate's coin as
  input 1 (the crate alone at its start) and pays the seller output 1, signed SIGHASH_SINGLE|ANYONECANPAY; it is checked
  when listed. An opened supply crate can't be listed.
- A sale is the crate's coin spent by its live listing's signature. The buyer is expected to lay it out as: input 0 a
  buyer's coin worth more than the seller's payment, input 1 the crate, outputs 0 the rest of input 0 back to the buyer,
  1 the seller's payment, 2 the crate, 3 the market fee to the creator, then change; so the crate lands at the start of
  output 2. What reaches the creator (other than output 1) pays the fee; what is short is owed (`feeOwed`), and the
  crate can't be opened or listed until a later move of it to its holder pays the creator the rest.
- Any other move of a listed crate ends its listing (delisting is sending it to oneself).

## The crate mint

The creator sells crates straight from the creator address with offers signed in advance, put in a crate list:

```json
{"p":"dogecraft","op":"crates","v":1,"test":true,"mint":{"to":"<the creator>"},
 "crates":[{"id":"<id>i0","n":"00001","kind":"supply","tier":1,"price":500000000,"psbt":"<offer>"}]}
```

- An offer is a listing's offer with the creator as seller: input 1 the crate's coin (alone at its start, on the
  creator's address), output 1 paying the creator at least `price`, input 1 signed SIGHASH_SINGLE|ANYONECANPAY. Its
  previous transaction may be left out (about 500 bytes a crate). A list may be up to 512 KB.
- The newest counted list's offer for a crate counts. It is dead as soon as the coin moves any other way (the
  creator cancels or reprices by moving the crate, then lists it again).
- A mint is the crate's coin spent by its offer's signature: a sale from the creator (`mint: true`), with no market
  fee owed. The buyer lays it out as a market buy without the fee output: input 0 a buyer's coin worth more than the
  price, input 1 the crate; outputs 0 the rest of input 0, 1 the creator's payment, 2 the crate, then change.
- `explorer.dogecraft_mint`: each tier's price, how many are left and how many there were. `explorer.dogecraft_pick`:
  a free crate of a tier, at random, with its offer. A crate is free while its offer is live and no transaction in
  the arcade's mempool spends its coin. Nothing is reserved: whoever's mint reaches the mempool first has the crate.
- Crates and lists made before an arcade kept this index are filled in from the ord rows, with the saves.
