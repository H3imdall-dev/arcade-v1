# Ord inscriptions of any size (Doginals)

`ord.inscribe` writes an ord inscription the way Doginals do. It works on every chain the ord index reads by
scriptSig: Dogecoin, Pepecoin (and its testnet), DigiByte, Flopcoin, Wojakcoin and Shibacoin (`arcade_ledger::ord`
`dialect`, not `Ord`). On Litecoin (and its testnet) it writes the Taproot kind instead (see Litecoin below), and on
Bitcoin testnet4 the same way (Martin, 2026-12-08). Bitcoin itself and its regtest are refused with a reason
(`doginals::TAPROOT_WRITES`): the commit and reveal are built with Litecoin's postage and fee floor, not Bitcoin's.

## How it's written

- The body is cut into **240-byte pieces**. The first reveal's scriptSig starts `"ord"`, *N* (the number of pieces),
  the content type, then pairs (*N*−1, piece 1), (*N*−2, piece 2) … down to (0, the last piece).
- Each reveal carries as many pairs as fit in **1,500 bytes**, then the key's signature and the redeem script
  `<pubkey> OP_CHECKSIGVERIFY OP_2DROP… OP_DROP? OP_TRUE`. That keeps the scriptSig within Dogecoin's 1,650-byte
  relay limit.
- **A commit** from this wallet's coins pays the first reveal's P2SH lock. It pays everything the reveals will spend
  on fees, plus the inscription's coin (postage, 0.001).
  - The commit's coins pass through `ordsafe`, as every send's do, so a coin that holds an inscription is never spent.
  - They are found as `wallet.send` finds them: every address kind of the wallet (Legacy, nested or native SegWit),
    each signed by its own key, change to the wallet's preferred address. A DigiByte wallet receives to native SegWit,
    so its coins are seldom Legacy ones. The reveals are Legacy-key scriptSigs on every chain.
- **Each reveal spends the one before** (its output 0) and passes what's left on to the next one's lock. The last
  reveal pays the postage to the wallet's address, or to `to`. The inscription lands there.
- Nothing comes back from the wallet in between, so every transaction is signed at once.
- **The id** is the first reveal's txid + `i0`, as the ord index (`ord.rs` `start` / `more`) and every Doginals
  explorer show it.

## Litecoin

Litecoin ords live in a Taproot witness, as ord-litecoin reads them (`arcade_ledger::ordwit`). The writer is
`arcade_wallet::ordtap`, and it writes them as ord-litecoin and chikun.market do.

- **A commit** from this wallet's coins (every address kind, through `ordsafe`, as above) pays a P2TR output. Its one
  leaf is `<x-only key> OP_CHECKSIG OP_FALSE OP_IF "ord" 1 <content type> [7 <metaprotocol>] [5 <metadata>…] 0 <body…>
  OP_ENDIF`. Tags are plain one-byte pushes, never OP_1: a push number curses an inscription before the jubilee. The
  body and the metadata go in pushes of up to 520 bytes.
- **One reveal** spends it by that leaf (witness: the Schnorr signature, the leaf script, the control block) and pays
  the postage to the wallet's address, or to `to`. The id is the reveal's txid + `i0`.
- **Size:** Litecoin relays a transaction of at most 400,000 weight units. The whole body is witness data, so one
  reveal takes about 397,000 bytes (397,146 with a short content type). More is refused with the most it takes;
  `ord.inscribe_estimate` gives it as `max_bytes`.
- **Fees:** by the reveal's vsize, never under 1 litoshi a vbyte. Borrowed, at the lenders' estimate (`estimatesmartfee`,
  as a send pays and as chikun.market takes the network's recommended rate); installed, at the chain's rate
  (`coinsend::fee_policy`). The commit pays for its own size.
- **Postage:** chikun.market's 3,000 litoshis (`INSCRIPTION_POSTAGE`), raised to Litecoin's dust limit for the
  output it pays (30,000 litoshis/kB, GetDustThreshold): 5,460 to a Legacy address (this wallet's), 3,300 to Taproot.
  A live reveal paying 3,000 to a Legacy address was refused as dust. Fees follow chikun.market and ord-litecoin.
- **A parent** (ord tag 3): `ord.inscribe` takes `parent`, an inscription this wallet holds alone at the start of its
  coin, on an installed chain. The reveal then has three inputs and two outputs: the lock (worth exactly the postage) to
  the new inscription, the parent's coin back whole to its own address, and a coin of the commit that is the fee. No sat
  of the parent's coin shifts. A child goes to this wallet's own address. Refused with `parent: …` before anything is
  paid. (Runes on the parent's coin, on Bitcoin, are not looked for.)
- **Metadata and metaprotocol:** `ord.inscribe` takes `metadata` (any JSON, written as CBOR, ord tag 5) and
  `metaprotocol` (text, tag 7), on Litecoin only. They change the inscription, so they're part of what makes a
  request "the same" again. Metadata over 520 bytes takes several tag-5 pushes, which ord counts as a repeated
  field: cursed before the jubilee, numbered as any other after it.
- **Stop** before the reveal is out brings the commit's coin back by the key path: the leaf is never shown, so
  nothing is inscribed.
  A reveal the network refused can be stopped the same way once it has been in no pool and no block for 10 minutes
  since it last went out (or was last seen waiting), never counted from when it was signed.

## Stop

`ord.inscribe_cancel` stops an inscription that isn't all out. First it asks the network about the next transaction the journal counts as unsent (the commit, or the next reveal): every one already in a pool or a block is counted as out, never swept away, and when all of them are out the inscription simply finishes. Nothing more is sent after that. The signed transactions are kept as they are (the stop point is `sent`), so a later look can still read their redeem scripts. The coin the last sent transaction locked (the rest of the fees and the postage) is swept back to the account that started the inscription, signed with the key that locked it, whichever account or address type is in use by then; when that account is no longer on this arcade nothing is signed and the job stays as it is. A refund the network hasn't taken is sent again by the background pass, and so is one said to be on its way while no block shows the coin spent (one signed with another key is signed anew). The sweep's scriptSig is nine-byte dummy pushes, the signature and the redeem script, which no ord reader takes as a piece. What is already out still confirms, and the inscription stays unfinished. Asked again with the same bytes, type, chain and address, a stopped inscription is written anew (the stopped one stays in the list).

## Fees

(Doginals; Litecoin's are above.)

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
- A failed send is one of two kinds. A refusal for good (script and consensus checks, dust, a fee under the relay
  minimum, a conflict with another waiting transaction) sets the job's `error`: state `refused`, and the background
  pass leaves it alone; Stop brings its locked coins back, and `ord.inscribe_resume` tries again by hand. Anything
  else (an unreachable lender, a timeout, a parent not there yet) keeps the job going: state `retrying`, the reason in
  its note, tried again after 30 seconds, doubling up to 10 minutes. A send counts as out when the node answers that
  it already holds the transaction (txn-already-in-mempool, already known, already in block chain) or the transaction
  is found in a pool or block; any other answer with "already" in it ("already spent") does not.
- On a borrowed chain the inscriber's sends return once one lender takes them
  (`borrow::broadcast_tx_first`); the other lenders hear them in order from a queue of their own each. Every other
  send asks every lender in turn.
- A borrowed chain's lenders can list a coin a block after it was spent. A commit never spends a coin an earlier
  inscription's commit from here spends. One that waited 10 minutes with none of it in a block, whose coin another
  transaction in a block spent first, is void: "not inscribed", and the same request asked again signs it anew (the
  void one stays in the list).
- "Confirmed" is looked at again until its last transaction is 6 blocks deep (`settled` in the status). It spends
  every piece before it, so it stands for them all. A reorg, or a lender on a short fork, can take a counted piece
  back out: when two looks in a row (2 minutes apart) find the last transaction in no block and no pool, the
  inscription is counted again from its first piece, and the missing ones go out again after 10 minutes from the
  signed bytes kept here. A live Shibacoin GIF was found this way: its last piece had been counted and then left the
  chain, while the job still said "confirmed".

## The Inscribe tab

The window (desktop app and `/ui/`) has an **Inscribe** tab (`dist/inscribe.js`) with three views:

- **Inscribe:** drop or pick files; they're numbered in number order when every name has a number (1, 2, 10), otherwise in the order added.
  - Pick the chain (only Doginals chains and Litecoin installed or borrowed here) and, optionally, another address to send to.
  - **Review** shows files, data and pieces, transactions, fees, postage, the total and what the wallet holds, with a shortfall warning.
  - A second click confirms ("Yes, inscribe 2 files for 0.412 PEPtest").
  - Files go one after another: the next starts once a block holds the previous one's commit, so no row of waiting transactions grows past 25. Files not started yet wait for the window; a started one finishes in the arcade on its own.
- **Jobs:** inscriptions going out, retrying, refused, or not all in blocks yet, with a two-part bar (in blocks, sent) and **Stop** (click twice); a refused one offers "Stop and get the coins back".
- **My inscriptions:** everything inscribed from here, with its state, ID and Copy.
- **View on explorer** (Jobs once the first reveal is out, and My inscriptions) opens the Explorer tab on the inscription's chain at its page (`arcadeExplorer.open`); ← Back returns to where the Explorer was. Until a block holds the first reveal, the ord index may not know it yet.
  - Pictures come from the Explorer once a block holds them, or from the tab's own copy of what it sent. When this arcade's ord index doesn't hold one yet (still being built, or not kept here), `explorer.inscription` asks an arcade keeping it, and the tab says some pictures came from the mesh. On a borrowed chain without an @handle, the mesh doesn't share index data.

`ord.inscribe` answers after the commit and the first reveal; the background pass sends the rest, five at a time. Over a borrowed chain's lenders, sending all 25 at once held the answer for minutes.

## In the Explorer

Every inscription shows by its own type, in the lists and on its page:

- **Pictures** (PNG, JPEG, GIF, WebP, AVIF) as pictures.
- **HTML and SVG** run in a sandboxed frame from `/content/<id>`: an opaque origin, scripts only, no forms, popups or
  top navigation. An SVG runs this way too, since a picture (`<img>`) can't load the parts a recursive SVG names. In
  a list they take turns, nine at a time.
- **Video and audio** play from `/content/<id>` on the inscription's page; a list shows the type and size.
- **Text** (plain, Markdown, JavaScript, CSS, JSON) as text, with its type.
- **PDF, 3D models and other files** show their type and size; ↗ opens the content on its own.

A recursive inscription loads its parts from `/content/<other id>`. That route sends an inscription with a CSP that
lets it load only this arcade's `/content/` (by the name it was asked with, and 127.0.0.1), `data:` and `blob:`. On
a borrowed chain, `/content` asks an arcade on the mesh for a part it doesn't keep (from this computer only).

## For apps

`arcade.inscribe({format: "ord", chain, data, encoding?, contenttype?, to?, note?, metadata?, metaprotocol?})` shows the cost on a card
(transactions, fees, postage, the rounds it takes) and inscribes on Yes, up to 400,000 bytes (5,000,000 on Dogecoin and
its testnet: about 3,500 reveals over about 140 blocks; `ord.inscribe_estimate` with no data answers a chain's
`max_file_bytes`). It answers `{id, txids,
sent, total, state, note}`. `arcade.inscribe({op: "status", id})` follows it (an app window sees only the
inscriptions it started; with no id, all of those), and `arcade.inscribe({op: "estimate", chain, data, encoding?, contenttype?})` gives the price first (no card). An ord inscription names its chain on the card, so it isn't held to the app's own chain.

## Tests

- `ordwrite::doginal_tests`: countdown numbers read back. A 10 kB body on Dogecoin and on Pepecoin testnet is read
  back whole by the ord index's own `start` / `more`, each reveal spending the one before. Every scriptSig fits,
  and the values and fees add up. One-piece bodies work, and long content types are refused.
- `doginals::tests`: the journal's packing, and that the quote follows the writer. Every file type the Inscribe tab
  gives is taken. Litecoin's quote: two transactions, 3,000 postage, the reveal's fee by vsize, the size limit. JSON
  metadata as CBOR (RFC 8949 examples).
- `ordtap::tests`: a 5 kB body with metadata and a metaprotocol on Litecoin and its testnet is read back whole by the
  ord index's own reader, uncursed; the signature checks against the script-path sighash; values and fees add up.
  Libbitcoinconsensus passes the reveal and the key-path sweep, and refuses a reveal of another leaf. The largest
  body fits in 400,000 weight units and one byte more is refused.
- `taproot::tests`: the script-path sighash matches rust-bitcoin's `sighashes_with_script_path` vector; leaf hashes,
  output keys and control blocks match BIP341's wallet vectors.
