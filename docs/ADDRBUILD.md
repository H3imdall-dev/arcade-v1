# Address build: a progress bar per step, and resuming after a restart — PLAN

Status: **plan for Martin's approval; nothing built.** Written 2026-11-10 after the JB20B's Dogecoin catch-up.

## What the JB20B showed
- **One row for six steps:** the address build after a catch-up has six steps, but chain status shows one row, "Addresses · build", at 0.0% and 0.0 blk/s while step 1 sorts ~150,000 rows/s.
- **No resume:** a restart started step 1 over (204.2 M rows, block 2,020,782 of 6,443,539, back to 661k). That cost ~20 minutes.

## The six steps (crates/arcade-chaindb/src/addrbuild.rs)
| Step | What | Measured in |
|---|---|---|
| 1 | Sort the log into run files (the catch-up's logged rows) | blocks of the log read, of the build's height |
| 2 | Address history, written in key order | rows written, of the rows sorted for it |
| 3 | Spends | rows, as above |
| 4 | Address coins | rows, as above |
| 5 | Transaction index | rows, as above |
| 6 | Clear the log | log rows deleted, of those read in step 1 |

A chain added with Addresses on reads its stored blocks in step 1 instead (backfill). That shows as the same step 1, in blocks.

## 1. A bar per step
- **chaindb reports numbers, not text:** `build_addresses` reports `{step, of: 6, name, done, total, unit: "blocks"|"rows"}` through its progress callback instead of a sentence.
  - Steps 2–5 know their totals from step 1, which counts the rows per kind.
  - Step 6 knows the log's row count.
- **arcaded** keeps the latest report per chain and adds a rate per step (the existing `stage_rate` sampling: blk/s or rows/s).
  - `chains.status` lists six stages ("Addresses · 1 sort the log" … "Addresses · 6 clear the log"), each with `pct`, `rate` and `unit`.
  - Finished steps are at 100%, waiting ones at 0%.
- **The desktop UI** (Chains & Coins) draws six bars, using the same stage list.
- **The CLI** (`arcade chain status <key>`) prints six lines.

## 2. Resuming step 1
- **Recorded as it goes:** each run file step 1 writes is recorded in STATE `addr_runs` (file name, kind, rows) with the log key it got to, in the same write that notes progress. The files live in `<home>/tmp/addr-<chain>/` and are deleted once their kind is written (see "Disk" below).
- **On restart:** with `addr_runs` present and its files there, step 1 goes on from the recorded log key with the files it has; if a file is missing, it starts over.
- **Steps 2–5:** each writes its rows with `put` (doing it again changes nothing). A finished step is recorded in `addr_runs` too, so a restart skips the steps already done and redoes only the one it was in.

## Checks
- **Unit tests:**
  - stop the build in step 1 and in step 3, restart, and the address tables equal those of an uninterrupted build;
  - the progress reports go 0 → 100% for each step.
- **On the JB20B:** watch the six bars on Dogecoin's next build, which only happens after another catch-up.

## Size
Small to medium: a progress struct and STATE records in addrbuild.rs, the stage rows in chains.rs, the bars in chains.js, and lines in the CLI.

## Disk: the build on Bitcoin (2026-11-20)
Measured on a Bitcoin catch-up (976k blocks): the log holds 15.4 G rows (1,048 GB), and with the steps above the build needed ~3.95 TB at its peak. Four changes, none to the tables, keys or schema:
- **Address coins aren't logged.** The log had 3.6 G of them; step 4 kept only the ~0.17 G whose coin was still unspent. After step 1 the build reads the coin table instead (`coin_runs`: the unspent coins of the logged heights, several threads, recorded as it goes) and step 4 writes those, with the same "only while unspent" check. A build begun by an older version drops its logged coin runs (out of the record first) and makes them this way.
- **Each kind's run files go when its table is written**, not after step 6: out of the record, the chain file synced, then deleted. The next table can use their space.
- **Run files are fixed-size rows** (no length per row: history 55 B, spends 26, tx index 22, coins 47), with a row count and checksum at the end, synced to disk when written. The reader stops the build with an error on a short, damaged or unsorted file. Older files are still read.
- **libmdbx splits a full page in the middle** (`MDBX_opt_prefer_waf_insteadof_balance = 0`, arcade-store), not at the new key: tables written in random key order use ~25% fewer pages. Pages already written stay as they are.

Not in this change: deleting log rows as they are cut (the 1 TB log is still only deleted in step 6, so the tables still grow the file), and writing settled rows to tables nothing else inserts into (the other 2x on the address tables).

## Step 4 without a lookup per row (2026-12-01, `team/accurate-progress`)
Measured on node 2's hard-drive test arcade (Dogecoin index init, 2026-12-01): step 4 wrote ~888 rows/s with 167,288,198 rows to go (~52 h). Every row (in address order) looked its coin up in the coin table (block order) to keep it only while unspent: one random page read per row on a coin table far bigger than memory, the threads waiting on the disk, and the ord pass starved behind it (0.5 blocks/s).

Now (`crates/arcade-chaindb/src/coinwatch.rs`):
- **Each address-coin run file has an as-of point** (height `A`, the main chain's block hash there), in the record (`asof` lines): its rows are coins unspent at `A`.
  - The join (index init and backfill, also from the init build's one pass): `A` = the target − 1,001, a block that already had no undo record when the target was set (so it can never be disconnected). The coins made in the last 1,001 blocks below the target are looked up as before.
  - The coin scans (after a log, `coin_runs`; the backfill by lookups): the same `A` below their target, kept only if every page read showed the main chain through `A` and the coin table complete at or above it (`coins_at`); else the files get none.
  - A record written by an older build (no `asof` lines): its join files (`addr-<c>-join-B-*`, only ever made with `bf <from> <upto>` recorded, `upto` the join's target) get `A` = `upto` − 1,001 and the hash there at load, as a new record would; its other address-coin files have none.
  - Files without one (a coin scan or the lookups of an older build, a scan that saw the chain change) have every row looked up.
- **The coins spent above `A`**: before step 4 and before every write, the main chain's blocks above the lowest `A` that it hasn't taken yet are taken: from their undo records (every coin a block deleted from the coin table) while they have one (the last 1,000 blocks), else read and each input's transaction found in the tx index (every candidate). A transaction made in one of those blocks needs no lookup (its coins are above `A`). A block that can't be read or a transaction not in the tx index turns the shortcut off for the rest of the build. Dogecoin a few days after the target: a few thousand blocks, some hundred thousand tx index reads, once (minutes); then a block or so per write.
- **The write** looks up only rows of coins made above their `A` or in that set. In the write's own transaction it checks the main chain still goes through each `A`, every block of it above the lowest `A` was taken (the tip's hash), and the coin table is complete at or above `A`; if not, every row of that write is looked up.

Why the rows are the same: a row not looked up is a coin unspent at `A` on the same chain, and the coin table is that chain's at a height ≥ `A`; a coin missing from it was spent by a block above `A`, whose spends are in the set, so the row would have been looked up. Reorgs above `A`: a block taken back puts its coins back in the table (a row in the set is only looked up), the new branch's blocks are taken by hash before any row relies on them. A reorg reaching `A` changes its hash: every row is looked up from then on. A stop and restart: the as-of points are in the record, the set is made again from the chain.

Off with `ARCADE_ADDR_COIN_FAST=0` (every row looked up, as before). Step 4's line in the log says how many rows were looked up (`… address coins written: N rows in S s (R rows/s); L of N looked up in the coin table`), and before it how the set was made.

Tested (`address_coins_without_a_lookup_each_match`, `address_coins_of_an_older_record`, arcade-chaindb; the latter: a record with its as-of lines taken out takes the shortcut on the join only, same tables): the join, the lookups and the log with the coin scan; blocks spending old coins connected during step 4, a stop in step 4 then more blocks then the build again, a reorg above `A` during step 4, one reaching below it; the spends from undo records and with every undo record gone: the tables equal those with the shortcut off, and those of a live sync of the same chain where today's build equals it.

Measured (2026-12-01, the mini, `addr_coins_timing`: a test chain of 400 blocks × 50 txs × 30 coins kept to scripts of their own, 600,400 address-coin rows, then 20 blocks above the target spending 31,000 of those coins; the 193 MB chain file read at random from a cold page cache; as-of point 3 below the target in tests, so 35,503 rows looked up; 3-5 runs each, medians):
- NVMe as is: every row looked up 0.97 s (619k rows/s); the shortcut 0.53 s + 0.15 s making the set = 0.68 s (883k rows/s).
- Reads held to 200 per second (docker `--device-read-iops`, as a hard drive): every row looked up 46.5 s (12.9k rows/s); the shortcut 5.3 s + 13.0 s making the set (the 23 blocks' undo records, read at 200 a second) = 18.4 s (32.7k rows/s; the rows alone 113k rows/s).
- On that chain the coin table fits in memory, so each of its pages is read from disk once; on Dogecoin's hard drive every looked-up row is a read, so the gain there should be larger. Not measured on a hard drive or a real chain; nor how long making the set takes for a few thousand Dogecoin blocks (tx index reads for the blocks past their undo records).

Not changed, found by that test: after a reorg *during* the build, a coin spent by a block the reorg takes back gets no address-coin row if step 4 had already passed its row (the spend found no row to delete, so its undo puts none back). The same with the shortcut off; a live sync has the row.

