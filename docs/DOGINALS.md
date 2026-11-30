# Ord inscriptions of any size (Doginals)

`ord.inscribe` writes an ord inscription the way Doginals do. It works on every chain the ord index reads by
scriptSig: Dogecoin, Pepecoin (and its testnet), DigiByte, Flopcoin, Wojakcoin and Shibacoin (`arcade_ledger::ord`
`dialect`, not `Ord`). Litecoin and Bitcoin ords live in Taproot witnesses; they're a later writer.

## How it's written

- The body is cut into **240-byte pieces**. The first reveal's scriptSig starts `"ord"`, *N* (the number of pieces),
  the content type, then pairs (*N*−1, piece 1), (*N*−2, piece 2) … down to (0, the last piece).
- Each reveal carries as many pairs as fit in **1,500 bytes**, then the key's signature and the redeem script
  `<pubkey> OP_CHECKSIGVERIFY OP_2DROP… OP_DROP? OP_TRUE`. That keeps the scriptSig within Dogecoin's 1,650-byte
  relay limit.
- **A commit** from this wallet's coins pays the first reveal's P2SH lock. It pays everything the reveals will spend
  on fees, plus the inscription's coin (postage, 0.001).
  - The commit's coins pass through `ordsafe`, as every send's do, so a coin that holds an inscription is never spent.
- **Each reveal spends the one before** (its output 0) and passes what's left on to the next one's lock. The last
  reveal pays the postage to the wallet's address, or to `to`. The inscription lands there.
- Nothing comes back from the wallet in between, so every transaction is signed at once.
- **The id** is the first reveal's txid + `i0`, as the ord index (`ord.rs` `start` / `more`) and every Doginals
  explorer show it.

## Fees

- **Each reveal** pays its own size at the chain's rate (`coinsend::fee_policy`). On the Dogecoin family that's per
  started kB, and the last reveal pays 0.01 more for its soft-dust postage.
- **The commit** pays for its own size.
- `ord.inscribe_estimate` gives the same figures before anything is signed: pieces, reveals, transactions, fee,
  postage, total, and the rounds of 25 it goes out in.

## Sending

- Every signed transaction is written down before the first one goes out (`dogiraw:`, commit first). A journal
  (`dogij:`) keeps how many are out.
- They go out in order, as far as the mempool chain allows (`chainlimit`, 25 waiting in a row). A thread sends the
  rest every 15 seconds as blocks take the earlier ones, and after a restart too. Nothing is signed again.
- The commit has to go out at once: until it does, the coins it spends still look free to the wallet. With 25
  already waiting, `ord.inscribe` refuses and says to try after the next block.
- The same bytes, content type, chain and address asked again finish the same inscription; they never pay twice.
  `client_ref` works as on every signing command.
- A refused transaction stops the inscription with the reason (`ord.inscribe_status`), and `ord.inscribe_resume`
  tries again.

## For apps

`arcade.inscribe({format: "ord", chain, data, encoding?, contenttype?, to?, note?})` shows the cost on a card
(transactions, fees, postage, the rounds it takes) and inscribes on Yes, up to 400,000 bytes. It answers `{id, txids,
sent, total, state, note}`. `arcade.inscribe({op: "status", id})` follows it, and `arcade.inscribe({op: "estimate", chain, data, encoding?, contenttype?})` gives the price first (no card). An ord inscription names its chain on the card, so it isn't held to the app's own chain.

## Tests

- `ordwrite::doginal_tests`: countdown numbers read back. A 10 kB body on Dogecoin and on Pepecoin testnet is read
  back whole by the ord index's own `start` / `more`, each reveal spending the one before. Every scriptSig fits,
  and the values and fees add up. One-piece bodies work, and long content types are refused.
- `doginals::tests`: the journal's packing, and that the quote follows the writer.
