# HDPlay: Heimy's Doge Play protocol (v1)

HDPlay is an open protocol for games inscribed on Dogecoin. A game claims a name (its **tag**) with one signed
**deploy** inscription. Every arcade then reads the game's items, openings, rolls, market and saves the same way,
with no game's name or address written into arcade code. DogeCraft is the first game.

Arcades keep the HDPlay index with the maps index: an arcade that keeps maps keeps HDPlay too, and its index list
shows it.

Status: proposal, built and tested on a local node only.

---

## 1. Basics

### 1.1 Inscriptions

A HDPlay inscription is a JSON object, content type `application/json`, with:

| Field | Meaning |
|---|---|
| `p` | always `"hdplay"` |
| `op` | what it does: `deploy`, `series`, `items`, `update`, `offer`, `minters`, `owner`, `close`, `save`, `open`, `list` |
| `tag` | the game it belongs to |
| `sig` | the signer's signature of the rest, always the **last** member (section 1.3) |

Anything that isn't valid JSON, has a different `p`, names an unknown `op`, or breaks a rule below is ignored.
Ignored inscriptions change nothing.

### 1.2 Who made an inscription: the signer

Every Doginal's reveal transaction carries a lock script that starts with a public key and `OP_CHECKSIGVERIFY`.
Only that key's owner could have made the inscription. HDPlay calls its address (P2PKH) the **signer**.
After it the script has only drops and `OP_TRUE`: any other script doesn't prove that the key signed, and has no signer.

- Creator operations (deploy, series, update, offer, minters, owner, close) count only when the signer is the game's
  owner (or, where stated, one of its minters).
- A listings file (`items`, section 5.1) counts only for a deploy or series by its own signer, and only when it was
  first sent to its signer's own address.
- Player operations (save, open, list) count only when the signer is also the address the inscription was first
  sent to. A player inscribes them to their own address, so nobody can open, list or save for someone else.
- An inscription whose lock script doesn't start with a key has no signer, and no HDPlay operation counts from it.

The Arcade wallet, the Arcade Browser and the common Doginals tools all sign with the paying wallet's own key, so this
works with no extra steps.

### 1.3 Signed ops: `sig`

The reveal's signature covers the transaction, but not the pushes in its scriptSig that hold the inscription's
text. Whoever relays or mines a reveal could swap that text for another and keep the signer. So every operation also
carries the signer's own signature of its text:

1. Write the operation as JSON without `sig`, exactly as it will be inscribed: `T`, ending in `}`.
2. Sign `T` as a **Dogecoin signed message** with the signer's key (the wallet's `signmessage`: the
   `"Dogecoin Signed Message:\n"` prefix, a 65-byte compact recoverable signature, base64). It's the same message
   format on every chain HDPlay reads.
3. Inscribe `T` with its final `}` replaced by `,"sig":"<base64>"}`. Nothing may follow it, not even a space or a line
   break.

An arcade checks it by cutting `,"sig":"…"}` off the end and putting `}` back. That gives the exact bytes that were
signed, so there is no reformatting and no canonical JSON. The key the signature recovers must be the signer's
(section 1.2). An operation with no `sig`, a `sig` that isn't last, or one by another key is ignored.

In JavaScript:

```js
const t = JSON.stringify(op);                   // op without sig
const sig = await wallet.signMessage(t);        // Dogecoin signed message, base64
const body = t.slice(0, -1) + ',"sig":"' + sig + '"}';
```

**Each signed op is read once.** An op whose signer and signed text are the same as an earlier one's is ignored, so a
signed op can't be inscribed again (or put into another reveal, or its signature written in its other valid form) to
count twice. Wallets sign deterministically, so the same
operation signed twice gives the same bytes. A game that sends the same operation again on purpose (a save retried,
an opening after paying a fee) should put a field of its own in it, such as `"nonce"`, that changes each time.
Unknown fields are ignored.

### 1.4 Tags

- 1 to 32 characters: lowercase `a-z`, digits `0-9` and `-`, not starting with `-`.
- The **first valid deploy** of a tag owns it. A later deploy of the same tag is ignored while the first is live.
- **A game's name is held the same way** (from Dogecoin block 6,530,000, section 1.6): a deploy whose name a live game
  holds counts for nothing, and its tag stays free.
- **From that block a game's name can't change:** it is the one in its deploy. An `update` with a `name` skips the name,
  and the rest of it still counts. Name changes from before the block stay, and so do ones set then for a later block
  (`from`): until they take effect, those names are held too (of several with the same `from`, the last).
- A name is stored with all white space (Unicode's too) cut off both ends. Names are then compared with capitals ignored
  (A to Z only) and runs of spaces read as one (ASCII spaces only). Any other character must be the same, so that every arcade agrees whatever Unicode tables it was
  built with. Before the height names aren't checked, so games deployed before it may share one.
- A game holds its tag and name for as long as it's live: when it lapses (section 3), both are released. A built game
  never lapses, and a closed one still holds both.
- Look-alike names (`Sh1ba Cards`) aren't caught: a game should show its tag and deploy id too.

### 1.5 Units

- Prices and fees in the market are in **koinu** (1 DOGE = 100,000,000 koinu), as integers.
- `fee_min` is written in DOGE as a decimal string (`"0.01"`), the way people think about it.
- Heights are Dogecoin block heights.

### 1.6 Where it starts

| Chain | First block read | An unbuilt game's hold |
|---|---|---|
| Dogecoin | 6,515,550 (about 2026-12-27, when ARCADE rules version 14 starts) | 262,800 blocks (about 6 months) |
| regtest | 0 (tests) | 300 blocks (tests) |

**Listings files** (section 5.1) start later, at their own height: **Dogecoin 6,520,880** (regtest: 120). Before it, an
`items` op counts for nothing, a deploy or series whose `items` is a file's id counts for nothing, and no operation may
be bigger than 524,288 bytes: exactly as in the releases before listings files, so every arcade's sealed records agree
on the blocks before it. A file inscribed before the height never counts, even when it is named after it. No new ARCADE
rules version is needed: HDPlay's records are the same rows from the same blocks on every arcade that updates before
the height. One that updates after it keeps and serves HDPlay, but no longer seals it (section 1.7).

**A game's name is held** (section 1.4) from **Dogecoin 6,530,000** (about 2027-01-06; regtest: 130), and the same goes
for that height: an arcade that keeps HDPlay needs a version that knows it before that block, and one that updates after
it no longer seals HDPlay until it has built its Dogecoin index again.

### 1.7 Indexed with the maps, sealed and paid

- **Who keeps it:** every arcade that keeps the **maps** index keeps HDPlay as well. It's on by default.
- **Switching it off:** an operator can turn HDPlay off (`hdplay.set {"on": false}`, or `ARCADE_HDPLAY=0`). The change
  takes effect at the next start. Then the ord index runs without it, and HDPlay's rows, journals and sealed segments
  on that arcade are removed. Its reads go to an arcade that keeps it, and it is neither sealed nor paid there.
  Switched on again, it is taken up the way a late start takes it up (below). `hdplay.status` shows the setting.
- **Sealed like any other index:** each block's changes to HDPlay's tables are recorded in the same layout as the other
  indexes (index family 15, `hdplay`, beside the maps family). Arcades seal those records, keep them, and are paid for
  keeping them, just as for the maps, names and tokens.
- **From the rules version that lists it** (14: the testnet from ARCADE block 24,000): before it, arcades seal and keep
  HDPlay but aren't paid for it yet. Earn ARCADE says so.
- **Every keeper has the same bytes:** the records start at HDPlay's first block (section 1.6). Before it, they are
  empty for everyone. An arcade that takes HDPlay up after that block still keeps and serves it, but doesn't seal it.
- **A late start:** an arcade that takes HDPlay up after its first block reads it live from there. It fills in what
  came before in the background, in number order (block order): candidate items, listings files, deploys, series,
  owner operations and saves. Openings, listings, offers, sales and fees from before that time hang on moves it didn't see, so if any
  game's operation came before it, it stays **in part** (`"complete": false` in `explorer.hdplay`). Building the ord
  index again from its start makes it whole and sealable.
- **A late update:** an arcade marks the block listings files count from (section 1.6) when it reads it with a version
  that knows them. The mark is the arcade's own: it isn't in the sealed records, which stay the same with or without
  it. An arcade that went past that block on an older version has no mark. It may have missed a file, or a deploy or
  series naming one, so from its update on it says `"complete": false`, doesn't announce `hdplay`, and doesn't seal it.
  The block names are held from (section 1.6) is marked and asked for the same way.
  Building the ord index again from its start makes it whole and sealable. An arcade updated before that block goes on
  sealing with no gap.
- **Built in bulk:** an arcade 100,000 blocks or more behind builds its ord index in one go from a cut-down copy of the
  blocks. In v0.1.246 to v0.1.250 that copy left out what shows a sale, a mint, an unpaid market fee and a world carried
  with its map, so an index built that way past block 6,515,550 may miss those rows, and nothing in it says so. Since
  v0.1.251 a bulk build reads those transactions whole from HDPlay's first block on, and has the rows and records of an
  arcade that read the blocks as they came. An index an older release built in bulk past that block has to be built again.
- **Who answers:** an arcade that has HDPlay whole announces `hdplay` among its indexes on the mesh. One that is in
  part, or switched off, sends `explorer.hdplay*` questions to such an arcade. With none on the mesh, it answers as
  far as it has read and says `"complete": false`.

---

## 2. Items

An **item** is anything a game hands out: a crate, a loot box, a card pack, a character. On chain it is an ordinary
inscription (a picture, a page, anything but plain text or JSON).

An inscription can become an item of a game when, at the block of the deploy or series that lists it:

1. its reveal was signed by the key that signs the deploy or series;
2. it was first sent to that key's own address;
3. it is still there, and has never left that address since it was inscribed;
4. it isn't an item of another live game, or of a real series of this one (an item of this game's **test** series
   may be listed again in a real series, see section 5).

This is the check Martin asked for: sending something to a creator's address doesn't make it theirs, and nobody can
list a creator's items in their own game.

Once an item is in a game it is followed wherever it goes: openings, sales and gifts.

### 2.1 An item's entry

| Field | Required | Meaning |
|---|---|---|
| `id` | yes | the inscription id (`<txid>i0`) |
| `kind` | yes | what it is in the game: `a-z 0-9 _ -`, up to 32 characters (`crate`, `character`, `supply`, `pack`…) |
| `tier` | no | a number from 1 to 1000 (default 1) |
| `n` | no | the game's own number for it (`"7"`, `7`) |
| `name` | no | up to 64 characters |
| `info` | no | anything the game wants to keep with it, up to 512 bytes of JSON |
| `price`, `psbt` | no | a signed mint offer (section 6) |

### 2.2 Kinds

Each series says how each kind behaves:

| Field | Meaning |
|---|---|
| `roll` | a weighted table, drawn when the item is opened: `[["billy",25],["dead",25],…]` |
| `on` | the opening must name something the item is used on. In v1 only `"dogemap"`: a claimed Dogemap |
| `open` | `false`: this kind can't be opened (default `true`) |
| `sell_opened` | `true`: an opened item can still be listed and sold (for example a character) |
| `saves` | `true`: in a game whose saves are `on: "item"`, an item of this kind keeps saves (a world, a ship, a character) |

A kind with no entry opens with no roll and nothing named.

---

## 3. Deploy

Claims a tag and launches the game with its series 1. Signed by the creator, whose address becomes the game's
**owner**. The deploy's inscription id is the game's id.

| Field | Required | Meaning |
|---|---|---|
| `v` | yes | the HDPlay format version: `1` |
| `name` | yes | the game's name as shown: 1 to 64 characters (spaces at either end don't count) |
| `fee_bps` | no | the market fee in hundredths of a percent: `100` = 1%. 0 to 5000. Default `0` (no fee) |
| `fee_min` | no | the smallest market fee, in DOGE. At least `"0.01"` (a smaller value counts as 0.01) |
| `pay_to` | no | the address market fees are paid to. Default: the owner's address |
| `saves` | no | `{"on": "dogemap" \| "player" \| "item", "from": <height>, "max": <bytes>, "slots": <n>, "carry": <bool>}`: the game keeps saves (section 8) |
| `test` | no | `true`: series 1 is a test series (section 5) |
| `series` | yes | series 1: `{"kinds": {…}, "items": [ … ]}`, or `{"kinds": {…}, "items": "<listings file id>"}` (section 5.1) |

**A deploy counts only if:**

- the tag is free (never deployed, or its game lapsed), and no live game holds its `name` (section 1.4);
- it has a `name`;
- series 1 has **at least 10 items** that pass section 2. Entries that fail are left out; if fewer than 10 are left,
  the whole deploy is ignored and the tag stays free;
- if `items` names a listings file, the file can be used (section 5.1). If it can't, the whole deploy is ignored.

**The 6-month rule.** A game lapses if nothing has been **built** on it within 262,800 blocks (about 6 months) of its
deploy. Built means at least one player action on an item of a **real** series: an opening, a sale or a mint. A
lapsed game is ignored from that block on, for good, and its tag and name are free for a new deploy. A test deploy starts the
same clock. Testing doesn't stop the clock; going live does.

### Example: DogeCraft's deploy (a test series 1 of 10 crates)

```json
{
  "p": "hdplay", "op": "deploy", "tag": "dogecraft", "v": 1,
  "name": "DogeCraft",
  "fee_bps": 100, "fee_min": "0.01",
  "pay_to": "DFfG4T1xqjPFh6rNc3wdJhjp4BTTw8rsDN",
  "saves": {"on": "dogemap", "from": 6515550, "max": 102400},
  "test": true,
  "series": {
    "kinds": {
      "character": {"roll": [["billy",25],["dead",25],["briggimus",18],["punk",18],["minidoge",10],["heimdall",4]],
                    "sell_opened": true},
      "supply": {"on": "dogemap"}
    },
    "items": [
      {"id": "0a1e41b2…i0", "kind": "character", "tier": 1, "n": "1", "name": "Character Crate #1",
       "price": 5000000000, "psbt": "cHNidP8BAH…"},
      {"id": "5c7f09aa…i0", "kind": "supply", "tier": 2, "n": "2", "name": "Supply Crate #2"},
      "… 8 more"
    ]
  },
  "sig": "IFq3…="
}
```

(Shown spread out to read. As inscribed it is one line: the exact text that was signed, with `"sig"` added last,
section 1.3. The other examples below leave `sig` out.)

---

## 4. Rolls

When an item whose kind has a `roll` table is opened, its result is drawn from three hashes. Nobody knows the result
until the opening is in a block, so nobody can steer it.

```
seed = hex(sha256(item id + ":" + opening id + ":" + hash of the block the opening is in))   (all lowercase hex)
d    = hex(sha256(seed + ":0"))
u    = (first 8 hex digits of d, as a number) / 4294967296
pick: walk the table in order, keep subtracting each weight from u × (sum of weights) until it falls inside one
```

Every opening also shows its `seed`, so a game can draw more from it (`seed + ":1"`, `":2"`…) with the same rule.
This is the draw DogeCraft's own code uses (`CrateTables`).

Example (one of the index's test draws, checked against DogeCraft's own code): item `000…0007i0`, opening
`000…03efi0`, block hash `000…0034` (64 hex digits each). The seed starts `a971d016…`; `d` starts `9186266a`, so
u = 0x9186266a ÷ 4294967296 = 0.5685. The weights sum to 100: 56.85 falls past billy (0 to 25) and dead (25 to 50)
and inside briggimus (50 to 68), so the crate gave **briggimus**.

---

## 5. Series and testing

A **series** is a batch of items with the rules for their kinds. Series 1 comes with the deploy. Later series come
with their own inscription, signed by the owner or a minter:

```json
{"p": "hdplay", "op": "series", "tag": "dogecraft", "n": 2,
 "kinds": {"character": {"roll": [["billy",20],["heimdall",10],["shibe",70]], "sell_opened": true}},
 "items": [ {"id": "…i0", "kind": "character", "tier": 1, "n": "41"}, "…" ]}
```

- `n` is the series number, 1 or more. At least 1 item must pass section 2.
- `items` is a list, or the id of a listings file (section 5.1).
- A real series is fixed once inscribed: a second real series with the same `n` is ignored, so players know a
  series can never grow.
- After `close`, no series counts.

**Testing.** `"test": true` on a deploy (for its series 1) or on a `series` makes it a **test series**. Its items work
fully: they can be opened, rolled, listed, sold, minted and saved with, and arcades mark them TEST.

When the **real** series with the same `n` is inscribed (no `test`), from that block on:

- the test series' items count for nothing;
- the tag, settings, owner and `pay_to` carry on, so there's no second deploy;
- an item of the test series that is back at (or never left) the owner's address may be listed again in the real
  series.

A test series after the real one with the same `n` is ignored. Test actions don't count as built (section 3).

### Example: going live

```json
{"p": "hdplay", "op": "series", "tag": "dogecraft", "n": 1,
 "kinds": { "…": "the real tables" },
 "items": [ "… 1,000 crates" ]}
```

### 5.1 Listings files: a series too big for one inscription

A deploy or series is at most 524,288 bytes. An item entry with its signed mint offer is about 480 bytes, so about
1,000 items with offers fit (about 4,500 without). A bigger series puts its item entries in a **listings file** of
their own, inscribed first, and the deploy or series names it in place of the list. Each drop is then two
inscriptions: the listings file, then the deploy or series.

**1. The listings file** (signed like every op, section 1.3):

```json
{"p": "hdplay", "op": "items", "tag": "dogecraft", "n": 1,
 "items": [
   {"id": "0a1e41b2…i0", "kind": "crate", "tier": 1, "n": "1", "name": "Crate #1", "price": 4000000000, "psbt": "cHNidP8BAH…"},
   "… up to 10,000 entries"
 ]}
```

| Field | Required | Meaning |
|---|---|---|
| `tag` | yes | the game it is for |
| `n` | yes | the series it is for (1 for a deploy's series 1), 1 to 1,000,000 |
| `items` | yes | 1 to 10,000 item entries, each exactly as in a deploy or series (section 2.1), mint offers included |

Listings files count from Dogecoin block **6,520,880** (section 1.6): the file, and the deploy or series naming it,
must both be inscribed at or after it.

**What an arcade keeps of a file.** Every arcade keeps a file in its sealed records for good, so it keeps only what
HDPlay reads, and nothing a padded or careless file adds:
- each item **once**: an `id` that appears again later in the file is left out (the first entry for it counts). Two
  ways of writing one id are the same id, and it is kept in its standard form (64 lowercase hex digits, `i`, and a
  number with no zeros in front);
- only the fields HDPlay reads: `id`, `kind`, `tier`, `n`, `name`, `info`, `price` and `psbt`. Any other field is
  skipped as the file is read and not kept;
- an offer only as a whole-koinu `price` with a `psbt` of at most **4,096 characters** (as an `offer` op allows at
  most 4,096 bytes). An entry with a longer `psbt` is kept with no offer: the item is still listed. Make offers
  without the previous transaction (the small form);
- an entry that isn't a valid item entry (section 2.1) is left out, as in a deploy;
- a file with more than 10,000 entries, or larger than 8,388,608 bytes, isn't a listings file and isn't kept at all.

The file's signer, tag, `n`, inscription number, entry count and uses are kept in a small record of their own, which
an arcade checks before it reads the entries. An inscription bigger than 524,288 bytes is read only as far as its `p`,
`op` and `tag` first: unless it is an `items` op, it is read no further.

One odd form isn't read in an inscription that big: a member named `$serde_json::private::RawValue`, first in its object,
stands for the JSON text in its string. When that text is longer than 524,288 bytes, in any member an arcade reads, the
whole file counts for nothing. No game needs to write one.

**2. The deploy or series**, with the file's inscription id as `items`:

```json
{"p": "hdplay", "op": "series", "tag": "dogecraft", "n": 1, "kinds": { "…": "the real tables" },
 "items": "9f3c…i0"}
```

**The file can be used only if:**

- its signer is the deploy's or series' signer, and it was first sent to that signer's own address;
- its `tag` and `n` are the deploy's or series' (a deploy's `n` is 1);
- it was inscribed before the deploy or series (an earlier inscription number: an earlier block, or earlier in the
  same block);
- it is valid: signed, at most 8 MB, 1 to 10,000 entries;
- it, and the deploy or series, were inscribed at or after Dogecoin 6,520,880;
- it has been used fewer than 4 times (below).

If it can't be used, or doesn't exist, the whole deploy or series is ignored, as if it had no items: every arcade
agrees, and nothing is half listed. The creator inscribes again (with a `nonce`, section 1.3).

**Then** every entry in the file is read exactly as if it had been in the deploy or series: section 2's checks for
items (candidates of the same key, inscribed before the deploy or series and still unmoved at its block: checked
then, not when the file is born, so an arcade that fills in the past agrees), section 6's checks for offers, the
at-least-10 rule for a deploy, and the test rules above. A file counts for nothing on its own, and a later `offer` for
one of its items replaces that item's offer as usual.

A file isn't used up when it is named. The same file may be named again: by a test series and then by the real series
with the same `n`, or by a deploy that is retried after it didn't count. **At most 4 uses count**: a deploy or series by
the file's own signer, for its own tag and `n`, that reads the file (whether or not it then counts). A fifth is
ignored, as if it had no items. Anything naming the file that isn't by its signer, or is for another tag or `n`, isn't
a use (and counts for nothing itself). The file stays in the sealed records for good either way: nothing in them is
ever deleted.

**After 4 uses, inscribe the file again with a new `nonce`** (section 1.3): that is a new file, with an id and 4 uses of
its own. To spend none for nothing, wait until the file and every item in it are confirmed before you inscribe the
deploy or series: a deploy sent while fewer than 10 of its items are in a block doesn't count and still uses the file
once, and a series listed before some of its items are confirmed is fixed without them.

The series shows the file's id in its standard form (`"file"` in `explorer.hdplay`; null for a list).

A game bigger than 10,000 items uses more series: `n` has no end, and each series has its own file. A small deploy or
series (a test of 50 crates, say) can still list its items directly, as before.

---

## 6. Mint offers

The owner (or a minter) sells new items with **signed offers**: a PSBT the holder signs once, that anyone can
complete by paying the price. An offer goes in the item's entry (`price`, `psbt`) or in its own inscription:

```json
{"p": "hdplay", "op": "offer", "tag": "dogecraft", "item": "0a1e41b2…i0", "price": 4000000000, "psbt": "cHNidP8BAH…"}
```

The offer must:

- spend the item's coin as input 1, with the item alone at the start of that coin;
- be signed `SIGHASH_SINGLE|ANYONECANPAY` by the holder's key, the holder being the owner or a minter;
- pay the holder at least `price` in output 1.

The newest offer for an item counts. An `offer` without `psbt` takes the item's offer down. An offer dies once the
item's coin moves any other way. A **mint** is a sale from the game's makers: no market fee is owed. After `close`,
no offer counts.

---

## 7. Market

### 7.1 Listing

A player lists an item they hold, inscribed to their own address:

```json
{"p": "hdplay", "op": "list", "tag": "dogecraft", "item": "5c7f09aa…i0",
 "price": 2500000000, "fee": 25000000, "psbt": "cHNidP8BAH…"}
```

- The signer holds the item, alone at the start of its coin, and isn't the owner or a minter (they use offers).
- The item isn't opened, unless its kind has `sell_opened`.
- `fee` is at least the game's fee at that block: `max(price × fee_bps ÷ 10,000 rounded up, fee_min)`, and less
  than `price`. A game with `fee_bps` 0 takes no fee (`fee` 0).
- The signed offer spends the item's coin as input 1, signed `SIGHASH_SINGLE|ANYONECANPAY` by the seller, paying the
  seller at least `price − fee` in output 1.
- The listing keeps the `pay_to` in force at its block.
- The newest listing counts. It dies once the item's coin moves.

### 7.2 A sale

A transaction that spends the item's coin as input 1 with the live listing's own signature. No op is needed.

The fee is paid when outputs other than output 1 pay the listing's `pay_to` at least `fee`. If they don't, the item
**owes** the fee: it can't be opened or listed again until its holder pays it, by sending the item to their own
address with the fee to `pay_to` in the same transaction.

Every sale is kept with `"paid": true` or `false`. A mint never owes a fee (`paid` true, `fee` 0).

**Only market sales carry a fee.** The index knows a sale only when a live listing is taken. If two players trade
outside the market (the buyer pays the seller in one transaction, the seller sends the item in another), the chain
shows a payment and a plain move, the same as a gift or a move between a player's own wallets. No fee is owed and the
item is `sealed` for its new holder. No index can tell these apart, so games and players shouldn't expect a fee on
them. A fee left out of a market sale is always caught (`owes_fee`).

Example: a crate listed at 25 DOGE with a 0.25 DOGE fee is bought by a transaction that pays the seller but not
`pay_to`. The sale is kept with `"paid": false`, and the crate now shows `"status": "owes_fee"`, `"feeOwed": 25000000`,
`"feeTo": "<pay_to>"`, `"canOpen": false` and `"canList": false`. Its holder sends it to their own address with 0.25 DOGE
to `pay_to` in the same transaction; from that block it is `"sealed"` again and can be opened or listed.

### 7.3 An item's status

Every item read (`explorer.hdplay_item`, and each item in the other reads) carries one `status` and what its holder
can do now. They follow the same rules the index applies to an op, so a game can show its buttons from them:

| `status` | Meaning |
|---|---|
| `sealed` | held by a player, not opened, not for sale, owes nothing |
| `for_sale` | has a live listing (`listing`) |
| `mint_offer` | still with the game's makers, with a mint offer that can be taken (`mint`) |
| `opened` | opened (`open` has its seed and roll) and not for sale |
| `owes_fee` | its last sale didn't pay the market fee: `feeOwed` (koinu) is owed to `feeTo` |
| `inactive` | doesn't count now: its game lapsed or closed, or its test series was replaced |

When more than one applies, the first of these wins: `inactive`, `owes_fee`, `for_sale`, `mint_offer`, `opened`,
`sealed`. (An opened character crate that is for sale shows `for_sale`.)

| Field | `true` when |
|---|---|
| `canOpen` | it counts, its holder is a player (not the owner or a minter), its kind opens, it isn't opened or for sale, and it owes no fee |
| `canList` | it counts, its holder is a player, it owes no fee, and it isn't opened (or its kind has `sell_opened`). A listed item can be listed again at a new price |

Example item read (shortened):

```json
{"id": "6c4a1ae8…c147i0", "tag": "dogecraft", "kind": "supply", "tier": 2, "n": "00014",
 "status": "owes_fee", "canOpen": false, "canList": false,
 "holder": "DBuyer…", "opened": false, "listing": null,
 "feeUnpaid": true, "feeOwed": 25000000, "feeTo": "DFfG4T…rsDN", "soldFor": 2500000000}
```

---

## 8. Saves

A game that keeps saves says how in its deploy's `saves`. A game uses one kind of save; maps, items and the market
work the same whichever it chooses, and a game with no `saves` keeps none.

| Field | Meaning |
|---|---|
| `on` | what a save belongs to: `"dogemap"` (a claimed Dogemap), `"player"` (the player's own wallet) or `"item"` (one of the game's own items) |
| `from` | the first block a save counts from (default 0) |
| `max` | the most a save may be, in bytes, the whole inscription: 1 to 524,288 (512 KB). Default **102,400** (100 KB) |
| `slots` | `on: "player"` only: how many save slots each player has. Left out: **unlimited** (any slot from 1 to 4,294,967,295). A number: slots 1 to that number |
| `carry` | `on: "dogemap"` or `"item"` only: `true` means a save goes on with its map or item to the next holder (default `false`) |

**Rules for every save:**

- It is inscribed by the player to their own address (section 1.2). Saves count from `from`, and each one may be at
  most the `max` in force at its block.
- When a map, item or slot has several saves, the one that counts is the **highest `rev`**, then the newest. A game
  raises `rev` each time it saves; an old save inscribed again can't wind it back.
- Everything else in a save (`v`, `d` and so on) belongs to the game.

### 8.1 On Dogemaps (`"on": "dogemap"`)

```json
{"p": "hdplay", "op": "save", "tag": "dogecraft", "map": "6509891.dogemap", "rev": 3, "v": 1, "d": "…the game's data…"}
```

- The save that counts for a map is its **current holder's own**: made by them since the map came to them, and
  still held by them.
- **Without `carry`:** a new holder starts with an empty map, and the old holder's saves stop counting.
- **With `carry`:** when a map moves, the save that counted goes with it. That is the newest one its last holder
  made while they held it, or what came with the map to them. The new holder sees it (`"carried": true`) until they
  save their own; from then on, their own counts. This is how a built world is sold with its map: it goes with the
  map however the map is sold or sent.
  - The index reads the last holder from the key that spent the map, the public key in the spending input. A map
    moved by a spend that shows no public key carries nothing.

### 8.2 On the player (`"on": "player"`)

```json
"saves": {"on": "player", "from": 6600000, "max": 51200}
{"p": "hdplay", "op": "save", "tag": "spacegame", "slot": 2, "rev": 12, "v": 1, "d": "…"}
```

- Each player has their own save slots in each game: as many as they like when the game names no `slots` (slot 1 to
  4,294,967,295), or slots 1 to `slots` when it names a number. A save with no `slot` goes in slot 1. A save naming
  a slot the game doesn't have (0, or past its last) is ignored.
- There is no limit on how many saves a player inscribes, or on how many games they save in.
- The save that counts in a slot is the highest `rev` (then the newest) of the saves the player made in it and still
  holds. A new save with a higher `rev` replaces the game in that slot.
- Player saves never change hands: they stay with the wallet that made them, so `carry` doesn't apply.

### 8.3 On items (`"on": "item"`)

```json
"saves": {"on": "item", "max": 204800, "carry": true}
"kinds": {"world": {"open": false, "saves": true}}
{"p": "hdplay", "op": "save", "tag": "spacegame", "item": "9b1c…i0", "rev": 4, "v": 1, "d": "…"}
```

- A save names an item of this game whose kind has `saves: true`, and counts only if the saver holds that item at
  the save's block.
- The save that counts is its **current holder's own** (made since it came to them, still held by them).
- **Without `carry`:** a new holder starts empty.
- **With `carry`:** if the holder has no save of their own on it yet, the best save any holder made on it (from the
  block carry was turned on) counts. The progress goes with the item: sell a levelled-up character, and its buyer
  gets the character as it was.

### 8.4 Changing saves later

- `update` may change `max` (up to 524,288) and may turn `carry` **on**, from its block on, but never off, so a world
  someone bought can't be emptied afterwards.
- `on`, `from` and `slots` can't change, and a game without saves can't gain them by update in v1.

### 8.5 Selling a world: a Dogemap on the market

In a game whose saves are on Dogemaps with `carry` on, a player can list a map they hold with its world. It sells
like an item (section 7), with the same market fee to `pay_to`.

```json
{"p": "hdplay", "op": "list", "tag": "dogecraft", "map": "6509891.dogemap", "save": "<save id>i0", "price": 5000000000, "fee": 50000000, "psbt": "…"}
```

**A map listing counts only if:**
- the lister holds the map, alone at the start of its coin, and the map owes no market fee;
- `save` is the lister's own newest save on that map: the world the buyer is shown;
- `fee` is at least the game's least for `price`, and less than `price`;
- the `psbt` is the lister's signed offer (as in 7.1), and also carries the map coin's previous transaction.

**The listing ends** when:
- the map moves any other way (that is how it is delisted);
- the lister saves on the map again, so the world on sale can't be swapped after a buyer has looked at it.

**When it sells** through its signed offer:
- the buyer gets **the listed save** as the map's world (`carried: true`, made by the seller) until they save
  their own;
- the sale is recorded like an item's, with `map` and `save`;
- **if the fee to `pay_to` wasn't paid in full**, the map owes it: it can't be listed again until it is paid (the map
  sent to its holder's own address with the fee to `pay_to`, in one transaction). The world still goes with the
  map; what else a game does with a map that owes is the game's choice.

A map that moves outside the market still carries its world under 8.1, with no fee.

---

## 9. The owner's other operations

All signed by the owner.

### 9.1 update

Changes settings **from a block on**. Saves and listings made before it keep the rules they were made under.

```json
{"p": "hdplay", "op": "update", "tag": "dogecraft", "from": 6600000,
 "fee_bps": 50, "pay_to": "D8x…", "saves": {"max": 204800}}
```

- `from`: the first block it applies to (its own block if earlier or left out). Never earlier than the last change
  already set to come: an update made while one is still to come applies from that one's block at the earliest.
- While the game has only **test** series (or none), `fee_bps` and `fee_min` may go up as well as down (`fee_bps` at
  most 5000), so the real fee can be set when the game goes live. Once its first **real** series is in, they may only
  go **down**; a higher value is ignored.
- `pay_to` and `saves.max` may change.
- `name` can't change from Dogecoin block 6,530,000 on: it is skipped (section 1.4). In an update before that block it may
  (to 1 to 64 characters: it can't be emptied).
- `"saves": {"carry": true}` turns carry on, from `from` (section 8.4); it can't be turned off. `saves.on`,
  `saves.from` and `saves.slots` can't change, and a game without saves can't gain them by update in v1.
- A game's history keeps the settings in effect and every later change already scheduled, **at most 64**. Older ones
  are dropped once a later one is in effect. An update that would leave more than 64 (all of them still to come) is
  ignored.

### 9.2 minters

Other keys that may add series and sign mint offers, so the owner's key can stay offline:

```json
{"p": "hdplay", "op": "minters", "tag": "dogecraft", "add": ["DMint…"], "remove": ["DOld…"]}
```

### 9.3 owner

Hands the game to a new owner from that block on:

```json
{"p": "hdplay", "op": "owner", "tag": "dogecraft", "to": "DNew…"}
```

### 9.4 close

Ends the game's making for good: no series, offers, updates, minters or owner changes count after it. Players keep
their items and can still open, list, sell and save. The tag stays taken.

```json
{"p": "hdplay", "op": "close", "tag": "dogecraft"}
```

---

## 10. Opening

A player opens an item they hold, inscribed to their own address:

```json
{"p": "hdplay", "op": "open", "tag": "dogecraft", "item": "0a1e41b2…i0"}
{"p": "hdplay", "op": "open", "tag": "dogecraft", "item": "5c7f09aa…i0", "map": "6509891.dogemap"}
```

It counts when:

- the signer holds the item and isn't the owner or a minter;
- the item counts (its game is live, its series isn't a replaced test series) and its kind can be opened;
- it isn't opened already, isn't listed, and owes no fee;
- for a kind `on: "dogemap"`, `map` is a claimed Dogemap. The opening's `mapOk` says whether the opener held that map
  at the opening's block. It is worked out when asked, as "the opener still holds the map, unmoved since the opening's
  block", so it reads false once the map has moved;
- `n`, if given, matches the item's `n`.

The first opening that counts is the only one. A roll (section 4) is drawn from it.

What an opening gives inside a game is the game's to decide; the index only records the opening. DogeCraft gives a
supply crate's supplies **once, at opening**, to the opener, on the map named in it, if `mapOk` is true when the
opening is in a block. After that they are ordinary blocks in that map's save. Sending the opened crate away later
doesn't take them back, and whoever receives it gets nothing, because they didn't open it and it can't be opened
again. If the map changes hands, the supplies go with the map's save under the save rules (section 8.1): with
`carry`, the world goes to the new holder with them; without it, the new holder starts with an empty map.

---

## 11. Reads (Arcade explorer)

All public, with `chain` (default `doge`):

| Read | Arguments | Answer |
|---|---|---|
| `explorer.hdplay` | `tag?` | without tag: every game. With tag: its id, owner, minters, settings now and their history, series (each with its listings `file` id, or null), test, built, lapsed, closed |
| `explorer.hdplay_item` | `id` | one item: `status`, `canOpen`, `canList` (7.3), tag, series, kind, tier, n, name, holder, test, counts, opened (`open` with `seed`, `roll`, `mapOk`), listing, `feeUnpaid`, `feeOwed`, `feeTo`, `soldFor`, mint offer |
| `explorer.hdplay_items` | `address`, `tag?` | the items an address holds |
| `explorer.hdplay_opened` | `address`, `tag?` | the items an address opened |
| `explorer.hdplay_listings` | `tag`, `kind?`, `tier?`, `opened?`, `roll?`, `seller?`, `sort?`, `offset?`, `n?` | one page of live listings |
| `explorer.hdplay_mint` | `tag` | whether minting is open, and each kind and tier's price, how many are left and how many there were |
| `explorer.hdplay_pick` | `tag`, `kind`, `tier` | an item that can be minted now, picked at random, with its offer |
| `explorer.hdplay_sales` | `tag?`, `item?`, `address?`, `paid?` | past sales and mints of a game (`tag` alone), an item, or by or to an address, newest first; `paid: false` gives only the sales that didn't pay the fee |
| `explorer.hdplay_unpaid` | `tag`, `offset?`, `n?` | one page of the game's items and maps that owe a market fee (each a full item or map read): `{tag, total, offset, n, items}` |
| `explorer.hdplay_map` | `tag`, `map` | a Dogemap as the game sees it: `{map, n, id, holder, world, listing, canList, feeUnpaid, feeOwed, feeTo, soldFor}`; `world` is the save that counts, `listing` (or null) has `save_id`, `rev` and `builtBy` |
| `explorer.hdplay_map_listings` | `tag`, `seller?`, `sort?`, `offset?`, `n?` | one page of the game's Dogemaps listed with their worlds (each a map read) |
| `explorer.hdplay_saves` | `tag`, `map?`, `address?`, `slot?`, `item?`, `offset?`, `n?` | the saves that count, newest first: each map's (`map` for one), each player slot's (`address`, `slot` to narrow it) or each item's (`item` for one); each with `save_id`, `rev`, `owner`, `madeBy` and `carried` |

---

## 12. Limits

| What | Most |
|---|---|
| deploy, series | 524,288 bytes; 10,000 items |
| listings file (`items`) | 8,388,608 bytes (8 MB); 10,000 items; a `psbt` of 4,096 characters; 4 uses; from Dogecoin 6,520,880 |
| open | 1,024 bytes |
| list, offer | 4,096 bytes |
| update, minters, owner, close | 4,096 bytes |
| save | the game's `saves.max` (default 102,400), at most 524,288 |
| save slots per player | unlimited (slots 1 to 4,294,967,295), or the game's `saves.slots` if it names one |
| minters per game | 32 |
| settings history per game | 64 changes (section 9.1) |

---

## 13. What changed from the first DogeCraft index (#203)

- No creator address, fee, start block or table in arcade code: all of it is in the game's deploy.
- Crates are items, listed by id in a signed deploy or series, and must have been inscribed by that key. Sending an
  inscription to a creator no longer makes it a candidate.
- Player operations must be signed by the player.
- Every operation carries its own `sig` (section 1.3), and each signed op is read once.
- `p: "dogecraft"` inscriptions are no longer read; DogeCraft uses `p: "hdplay"`, `tag: "dogecraft"`.
- Reads are `explorer.hdplay*` with a tag.
- Rolls are unchanged: the same three hashes and the same draw.
