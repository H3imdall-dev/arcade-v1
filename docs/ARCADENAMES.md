# .arcade names on the ARCADE chain

**Status: ARCADE testnet only, while it is tried.** Mainnet arcades read none of it (`arcade_ledger::arcnames::runs_on`).
Code: `crates/arcade-ledger/src/arcnames.rs` (the index), `crates/arcaded/src/arcnamesvc.rs` (the wallet's commands).

The coin chains have ord inscriptions and dns names (`x.doge`, `x.dgb`); the ARCADE chain has neither, but its
transactions carry data. A `.arcade` name is the same dns inscription the coin chains use, carried in an ARCADE
transaction, and held and sent the way an ord inscription is.

## Items

An **item** is an inscription on the ARCADE chain: an output of a transaction.

| Kind | Output | Size | Used for |
| --- | --- | --- | --- |
| inline | `OP_RETURN <"ains" ‖ 0x01 ‖ type length (1 byte) ‖ content type ‖ body>` | body ≤ 1,000 bytes | names, site records, small text |
| blob | a blob record, `OP_RETURN "ablb" ‖ root ‖ length ‖ class ‖ encoding ‖ type` (docs/ARCADECHAIN.md §15) | ≤ 4 MB | pages, pictures, scripts |

- **Ids** are `<txid>i<n>`, n counting the transaction's item outputs (both kinds) in output order. They look like ord
  ids, so a site record's `{"id"}` pages, `/content/<id>` and recursion work the same on every chain.
- **Inline items are read from the transaction itself**, which every arcade has. Blob bytes can be trimmed from an
  arcade's store, so nothing the index decides depends on them; `/content/<id>` fetches a blob item's bytes from linked
  arcades as `/content/<blob id>` does.

## Holding and sending

- A transaction's inline items sit on its **first output that isn't an OP_RETURN** (its item coin). Whoever can spend
  that coin holds them.
- A transaction that spends an item coin carries every item on it to **its own first such output** (inputs in order).
  With no such output, they are held by nobody from then on.
- Blob items are held by nobody: a page or picture needs no holder, and the change of a blob transaction stays free.
- **No send spends an item coin except `arcade.name_send`.** Every coin list goes through one check
  (`ordsafe::item_verdicts`, behind `keep_free`: `wallet.send`, blob publishes, swaps, messages, coin control, the
  ledger's own coins; `arcsvc::waiting_outputs` for waiting ones). Before 2026-12-06 only the ledger's list knew.
- **When the names index can't speak for a coin** (ARCADE only borrowed, or this arcade's copy not yet at the coin's
  block), a coin of 0.01 ARCADE or less stays out of sends and a bigger one goes with a grey caution, as coins with
  unread inscriptions do on the coin chains. A borrowed wallet holding only small coins sends once its own copy has
  caught up.
- `arcade.name_send` moves exactly the name: its coin is input 0 and that coin's value goes to output 0. It refuses a
  coin worth more than a name's coin (DUST, 0.001) or carrying any other item, since the whole coin goes to the new
  holder.

So a name is sent, sold or traded by sending its coin, as an ord name is; each name is its own asset, and an operator
runs more sites by holding more names.

## Names

- A claim is `{"p":"dns","op":"reg","name":"frog.arcade"}` (application/json) or the text `frog.arcade` (text/plain),
  read by the coin chains' strict rule (`names::normalise("spec")`): one label, then `.arcade`, lowercased.
- **ASCII only.** A claim or a record whose name holds any other character is no claim and no record: lowercasing
  other letters depends on the Unicode tables a toolchain ships, and every arcade must read the same names.
- **The first claim in chain order wins, for good**: of two in one block the one in the earlier transaction, of two in
  one transaction the one in the earlier output. Later claims of the same name are kept as items and mean nothing.
- **Holder**: whoever holds the winning claim's item now.

## Sites

- A site record is the coin chains' `{"p":"mesh","name","pages"}` (arcade_ledger::sites), inline, of a `.arcade` name.
- **It counts when its maker held the name when it was made**; of those, the newest is the site. The maker is the
  address the transaction's first input spent from (only its key can sign that); the holder is read at that point in
  chain order, after the transaction's own coins moved. Where the record's coin sits means nothing, so a record paid
  to the holder's address by someone else is no site (before 2026-12-06 it was: review of PR 98).
- Decided once, when the block is read: sending a name sends its site, the new holder's next record replaces it, and
  the old holder's later records count for nothing. A record that doesn't count is kept as an item and nowhere else.
- The index is `arcnames.v2` (tables `sites.an2.*`): an arcade that tried v1 reads the chain again under this rule.
  With launches and mints it is `arcnames.v3` (tables `sites.an3.*`), read once more from the start.
- Pages are as on any chain: MeshText, `{"html"}`, `{"id"}` (an item or any chain's inscription), `{"app"}` (an App
  Store app door), `{"mirror"}` (below).
- `"chains": ["arctest", "peptest"]` lists the chains its pages load content from; the Browser marks any other in red.

## Launches and mints

The rules are in `arcade_ledger::launchpad` (pure functions), the same on every chain; the site kit's
docs/PIPELINE.md §2 explains them for makers.

- A **launch** `{"p":"launch","v":1,"c","items","supply","price","pay","per"?,"start"?,"end"?,"slots"?,"sigs"?}`
  counts when its maker (the address its first input spent from, as for a site record) is the manifest's maker
  (`m`), and it is the first such launch of the manifest. Where its first output goes doesn't matter: anybody can
  send a launch to the maker's address. The index is `arcnames.v4` (tables `sites.an4.*`) since this rule (2026-12-07).
- A **mint** `{"p":"mint","l"}` counts when the block is in the launch's window, items are left, its holder is under
  `per`, and the transaction pays `price` to `pay` (not counting the mint's own coin). Other fields are ignored: on
  coin chains proposal.send adds `"r"` (a few hex bytes) so a wallet's second mint isn't the same inscription again.
- **Which item:** one of those not minted yet, picked by sha256(block hash ‖ mint txid), internal byte order. The
  index keeps a virtual list (a Fisher-Yates step per mint, undo-logged): position j holds item j until written.
  `mints()` lists item numbers; `not_minted()` a few of those left.
- **Selling out:** `arcade.mint` answers `waiting` (this launch's mints in the pool) and `left`, and refuses to build
  when minted + waiting reach the supply. The Browser shows red when waiting ≥ left.
- **Slots** (docs/LAUNCH-SLOTS.md): with `slots`, a mint counts only when it spends one of the launch's slot coins,
  so a late mint is a double spend that never pays.
- **Coin chains** (peptest, dgbtest, ltctest, dogetest; `arcade_ledger::ordlaunch`): the same JSON as ord
  inscriptions, replayed in inscription order when asked (one replay per tip). Creator = output 0 of the last
  reveal (a mint's holder); maker = the address the commit's first input spent from; the launch's maker must be the
  manifest's (not its creator: anybody can inscribe to an address); the mint's last reveal pays `price` to `pay` outside output 0.
  `arcade.launch_info {chain}` and `arcade.mint_of {chain}` read them. Building a paying mint there waits for the
  inscriber to take a payment output; slots are ARCADE-only.

### Proposals from a page

A site page can't pay or sign. It posts a proposal to the Browser (the site kit's PARTS.md "Proposals"):
`{arcade:"propose", v:1, seq, kind:"mint", chain, launch}` or `{..., kind:"pay", chain, to, amount}`.

- The Browser takes it only from the frame it shows, one at a time, and drops it when it goes elsewhere.
- It shows a review card in its own side panel, never in the page. The arcade builds the card from the chain
  (`proposal.review`): who asks (name, chain, holder), each output in plain words, the fee, what you get.
- Checks are trust colours. Green: checked (pays the launch's price to its payee, items left, under `per`).
  Yellow: can't check here, or the site's record doesn't name that launch or payee. Red: it would pay but not count
  (sold out, waiting >= left, window shut, at `per`, underpaid, a coin carrying an item spent).
- Send wakes 1 second after the card shows. `proposal.send` builds and checks again, refuses red, and signs with
  this wallet's key for that chain. Coins carrying an item or inscription are never spent.
- The page hears back only `{ok:true, txid}` or `{ok:false, error}`: never an address or a balance.
- Mints: ARCADE testnet, and free mints on the coin testnets (through the inscriber). A priced mint on a coin chain
  is shown yellow and can't be sent yet. Pays: any chain this wallet sends on.
- The Mint panel stays as the fallback for ARCADE testnet launches.

## Live mirrors

`{"mirror": {"url": "https://arcade-nodes.com/"}, "id": "<inscribed copy>"}`: the viewer's own arcade fetches the
live page (https only; 1.5 s to connect, 5 s to answer, 8 MB at most; no cookies, no redirects, nothing of the
viewer's sent), keeps its links inside `/site/<chain>/<name>`, and serves it marked as live web, not on chain. When it
doesn't answer (and for a minute after), the inscribed `id` is served instead. On a record's `/`, the mirror covers
every path: each is fetched live, else the record's own page for that path. Arcades without mirrors show `id`.

- **Public hosts only.** A mirror's host is a name with a dot (or a public address): not `localhost`, a `.local` /
  `.lan` / `.internal` name, or an address of this computer or a private network, however written
  (`sites::public_host`). When the fetch connects, every address the name resolves to must be public too
  (`sites::public_ip`: no loopback, private, link-local, carrier NAT, unique-local; `namesites::mirror_resolve`), so a
  record can't make arcades knock on the networks they sit in.
- **Only after a click.** The Browser shows a line naming the host and a button; `explorer.browse_live` (this
  computer's window only) then lets the arcade fetch that host for 10 minutes. Until then `/site/...` serves the
  inscribed copy, whoever links or redirects there: the mirror's host never learns of a viewer who didn't ask.

## Commands

| Command | Does |
| --- | --- |
| `arcade.name_claim {name, send?}` | claim a name (refused when taken, or being claimed in the pool) |
| `arcade.site_publish {name, pages, chains?, send?}` | a site record, from the wallet holding the name |
| `arcade.inscribe {content_type, text \| hex, send?}` | any inline item |
| `arcade.name_send {name, to, send?}` | send a name: its coin, which must hold the name and nothing else |
| `arcade.names {address?}` · `arcade.item {id}` | read |
| `arcade.launch {manifest, items, supply, price, pay?, per?, start?, end?, slots?, send?}` | open minting (slots: three transactions) |
| `arcade.mint {launch, send?}` | mint one item, picked by the block; answers `left`, `waiting` |
| `arcade.launch_info {launch \| manifest, from?, chain?}` · `arcade.mint_of {id, chain?}` | read, on ARCADE or a coin testnet |
| `proposal.review {chain, kind, launch? \| to + amount?, site?, site_chain?}` · `proposal.send {..., client_ref?}` | a page's proposal: the review card, then send |

The four that sign take `client_ref` (a retry with the same one answers with the first send, never signing twice).

Pages bigger than 1,000 bytes are blobs: `arc.blob_publish` (class Permanent or Release), then name the blob item
`<txid>i0` in the record. Without `send`, each command answers with the transaction it would send.

## Open before mainnet

- Whether names are held back in block 0 (project names), and whether `.arcade` claims cost more than a transaction.
- Moving the index's tables to a journal family of their own so the catalog can confirm them (ARCADECHAIN.md §2.2).
- Other arcades answering `.arcade` lookups over the mesh (today only arcades that run the index read them), and
  which coins carry items (`explorer.ord_outpoints` answers it; a borrowing wallet doesn't ask yet, so its small
  coins wait for its own copy).
- Splitting a name off a coin worth more than DUST, or off a coin carrying other items (`arcade.name_send` refuses
  both today).
