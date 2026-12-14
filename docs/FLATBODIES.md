# Block bodies in flat files

Status: **prototype, for Martin's review** (branch `team/flat-blocks`). It builds step 4 of TIERED.md ("cold block
bodies") in its simplest form: the bodies leave the B-tree for append-only files, and nothing else changes.

## Why

On node 2, Litecoin's `chain.mdbx` is 373.5 GB, and **309.9 GB of it is `core.v1.block_tx`**: the raw
transactions, 84% of the file (read-only table stats, 2026-12-13). The bodies are written once and then read
back in big sweeps by passes (ord / index init, address builds, sealing). Inside one copy-on-write file they share
pages, page cache and seeks with the hot tables (coins, the tx locator, ord), and on a hard drive every page that
isn't cached is a seek. Over half the block_tx pages are overflow pages (29.8 M of 75.2 M), each a separate
place in the file.

| Litecoin, node 2 | GB |
|---|---|
| core.v1.block_tx (raw transactions) | 309.88 |
| core.v1.txs (tx locator) | 25.91 |
| ord.v1.* (insc, loc, at, ids, types, num, sha, block) | 16.84 |
| core.v2.by_script / script_hist / outputs / spends | 13.69 |
| everything else | 3.60 |
| **file** | **373.53** |

Without the bodies the file would be about 63 GB: small enough for an SSD beside the big drive.

## How it works

`arcade-store` (crate::vlog) moves long values of `core.v1.block_tx` out of the rows:

- A value of at least 64 bytes is appended to the current **body file**, `<chain.mdbx>.bodies/NNNNNNNN.dat` (a new
  file every 1 GiB). The row keeps a **21-byte pointer**: `0xfd | file u32 | offset u64 | length u32 | crc32 u32`.
- **Reads give back the bytes** as if they were in the row (get, scans, for_each_prefix, last_with_prefix), so no
  caller changes: all ~50 block_tx reads in chaindb, the ledger, sealing and copies work as before.
- A pointer can't be mistaken for a value: a raw transaction is at least 60 bytes and doesn't start with 0xff, and
  a pruned stub (33 bytes, 0xff) stays in the row. Other tables are never resolved.
- **Turning it on:** `ARCADE_FLAT_BODIES=1` (bodies beside the file) or `ARCADE_FLAT_BODIES=<folder>` (bodies in
  `<folder>/<chain>`, e.g. the big drive while chain.mdbx sits on the SSD), or `Store::open_bodies`. A file that has
  body files always keeps using them (`_meta` records `vlog.end`, and `vlog.dir` when it's another folder). Rows
  written before stay inline and read as before, so a chain can switch at any height.

### Integrity

- **Bodies first, pointers second.** At a commit the buffered bodies are written; then the end of the log goes
  into `_meta` in the same mdbx transaction as the pointers; then mdbx commits.
- **Syncing follows the database.** A durable file fdatasyncs the body files before each commit. A SafeNoSync file
  (chain.mdbx) syncs them before every flush the database does (`Store::sync`) and when the store closes. After a
  power cut, mdbx rolls back to its last steady state, whose bodies are on disk; after a program crash the page
  cache holds both.
- **Open cuts off any tail** past the recorded end, and deletes later files. A body file shorter than the
  database says is refused, never guessed at.
- **An aborted transaction** (an error, or a `begin_write` dropped uncommitted) truncates its bytes at once.
- **Every read checks the length and CRC.** A damaged file is an error, never wrong data.
- **Moves, splits, set-asides and compact copies** carry the body folder along (`rename_db`, `remove_db`,
  `compact_copy`). A compact copy of a file whose bodies are in another folder is refused for now.

### Not done yet

- **Compaction.** Bytes of rows later deleted or replaced (a reorg, a pruned or sealed body) stay in the files. A
  compactor would rewrite live bodies into new files and swap the pointers, one file at a time.
- **Moving an existing chain.** Node 2's 310 GB would need a mover: read inline rows in key order, append them,
  swap the rows for pointers in batches, then compact-copy chain.mdbx to give the space back.
- **Sealing reads the chunks directly** (TIERED.md Q4). Today it reads bodies through the store, which works.
- **The app:** a "Fast drive / Big drive" choice per chain (TIERED.md §2.5), and sizes that count the bodies.
- **Measured on a real hard drive** and on a full chain: so far only an emulated drive and 2 GB of real blocks.

## Tests

- **arcade-store:** 7 new tests, covering:
  - round trip through every read call;
  - a read in the same transaction;
  - an aborted transaction across a file roll;
  - a crash tail cut off on open;
  - files shorter than the database refused;
  - a damaged byte reported;
  - many files with reopen and copy;
  - bodies in another folder.
- **The whole chaindb + ledger + store suite** with `ARCADE_FLAT_BODIES=1`: 183 passed, 0 failed, the same as
  without. That covers connect, reorg and disconnect, coin-cache crashes, pruning and sealing, init sync, Core
  import, address builds, index files, chain moves and splits.
  - One test changed: the set-aside test now counts only files, since the body folder is set aside too.
- **kill -9:** `examples/vlogcrash`. A writer commits 40-row batches, every fifth one aborted, and is killed at a
  random moment 60 times; after each kill every committed batch must read back exactly and nothing partial or
  aborted may exist.
  - With per-commit sync: 0 failures in 60 rounds (981,200 rows, 9.9 GB).
  - With the SafeNoSync syncing above: 0 failures in 60 rounds (2.57 M rows, 25.8 GB).
- **Windows:** `cargo xwin check --target x86_64-pc-windows-msvc -p arcade-store` passes (seek_read/seek_write
  instead of pread/pwrite). Not run on Windows.

## Measured

`examples/bodybench` copies a real chain's raw transactions into a new file the way a sync lays them down:
- in block order, a commit every 50 blocks;
- per transaction, a tx-locator row at a random key and a coin row;
- older coins spent (deleted) as it goes, so freed pages get reused and the file ages like a synced one.

Then, each with a cold page cache and the process capped at 1 GB of memory, it runs:
- **pass:** every body in key order, read ahead, like the ord / index init pass;
- **lookups:** 3,000 random locator gets, the hot table;
- **bodies:** 3,000 random body gets, like the explorer or ord content.

**Setup:** the mini, an emulated hard drive (dm-delay: 8 ms per read, 4 ms per write, on a loop device with direct
I/O), and 2.01 GB of real Pepecoin mainnet bodies (303,650 blocks, 6,056,841 txs) from a copy of a test arcade's
chain file. "Two drives" means chain.mdbx on the mini's NVMe and the bodies on the emulated hard drive.

| | Inline (today) | Flat, one drive | Flat, two drives |
|---|---|---|---|
| Build | 127.6 s | 125.0 s | **111.9 s** |
| chain.mdbx | 2.89 GB | **0.67 GB** (+2.01 GB bodies) | 0.67 GB on SSD, 2.01 GB on HDD |
| Pass (all bodies, key order) | 830.8 s, 7.6 GB read | **162.9 s (5.1×)**, 3.0 GB read | **71.5 s (11.6×)**, 1.9 GB read |
| Random locator lookup | 9.08 ms | 9.07 ms | **0.09 ms** |
| Random body read | 12.2 ms | 16.5 ms (pointer, then body) | **7.8 ms** |

The first build, with the bodies fdatasynced at every commit, took 225.5 s. Matching the database's own syncing
brought it to 125.0 s.

**What it means:**
- **One drive:** passes over the blocks get about 5× faster, and the database about 4× smaller.
- **A random single body costs a second seek** unless the database's pages are cached.
- **Random lookups in the hot tables don't change on one drive.** Those were the Litecoin ord pass's worst waits,
  and they change only when the smaller database moves to an SSD. With two drives everything here is faster:
  lookups ~100×, passes ~12×.

## Questions for Martin

1. **The format:** should the body files use the ARCADE segment cut (one file per segment) so sealing and serving
   checks can read a segment straight from its file? Or keep plain 1 GiB files?
2. **Compaction and pruning:** in Shared mode bodies are pruned to stubs. Should the compactor run as part of
   pruning, or as its own background job?
3. **Defaults:** on for new chain files on a hard drive (CHAINDRIVES' probe already knows rotational drives), or
   opt-in until a full chain has run on it?
4. **Moving existing chains:** a background mover (TIERED.md §2.1) or a one-time step behind a button?
