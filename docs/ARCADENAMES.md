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
- The wallet never spends an item coin except in `arcade.name_send` (`claims::arc_coins`, `arcsvc::waiting_outputs`).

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
- Pages are as on any chain: MeshText, `{"html"}`, `{"id"}` (an item or any chain's inscription), `{"app"}` (an App
  Store app door), `{"mirror"}` (below).
- `"chains": ["arctest", "peptest"]` lists the chains its pages load content from; the Browser marks any other in red.

## Live mirrors

`{"mirror": {"url": "https://arcade-nodes.com/"}, "id": "<inscribed copy>"}`: the viewer's own arcade fetches the
live page (https only; 1.5 s to connect, 5 s to answer, 8 MB at most; no cookies, no redirects, nothing of the
viewer's sent), keeps its links inside `/site/<chain>/<name>`, and serves it marked as live web, not on chain. When it
doesn't answer (and for a minute after), the inscribed `id` is served instead. On a record's `/`, the mirror covers
every path: each is fetched live, else the record's own page for that path. Arcades without mirrors show `id`.

## Commands

| Command | Does |
| --- | --- |
| `arcade.name_claim {name, send?}` | claim a name (refused when taken, or being claimed in the pool) |
| `arcade.site_publish {name, pages, chains?, send?}` | a site record, from the wallet holding the name |
| `arcade.inscribe {content_type, text \| hex, send?}` | any inline item |
| `arcade.name_send {name, to, send?}` | send a name's coin, and everything on it |
| `arcade.names {address?}` · `arcade.item {id}` | read |

Pages bigger than 1,000 bytes are blobs: `arc.blob_publish` (class Permanent or Release), then name the blob item
`<txid>i0` in the record. Without `send`, each command answers with the transaction it would send.

## Open before mainnet

- Whether names are held back in block 0 (project names), and whether `.arcade` claims cost more than a transaction.
- Moving the index's tables to a journal family of their own so the catalog can confirm them (ARCADECHAIN.md §2.2).
- Other arcades answering `.arcade` lookups over the mesh (today only arcades that run the index read them).
