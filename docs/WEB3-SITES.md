# Building sites on chain names: practices

How to make sites that load fast, cost little, and can't be mistaken for someone else's, across every chain an arcade
reads. The rules themselves are in sites.rs (records), ARCADENAMES.md (.arcade) and API.md (the Browser).

## 1. Matrix inscriptions: one asset, many parts, coordinates

Many small parts (icons, sprites, tiles, flags, emoji, a table of numbers) cost one inscription each when inscribed
one by one: a transaction, an envelope and a fee each, and one fetch each when a page loads. A **matrix** puts them
in one asset and names each part by where it sits.

### Picture matrices (sheets)

- **The sheet**: one image (WebP, or PNG for pixel art) with the parts laid out on a grid of equal cells, or packed.
- **The reference**: the sheet's id with a W3C Media Fragment, `<sheet id>#xywh=64,0,32,32` (x, y, width, height in
  pixels), or a cell on a grid sheet, `<sheet id>#cell=2,0` with the cell size in the sheet's index.
- **The index** (optional, inline or tiny): `{"p":"matrix","v":1,"sheet":"<id>","cell":[32,32],"cols":8,
  "parts":{"logo":[0,0],"frog":[1,0],"banner":[0,1,4,1]}}`: names to `[col, row]`, or `[col, row, cols wide, rows high]`.
- **Showing a part**: a CSS crop, which needs no script and works in any sandbox:
  `background: url(/content/<sheet id>) -64px 0 / <sheet width>px auto; width: 32px; height: 32px;`.
  A loader (one shared inscription) can turn `<i data-m="<sheet id>#xywh=64,0,32,32">` into that.

### Data matrices

The same for numbers and records: one JSON (or binary) table, referenced by `<id>#row=12` or `<id>#cell=12,3`. A
game's tile map, a price table, a translation table: one fetch, one cache entry, then every lookup is local.

### Why it is fast and small

- **One fetch, cached for good.** `/content/<id>` is immutable (`Cache-Control: immutable`), so the sheet is fetched
  once per arcade and once per viewer; every later part is free.
- **Small references.** A part costs a ~80-byte reference instead of an inscription of its own (~200+ bytes of
  overhead each, plus the fee floor).
- **Recursion stays shallow.** Page → sheet is one level; nothing is a chain of fetches.

Sizes to aim for: a sheet ≤ 256 KB (≤ 1 MB on ARCADE blobs), cells a power of two, the most-used parts top-left (a
progressive image shows them first). Split by use, not by kind: everything the first page needs in one sheet.

## 2. Say which chain

- **Link with the chain in the address**: `dgbtest:digibyte.dgb`, not `digibyte.dgb`. A bare name resolves on whatever
  chains the reader's arcade asks, and the same name on another chain can be someone else's.
- **List the chains your pages load from** in the record: `"chains": ["dgbtest", "peptest"]`. The Browser shows every
  other chain a page loads from in red.
- The Browser's chain notice is always on except in **All chains**, where the reader asked for every chain.

## 3. Inscribe in order, and check each step

- Bottom up: parts → pages (which name parts by id) → the record (which names pages) → last of all.
- Keep a ledger of ids (`ids.json`) as you go, so a stopped run resumes without paying twice.
- **Check that each reveal is in a block** before the next layer names it; resend one that sat unconfirmed for long.
- Mind the chain limits: at most **25 unconfirmed** transactions in a chain on most coins. Pipeline in batches.
- Quote first: every publish command answers with the transaction it would send when `send` is left out.

## 4. Small first

- Minify HTML, CSS and JS; one shared CSS and one shared JS for the whole site, each its own inscription.
- WebP or AVIF for photos, PNG for pixel art, SVG for icons and logos; a matrix for anything small and many.
- ARCADE blobs can be stored gzipped (`gzip: true`); the browser undoes it.
- Video: a poster image on chain and the video off chain (or a large blob on ARCADE, played with byte ranges).

## 5. Choose how long it is kept (ARCADE)

- **Permanent**: names, records, anything other inscriptions point at for good.
- **Release**: a site's versioned build (the newest few releases of a line are kept).
- **Temporary** (90 days): drafts and previews; upgrade to Permanent later for the difference.

## 6. Versions and fallbacks

- A new record is a new version; the old pages stay on chain. Link to exact ids where a page must never change.
- Give every door a fallback page: `{"app": …, "id": …}`, `{"mirror": …, "id": …}`. Arcades that don't know the
  newer kind show the `id`, and a mirror that doesn't answer shows it too.
- A live mirror is the web, not the chain: the Browser says so, and loads it only after the reader clicks a button
  naming its host (until then, and for arcades that never ask, the inscribed copy is shown). Keep the inscribed copy
  current enough to stand alone. A mirror's host must be a public one: no `localhost`, LAN names or private addresses.

## 7. Recursion hygiene

- Absolute `/content/<id>` paths, never relative ones (a page can be served from more than one place).
- No outside fetches: sandboxed pages can't reach the web, and that keeps them working when the web is gone.
- Pin ids; don't fetch "latest" at load time unless that is the point (a record already says what is current).
- **Saving** (a pet, a high score, a setting): use `localStorage` as on any site, inside `try`/`catch`. It is there in
  the Browser when its user turned on "Use local storage for games" (off by default); otherwise reading
  `window.localStorage` throws, as it does in any sandbox. Every page of a name shares one store, kept on that computer
  only: at most 1000 keys, 65,536 characters a value, 1,048,576 in all (past that `setItem` throws
  `QuotaExceededError`). Save when something changes, not only as the page closes. `sessionStorage` lasts as long as the page.

## 8. Holders, keys and safety

- A name is held by whoever holds its coin (or inscription). Keep name coins in a wallet you control; the arcade's
  wallet never spends them by accident, and sending one is sending the name.
- **Never ask for a recovery phrase**, on a page or anywhere. Pages ask the ARCADE app to sign (sitesign.rs), and the
  app shows what it signs.
- No secrets in inscriptions: no API keys, passwords, private URLs. Everything inscribed is public and permanent.
- **No personal data**: handles only, no real names, addresses or locations. It can never be taken down.
- State a license for what you inscribe, in the record's page or the page itself.

## 9. Reading other people's sites

- Look at the chain notice: which chain holds the name, and which chains the page loads from.
- Trust colours: green is read from the chain here or vouched by two arcades; yellow one source; red a problem.
- An App Store door opens the app in its own window: its saves and wallet go through the arcade, not the page.

## 10. Ideas to try next

- A site builder in the Browser: drop a folder, get sheets, shared CSS/JS, rewritten links, a quote per chain, a
  local preview, and an in-order inscribe with resume.
- A crawler-made search index as an inscription (`search.dgb` today is hand-made).
- Name subdomains as records (`docs.frog.arcade`) that the name's holder signs.
- Cross-chain proofs: a record on one chain naming its twin on another, both signed by one key.
