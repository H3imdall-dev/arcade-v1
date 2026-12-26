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

## Over Arcade inscriptions (since 2026-12-07)

One kind of inscription per chain: on ARCADE that is the Arcade inscription (INSC), and names, sites, deploys,
launches and mints are read from those by `arcade_ledger::inscnames` (index `inscnames.v4`, tables `sites.in4.*`). The
inline items above are retired: still read where a command says `retired`, never written or counted anew.

- **Subnames are their parent's** (v4, the user's rules of 2026-12-13: a subdomain is valid only while its wallet
  holds the main domain, and selling the domain transfers the rights to the content assembled under the name, so the
  new owner keeps the site exactly as it was without every subdomain inscription being sent along). `docs.frog.arcade`:
  - **has no claim of its own.** It is part of `frog.arcade`: its holder is `frog.arcade`'s holder, and it moves with
    it. A subname claim inscription is nothing, from anybody;
  - **exists once the parent's side deploys it**: a deploy (or v1 record) named `docs.frog.arcade` counts when its
    maker held `frog.arcade` then, or was a deploy key of `frog.arcade` (a parent's key deploys every subname), or a
    deploy key of that subname only (`{"p":"deploy-key","name":"docs.frog.arcade",…}`, added by the parent's holder);
  - **goes dark with its parent**: when `frog.arcade` changes hands, it and every subname get a `moved` row and every
    deploy key of them is dropped for good;
  - one level only (`a.b.frog.arcade` is nothing); each label as for names (letters, digits, dashes, ASCII).
- **Adopt: the whole site with one inscription.** `{"p":"deploy","v":2,"name":"frog.arcade","adopt":"<id>",
  "drop"?:["blog"]}` from the holder (not a deploy key), while the name is dark, where `<id>` is the deploy that was
  its site when it went dark: that site is back, and so is each dark subname's last site, as rows of the adopt
  (`adopted: <adopt id>`). Subnames in `drop` get a `dropped` row and stay dark, also through later adopts. A subname
  the new holder deployed since keeps that deploy. An adopt naming anything else, or made while the site is live,
  counts for nothing. Files and deploys are served by id whoever made them; the adopt is the holder standing behind
  them, so the history shows who made each deploy and who adopted it.
  `explorer.name` / `explorer.site` answer `parent: {name, claimed, holder, holder_tag}` for a subname (its claim and
  holder are the parent's) and `subs` (the subnames with a site or key) for a name; the Explorer's name page shows
  both, and "adopted by" on a site that came back by an adopt.
- **A name that changes hands has no site until its new holder deploys or adopts it** (v3; adopt v4). The move is kept in the name's history
  (`kind: "moved"`), deploy keys go with it, and the old holder's deploys stop being the site at once. Blocks and
  mounted deploys are served by id whoever holds anything: a library mounted by its deploy id keeps working.
- **What it reads.** Each block's own ledger rows (births and moves of inscriptions), and the body of a one-piece
  text/plain or JSON inscription from the transaction that made it (its first `total` bytes). An id is the txid
  (`<txid>i0` is the same).
- **Rows are never split and believed.** An inscription's content type is inside its row and is the inscriber's to
  choose (255 raw bytes, `|` and newlines too). A birth row must equal, byte for byte, the row the ledger writes for
  the inscription it keeps, and is taken whole; every other row has no free text. Until `inscnames.v2` a content
  type holding a newline and an `inscription_move|…` line took anybody's name.
- **Never ahead of the ledger.** A block the ledger hasn't read, or whose rows don't read, stops the index there
  (`inscnames::hole`; `scanning` is true in the Explorer's answers) and the arcade makes it again at its next start,
  as it does whenever the ledger itself is made again. It never passes a block unread.
- **Claim**: `x.arcade` (text/plain) or the dns JSON; the first in chain order wins for good; the holder is the claim
  inscription's owner, so an INSC transfer or swap of the claim moves the name.
- **Site**: a v1 `{"p":"mesh"}` record or a deploy `{"p":"deploy","v":2,"name",…}` counts when its creator held the
  name then, or (a deploy) was one of its deploy keys then; the newest that counts is the site.
- **Deploy key**: `{"p":"deploy-key","name","key","op":"add"|"remove"}` from the holder. **When the name changes
  hands every deploy key of it is dropped for good**: the new holder starts with none, and a key does not come back
  if the name returns to the holder who added it.
- **Launches and mints** as below, the maker being the launch's creator (who must have created the manifest);
  `per` counts mints an address created; no slots yet. Writers for these are not built: `apps.publish` inscribes.
- `arcade.names`, `arcade.item`, `arcade.launch_info` and `arcade.mint_of` (without `chain`) answer from this
  index, and for something in the retired item format answer it with `retired: true` and a note.
  `explorer.name` and `explorer.site` give the site as `site` and, as before, as `page`.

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
  inscriptions, replayed in inscription order when asked (one replay per tip, by one caller at a time). Creator =
  output 0 of the last reveal (a mint's holder); the mint's last reveal pays `price` to `pay` outside output 0.
  `arcade.launch_info {chain}` and `arcade.mint_of {chain}` read them; slots are ARCADE-only.
  - **Maker = the key that signs the first reveal** (`ordlaunch::reveal_key`): the key in the Doginal lock the reveal
    spends (`<key> OP_CHECKSIGVERIFY … OP_TRUE`, P2SH, signed SIGHASH_ALL) or in the Taproot leaf
    (`<key> OP_CHECKSIG` and the envelope, nothing else). Written as that key's Legacy address (Taproot: the key as
    hex). The launch's maker must be the manifest's, and the manifest must be inscribed before the launch. Not the
    creator (anybody can inscribe to an address), and not the address that paid for the commit, as it was for a day
    (2026-12-07): anybody the maker ever paid at a P2SH address could reveal a launch from that payment, and a
    wallet that spends several address kinds of one key had launches of its own that didn't count.
  - **`per` counts mints made by an address**, not mints it holds now: the review card and `arcade.mint` ask the
    index for that count (`Book::mints_by`, `inscnames::mints_by`) and add the wallet's own mints still on their way.
  - **A price under the chain's dust limit can't be paid** (the payment is an output of the last reveal): nothing is
    built or sent for it, `arcade.launch_info` says so (`note`), and on the Dogecoin family a price under 0.01 costs
    the minter the extra 0.01 a soft-dust output costs.
  - **No book rather than a wrong one.** The replay needs the inscription index at the tip and every reveal (and a
    launch's commit) kept here. An arcade that keeps only part of the chain's inscriptions, whose index is behind,
    or that is missing one of those transactions answers with an error, never with a book that leaves entries out
    (it would give other item numbers than every other arcade). Every new tip is a whole replay; extending the last
    book is not built.

### Known limits (testnets only for now)

- **The pick can be ground by a block's writer.** Which item a mint gets is sha256(block hash ‖ mint txid): whoever
  writes the block chooses among the blocks they can make, and a minter chooses their txid, so a writer who mints
  can aim for an item. Fine for testnets; a launch with items worth aiming for needs a pick a writer can't steer
  (a later block's hash, or a commit and reveal), which is not built.
- **`per` is per address, and the minter picks the address.** It slows one wallet down; it does not limit a person.
- **Mints waiting for a block can't be seen on a coin chain here**, so the card is yellow there and a launch can
  sell out under a mint that then pays and gets nothing. Slots, which make such a mint a double spend, are
  ARCADE-only.
- The tables of earlier indexes (`sites.an2.*`, `sites.an3.*`) stay in stores that had them; nothing reads them.
  (`sites.in1.*` is deleted when an arcade starts.)

### Proposals from a page

A site page can't pay or sign. It posts a proposal to the Browser (the site kit's PARTS.md "Proposals"):
`{arcade:"propose", v:1, seq, kind:"mint", chain, launch}` or `{..., kind:"pay", chain, to, amount}`.

- The Browser takes it only from the frame it shows, one at a time, and drops it when it goes elsewhere.
- It shows a review card in its own side panel, never in the page. The arcade builds the card from the chain
  (`proposal.review`): who asks (name, chain, holder), each output in plain words, the fee, what you get.
- Checks are trust colours. Green: checked (pays the launch's price to its payee, items left, under `per`).
  Yellow: can't check here, or the site's record doesn't name that launch or payee. Red: it would pay but not count
  (sold out, waiting >= left, window shut, at `per`, underpaid, a coin carrying an item spent).
- Send wakes 1 second after the card shows. `proposal.review` answers a `digest` over the chain, kind, payee, amount,
  price, every output and the fee; `proposal.send` builds and checks again, refuses red, refuses anything whose digest
  differs from the reviewed one ("review it again", a changed fee too), and signs with this wallet's key for that
  chain. Coins carrying an item or inscription are never spent.
- Paying the site's own holder, or the payee of the launch its record names, is yellow: the site's record says who is
  paid, not whether to trust them.
- The page hears back only `{ok:true, txid}` or `{ok:false, error}`: never an address or a balance.
- Test chains only, for mints and pays alike (review 2026-12-07): a proposal naming a mainnet is refused in review
  and in send. Mints: ARCADE testnet and the coin testnets (through the inscriber; a priced mint pays the price in
  output 1 of its last reveal).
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

## Deploys on coin chains (2026-12-07)

Deploy v2 works on every chain with an ord index and names, read from ord inscriptions (`arcade_ledger::sites`), with
the coin chains' own site rule, made strict for deploys (review of PR 120, 2026-12-08):

- A deploy `{"p":"deploy","v":2,"name","entry","map","mount","sha256"}` counts when its **maker** (the key that signed
  its first reveal, `ordlaunch::maker_of`, as for launches) is the name's holder or one of its deploy keys, and the
  deploy is held now by the holder or that key. Holding alone is not enough: anybody can inscribe a deploy *to* the
  holder's address, and before this rule such a gift became the name's site.
- A deploy key `{"p":"deploy-key","name","key":<address>,"op":"add"|"remove"}` counts when the holder made it, holds it,
  and inscribed it since the holder came to hold the claim (the block of the coin the claim sits on now). The newest
  such op per key wins. So a gifted key, or a gifted `remove`, means nothing, and when the name changes hands its keys
  are dropped for good: they don't come back when the name does (as on ARCADE). A self-send of the claim (a new coin)
  drops them too; add them again. A key op older than the newest `sites::SCAN` (400) records stops counting.
- A maker is matched against an address by its key: on a Doginals chain the maker's Legacy address, or the P2WPKH
  address of the same key; on Litecoin an x-only key, matched against its P2PKH, P2WPKH and key-path (BIP 86) P2TR
  addresses. When a maker can't be read here (its reveal or the commit it spends isn't kept by this arcade), the name
  has no deploy site here (the answer says why), never an older deploy.
- **A coin-chain deploy is at most 64 KiB (65,536 bytes)**: the ord index reads a JSON inscription's `"p"` only up to
  that size (`ord::protocol_of`), so a bigger deploy is never listed and never counts. The Inscribe tab refuses one; put
  part of the files in a library and mount it. (ARCADE deploys may be up to 1 MiB.)
- Records (`{"p":"mesh"}`) keep the existing arcades' rule: they count by where they are held, so a record can be gifted
  to a holder and show as the name's site until a newer record or deploy of the holder's.

Of the records and deploys that count, the newest is the site, served at `/site/<chain>/<name>/<path>` like ARCADE's.
A name that changes hands has no site until its new holder deploys; blocks and mounted deploys are read by id from the
same chain, whoever holds them. An arcade's `ord.inscribe` signs the reveal with the wallet's own key, so a deploy sent
from the wallet holding the name is made by its holder.

## Sites in dns records

A name is a `{"p":"dns"}` inscription, and the same protocol has records for it (https://github.com/jonheaven/dns, spec
§5.8, §7.1 and §7.3). A site saved that way opens in every reader of dns, and here too (`arcade_ledger::dnssites`):

- `{"p":"dns","op":"config","name","map":{path: id}}`: this inscription is the site;
- `{"p":"dns","op":"config","name","site":"<id>"}`: the site is that inscription: a page, a map, or a deploy v2;
- `"site":""` clears it. A JSON claim may carry the same fields.

One counts when it is a single reveal that went to the name's holder and was signed by that address's key with
SIGHASH_ALL, with a commit at most 30 blocks older (spec §5.8). The lock may be the one a deploy uses or the one that
checks each push (`committed-envelope.md` there); **on Dogecoin from block 6,550,000 only the committed one counts**, byte
for byte (rule 4, v1.9), so nobody who relays or mines a reveal can swap a record's bytes. **Records belong to a
holding** (§5.3): one counts only if it was inscribed since its holder came to hold the claim (the block of the coin the
claim sits on now, as for deploy keys), so after a sale none of the old holding's count again, also when the name comes
back. (A self-send of the claim starts a new holding here; dns keeps records through a move to the same address.)
**Of the records, deploys and dns records that count, the newest is the site**, so every site made before this keeps opening
until its holder saves a newer one. `mount`, `sha256` and deploy keys are a deploy's only. `url` and `cname` aren't followed.

What keeps it safe to read both:

- **Listed only when the holder made it.** A dns record naming a site is listed (`sites::records_split`) only when its name
  exists and the holder's key signed it, and dns records have a window of their own (`DNS_SCAN`, 400) beside the 400 of
  records, deploys and deploy keys. Nobody's dns inscriptions, however many, push a deploy or a key out of view.
- **One that can't be checked here never hides a site.** It is passed over: `explorer.site` lists it in `unchecked`,
  with `trust: "yellow"`, and an older site that counts is the site (deploys keep their own rule).
- **When dns readers would show something else**, because the site here is a deploy or a record and the holder's dns
  records say otherwise: `dns_readers: {site, note}` (its id, or null for no site), trust yellow.
- Open: the race between two claims of a name. Here the lowest inscription number wins; dns gives it to the earliest
  commit within 30 blocks (§5.7), so the two can name different holders.

## Libraries: inscribe once, used by id (2026-12-07)

A library is a block set: its files as inscriptions and one deploy that maps their paths, marked
`"lib": {"title", "version", "license", "about"}`. It needs no owner to be used. Every arcade serves:

- `/lib/<chain>/~<deploy id>/<path>`: the block set by its deploy's id, pinned (whoever holds anything);
- `/lib/<chain>/<name>/<path>`: through a name, when that deploy is the name's site (versions as paths, `/1.2.0/x.js`).

A site uses one with a pinned mount, `"mount": {"/lib/three/": "<deploy id>"}`, never a copy. `explorer.libraries {chain}`
lists the deploys marked `lib`, most mounted first. Every file is looked up by its bytes first (`explorer.find_sha`), so
the same file is never inscribed twice.
