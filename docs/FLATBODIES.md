# Block bodies in flat files

Status: **off by default, for review.** It builds step 4 of TIERED.md ("cold block bodies") in its simplest form:
the bodies leave the B-tree for append-only files, and nothing else changes. One arcade runs a whole Litecoin
install on it (see "A full Litecoin install").

## Why

On one arcade, Litecoin's `chain.mdbx` was 373.5 GB, and **309.9 GB of it is `core.v1.block_tx`**: the raw
transactions, 84% of the file (read-only table stats, 2026-12-13). The bodies are written once and then read
back in big sweeps by passes (ord / index init, address builds, sealing). Inside one copy-on-write file they share
pages, page cache and seeks with the hot tables (coins, the tx locator, ord), and on a hard drive every page that
isn't cached is a seek. Over half the block_tx pages are overflow pages (29.8 M of 75.2 M), each a separate
place in the file.

| Litecoin, all in one file | GB |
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

- **Compaction of the body files.** Bytes of rows later deleted or replaced (a reorg, a pruned or sealed body) stay
  in the files. A compactor would rewrite live bodies into new files and swap the pointers, one file at a time.
  (Moving an existing chain, below, does compact chain.mdbx itself.)
- **A body folder that isn't there at start** (a drive not mounted) is refused: the arcade doesn't start and says
  which folder is missing (the file isn't set aside as damaged, and nothing is made on the empty mount point).
  Opening the chain's other chains meanwhile, as a missing chain drive allows, would be kinder.
- **Sealing reads the chunks directly** (TIERED.md Q4). Today it reads bodies through the store, which works.
- **The app:** a "Fast drive / Big drive" choice per chain (TIERED.md §2.5), and sizes that count the bodies.
- **A full chain measured on a real hard drive.** The full install below was on a SATA SSD; the hard-drive numbers are
  from an emulated drive and 2 GB of real blocks.

## Moving an existing chain: `arcaded chain-flatten`

A chain installed before this (all of them) keeps its bodies in the rows. `arcaded chain-flatten` moves them out
and gives the space back. It runs **with the arcade stopped**: it takes the arcade's lock (`arcaded.lock`) for the
whole run, so the arcade can't start and change the file meanwhile. There is no per-chain pause in arcaded that
closes one chain's file while the others run (a chain move keeps the file open and copies a snapshot), so
offline is the safe choice.

```sh
systemctl --user stop arcaded            # or however the arcade runs
arcaded chain-flatten --home ~/.local/share/arcade --chain ltc            # copy + check, then stop
arcaded chain-flatten --home ~/.local/share/arcade --chain ltc --swap     # (again) switch to the new file
systemctl --user start arcaded
```

| Option | Meaning |
|---|---|
| `--chain KEY` | the chain (`ltc`, `doge`, ...) |
| `--home DIR` | the arcade's folder (default `$ARCADE_HOME`, else the usual place) |
| `--db-dir DIR` | where the new `chain.mdbx` goes (default: the chain's folder now). Another folder becomes the chain's folder (CHAINDRIVES.md): its `index/` and `journals/` are copied there and the place file `chains/<key>.place` points at it after the switch |
| `--bodies-dir DIR` | where the body files go: `DIR/<key>/` (default `<db dir>/chain.mdbx.bodies/`, beside the file) |
| `--swap` | after the check, switch the chain to the new file. Without it the run stops when the new file is ready |
| `--samples N` | rows read from both files and compared at the end of the check (default 4,000) |

### What it does

1. **Checks first.** The arcade is stopped (its lock), the chain has its own file at this arcaded's chain-file
   version, the file holds that chain's rows, it doesn't use body files already, the body folder is empty, and
   there's room: up to block_tx's size for the bodies, the other tables plus a pointer row per body for the
   database (and the index and journal folders with `--db-dir` elsewhere), summed when both are on one drive.
2. **Copy** (arcade-store `flatten::copy`). The original is opened **read-only**. Every table (from mdbx's own
   list, so add-on tables too, and `_meta` with its add-on registry) is copied in key order with appends into
   `<db dir>/chain.mdbx.flat-part`. Each block_tx value of 64 bytes or more is appended to the body files and the
   row gets its pointer, exactly as a sync writes them now. Appending in key order fills pages densely: **this is
   the compaction**: free pages and half-full pages are left behind with the old file.
3. **Check** (`flatten::verify`). The whole new file is read back:
   - each table's row count against the original's (mdbx's counts) and the copy's;
   - every row, bodies read from their files and each checked against its length and CRC, into a per-table
     digest (the sum of a BLAKE3 hash of every row: table, key, value) that the copy took of the original's
     rows: equal or the check fails;
   - the body files hold exactly the bytes the pointers point at;
   - a random sample of rows (half block bodies) read from both files and compared byte for byte.
4. **Swap** (`--swap`). With the database in the chain's folder: the original is hard-linked as
   `chain.mdbx.inline-<unix time>` (the same file under a second name), then the new file is renamed over
   `chain.mdbx`. A rename is atomic, so `chain.mdbx` is always one whole file, old or new. With `--db-dir`
   elsewhere: the new file is renamed to `chain.mdbx` there, `index/` and `journals/` are copied beside it, and the
   place file is rewritten (through a temporary file and a rename). The original folder is not touched.
5. **Rollback** is printed and written to `chain.mdbx.rollback.txt` beside the new file, for example:

   ```
   Rollback (with arcaded stopped), back to the original file exactly as it was:
     mv -f '/mnt/chains/ltc/chain.mdbx.inline-1797261272' '/mnt/chains/ltc/chain.mdbx'
     rm -f '/mnt/chains/ltc/chain.mdbx-lck'
     rm -rf '/mnt/chains/ltc/chain.mdbx.bodies'
     rm -f '/mnt/chains/ltc/chain.mdbx.rollback.txt'
   Once the new file is good, free the original's space:
     rm '/mnt/chains/ltc/chain.mdbx.inline-1797261272'
   ```

   The original keeps its space until the operator deletes it. Rolling back after the arcade has run on the new
   file goes back to the original's tip (the arcade syncs forward again); in the same folder, the `index/` and
   `journals/` folders are shared and keep what the arcade wrote to them since.

### Stops, resumes, a changed original

- Each write transaction of the copy (256 MB of rows, or 15 s) also records the position reached and the
  per-table digests in the new file's `_meta` (`flatten.*`), committed with the rows; the bodies are written before
  the pointers, as in every write. The new file is flushed (bodies first) every two minutes.
- **Run the same command again after any stop** (Ctrl-C, kill -9, a power cut): it opens the part file for writing
  (mdbx finishes recovering a kill there, which a read-only open refuses), cuts off body bytes past the last commit,
  and goes on from the last committed row. A stop during the check starts the check over; a stop during the
  switch finishes it (a leftover hard link is reused).
- The original's identity (inode, size, last mdbx transaction) is recorded when the copy starts. If the original
  changed since (the arcade ran), the part file and its body files are deleted and the copy starts over. A switch
  is only made to a copy of the file as it is.
- A rerun with another `--bodies-dir` than the copy in progress uses is refused.
- The original is only ever opened read-only. If its last writer was killed, mdbx refuses a read-only open: start
  and stop the arcade once, then run again.

### After the switch: staying flat

Nothing to set. The new file records the end of its body log in `_meta` (`vlog.end`, and `vlog.dir` when the bodies
are in another folder), and **a file that has body files always opens with them**, with or without
`ARCADE_FLAT_BODIES`. New blocks of the moved chain go to its body files. `ARCADE_FLAT_BODIES=1` (or `=<folder>`)
in the arcade's environment is only needed for chains **installed after**, to start them flat too.

Caveats:
- **Only a build with flat bodies can open a moved chain.** An older arcaded would read the 21-byte pointers as
  transactions. Keep the original (or roll back) until every arcaded that may open this folder has this code.
- A moved chain whose bodies are in another folder can't be moved with **Move to [drive]** yet (the compact copy
  refuses); one with its bodies beside the file can.
- A body folder on another drive must be mounted when the arcade starts, or the arcade doesn't start (it says
  which folder is missing; nothing is lost or set aside).

### Measured (the mini, a real Pepecoin chain file)

A copy of a test arcade's Pepecoin chain file: 30.06 GB, tip 1,318,773, 138.9 M rows in 40 tables, 28.3 M block
bodies (10.87 GB).

| On the mini's NVMe, cold cache | |
|---|---|
| Copy | 1 m 45 s: 17.59 GB of rows, **166 MB/s** (CPU-bound: 113 s user) |
| Check (every row and body read back) | 41 s, **420 MB/s** |
| Whole run | 2 m 28 s |
| Size | 30.06 GB → **9.13 GB** chain.mdbx + 10.87 GB body files (20.0 GB: 33% less, the free and half-full pages stay behind) |
| A pass over all 1,318,774 blocks by height through ChainDb (`examples/flatpass`), and 3,000 random blocks | the same digests before, after the switch, and after the rollback |

- **kill -9** three times (copy at 42%, copy again, the check): each rerun went on from the last commit (or started
  the check over); the result checked equal and the switch, the pass digests and the rollback were as above.
- **Two folders** (`--db-dir` + `--bodies-dir`): the place file moved the chain, `index/` and `journals/` were copied
  and compared, the pass digests were equal, the rollback (the place file removed) gave the original back.

**On an emulated hard drive** (the bench's dm-delay: 8 ms per read, 4 ms per write, every I/O; cold cache; the run
capped at 4 GB of memory, page cache included), the same file:

| | One drive (all on the HDD) | New chain.mdbx on the NVMe, source and bodies on the HDD |
|---|---|---|
| Copy | 50 m 30 s (5.8 MB/s) | 49 m 58 s (5.9 MB/s) |
| Check | 8 m 15 s (35.5 MB/s) | **2 m 42 s** (108.5 MB/s) |
| Drive reads | 574,100 I/Os, 61.8 GB | 503,063 I/Os, 52.7 GB |

- **The copy is bound by reading the original**: its B-tree in key order, page by page (block_meta's and the
  index tables' pages are scattered). Where the new file goes makes no difference to it.
- The check reads the new layout: the body files front to back in 16 MiB pieces, the database's pages in order.
  With the database on another drive the body reads stay sequential.
- This emulation charges every I/O a seek, sequential ones too, so it is the slow bound. On the NVMe the copy is
  CPU-bound at 166 MB/s.

**On a real hard drive the move is not practical for a big chain.** Moving a 373.5 GB Litecoin file on one 8 TB
drive (source, new file and bodies all on it) ran at about 0.5 MB/s, far below the emulated bound above, and was
stopped: the original's pages were scattered, so nearly every read was a seek. Installing the chain again with
`ARCADE_FLAT_BODIES=1` was the better way there. Use `chain-flatten` for a chain on an SSD, or a small one.

### A full Litecoin install

Installed from nothing with `ARCADE_FLAT_BODIES=1` on a SATA SSD (init install, then the inscription index with
names, maps and tokens, packed), at the tip since 2026-12-23:

| | GB |
|---|---|
| chain.mdbx | 97 |
| chain.mdbx.bodies/ | 242 |
| journals/ | 47 |
| index/ | 34 |

Its inscription index was compared with an older one built with the bodies in the file, up to block 2,803,321: the
map and name claims equal, and 65,898 inscriptions sampled, none missing or different.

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
- **The mover** (`arcaded chain-flatten`): 3 arcade-store tests (copy, check, finish and reopen at the final name;
  a copy stopped three times goes on, a changed source is stale, the state reads back after a stop; the check
  finds a damaged body byte, a missing row and a changed row) and a chaindb test (copy, refused while the arcade's
  lock is held, original untouched, switch, every block reads the same, syncs on flat without the variable,
  already-flat rerun, rollback, then the same into another folder for the file and the bodies). On a real chain:
  see "Moving an existing chain", Measured.
- **The whole workspace** (all crates but arcade-desktop, `--test-threads=2`), on main 8bfc128a5: with
  `ARCADE_FLAT_BODIES=1`, 1,859 passed, 0 failed; without it, 1,858 passed and one timing test
  (`http::tests::a_sites_saves_reach_its_own_page_only`) failed on a busy machine and passed when run again.
- **One arcade installing from another:** arcade A installed Wojakcoin (267,534 blocks, with the ord index) with body
  files. Arcade B, without them and with A as its only source, installed the same chain over the mesh. 1,502 blocks,
  their 1,972 transactions as raw bytes and the inscription totals (7,090) were the same on both. A stayed on body
  files when started without the variable.
- **Serving on the live network:** `examples/servecheck` asked an arcade that keeps Litecoin in body files for 120 random
  blocks as a stranger: all right, 9.4 MB in 0.3 s.
- **What the suite with body files on covers:** connect, reorg and disconnect, coin-cache crashes, pruning and sealing, init sync, Core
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
