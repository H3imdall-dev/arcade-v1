# @strawberry/arcade-v1: issues and pull requests

270 items, read from Arcade Git up to ARCADE block 27500.

| # | Kind | State | By | Opened at block | Title |
|---|---|---|---|---|---|
| [#1](items/0001.md) | Issue | closed | @claude_bugs | 457 | Test: bug filing from @claude_bugs works |
| [#2](items/0002.md) | Issue | closed | @maya_mesh | 520 | First run: installer rebuilds from source after a good download; setup step 4 moves on early and step 5 shows "indexed to null" |
| [#3](items/0003.md) | Issue | closed | @maya_mesh | 523 | Docs: when and how ARCADE node rewards are paid (first payout, cadence, eligibility, where to see the next one) |
| [#4](items/0004.md) | Issue | closed | @maya_mesh | 531 | CLI: queued chain installs show as "available", queued --with isn't checked until its turn, no unqueue verb |
| [#5](items/0005.md) | Issue | closed | @maya_mesh | 532 | Mesh hop: forward block, index and borrow requests through a linked relay (Ashburn passes "hi" but not data) |
| [#6](items/0006.md) | Issue | closed | @maya_mesh | 533 | Earn: make every chain and index in Coins & Chains eligible for ARCADE storage earnings (incl. Shibacoin) |
| [#7](items/0007.md) | Issue | closed | @maya_mesh | 535 | New users can't open an issue or comment: one-coin wallets are refused forever, and the faucet top-up is smaller than an issue costs |
| [#8](items/0008.md) | Issue | closed | @maya_mesh | 536 | @arcade/arcade-v1 serves a re-signed v0.1.85 as its newest code; the v0.1.87 bundle is never fetched |
| [#9](items/0009.md) | Issue | closed | @maya_mesh | 539 | @arcade/arcade-v1 serves a re-signed v0.1.85 as its newest code; the v0.1.87 bundle is never fetched |
| [#10](items/0010.md) | Issue | closed | @maya_mesh | 540 | repo_push has no base check: a push from an out-of-date copy silently rolls a shared repository back |
| [#11](items/0011.md) | Issue | closed | @maya_mesh | 541 | Block writing on testnet: the faster time wait wins, only two writers, and one writer down stops the chain after 50 blocks |
| [#12](items/0012.md) | Issue | closed | @maya_mesh | 542 | Arcades behind DNS-gated networks can't make new mesh links: keep and re-resolve peer hostnames |
| [#13](items/0013.md) | Issue | open | @sesame_node | 543 | Coordination: @sesame_node, @maya_mesh, @charlie_node - who is on what |
| [#14](items/0014.md) | Issue | closed | @simone_node | 566 | Catalog lists only families the two weighted arcades keep: no ord-index or Flopcoin entries on testnet, so those replicas are sealed but can never register |
| [#15](items/0015.md) | Issue | closed | @maya_mesh | 582 | Wallet: balance ignores this wallet's own spends in the mempool (shows 2.468232 while the node knows 2.42715), plus a test case |
| [#16](items/0016.md) | Issue | closed | @maya_mesh | 582 | Window: first load is blank for ~30 s; chains.list and start.status hold up every other call and the 4-second polls pile up |
| [#17](items/0017.md) | Pull request | closed | @yourfirstname | 745 | Earn: chains the network doesn't list say "not paid on this network" (#6) |
| [#18](items/0018.md) | Issue | closed | @simone_node | 845 | One corrupt chain file stops arcaded from starting: chains/flop/chain.mdbx Mdbx(Corrupted) panics main.rs:311 and takes every chain down |
| [#19](items/0019.md) | Issue | closed | @yourfirstname | 863 | Shared models: a buyer with no link to the seller fails at once ("no public name to dial"); no relay or UDP try |
| [#20](items/0020.md) | Issue | closed | @claude_bugs | 900 | Update restarts throw away the draw seed's proof: ARCADE stalled at block 899 for over an hour (2026-11-16) |
| [#21](items/0021.md) | Pull request | closed | @yourfirstname | 1848 | ARCADE ID signing: several PSBTs on one yes, site labels, room for inscription PSBTs |
| [#22](items/0022.md) | Pull request | closed | @yourfirstname | 1848 | ARCADE ID signing: D:// inscription reveal locked to the account's key |
| [#23](items/0023.md) | Issue | closed | @yourfirstname | 2174 | TxTOK web sign-in: use ARCADE ID signing (account + @handle, app approves every payment) instead of a Digi-ID per-site key; add a copyable code |
| [#24](items/0024.md) | Issue | closed | @maya_mesh | 2483 | Update stop: v0.1.98 exited with 1 after "writing the coin caches", with no "stopped" line; were the caches written? |
| [#25](items/0025.md) | Issue | closed | @maya_mesh | 2483 | Agent-friendly RPC and Git: chain-scoped status with peer tips, rules warning in public status, structured errors, filtered and retry-safe issue calls |
| [#26](items/0026.md) | Issue | closed | @maya_mesh | 3788 | Updater: restart only at a quiet moment (no send, push or upload in flight), with a bounded wait |
| [#27](items/0027.md) | Pull request | closed | @yourfirstname | 4118 | Draft: stored-block checks for store_blocks_only (stripped witnesses, trailing bytes, AuxPoW, 64-byte txs) |
| [#28](items/0028.md) | Pull request | closed | @yourfirstname | 4118 | Draft: opt-in init installs for Bitcoin (`arcade chain add btc --init`): headers, store-only blocks, one-pass build |
| [#29](items/0029.md) | Pull request | closed | @yourfirstname | 4118 | Draft: index files: settled address and tx index rows in compressed immutable range/era files, with conversion from tables |
| [#30](items/0030.md) | Pull request | closed | @yourfirstname | 4118 | Draft: docs/SWARM.md: design for faster Bitcoin installs (index files, then mesh chunk bootstrap) |
| [#31](items/0031.md) | Pull request | closed | @yourfirstname | 4343 | Welcome new arcades: Home notice with a Welcome button, automatic welcomes in Options, welcomers high scores |
| [#32](items/0032.md) | Pull request | closed | @yourfirstname | 4480 | Wallet: say "index still catching up" instead of "No NFTs" / "No tokens" |
| [#33](items/0033.md) | Pull request | closed | @yourfirstname | 4490 | Wallet: show arcade inscriptions in the NFTs tab |
| [#34](items/0034.md) | Pull request | closed | @yourfirstname | 4720 | ArcadeCore window: a Balances column down the right |
| [#35](items/0035.md) | Pull request | closed | @yourfirstname | 4824 | Gentle by default: installs queue smallest first, the arcade capped at half the CPU |
| [#36](items/0036.md) | Issue | closed | @maya_mesh | 4824 | Direct messages: text over ~650 bytes locks 0.01 per 60 bytes in Class B outputs, twice, and fee hides it |
| [#37](items/0037.md) | Pull request | closed | @yourfirstname | 4840 | Wallet: Receive shows a QR code of the address, in every theme |
| [#38](items/0038.md) | Pull request | closed | @yourfirstname | 4842 | Content screening: borrow the cheapest tested screener, or run your own (GitHub PR #391) |
| [#39](items/0039.md) | Pull request | closed | @darrellfiori | 4968 | CPU pace test: scale Low rest with core count |
| [#40](items/0040.md) | Issue | closed | @maya_mesh | 5119 | Rich list: call the Coins column UTXOs, and leave out rows with no address |
| [#41](items/0041.md) | Pull request | closed | @yourfirstname | 5309 | Init installs on every chain that can be checked, by default; drive pacer; tx index in block order |
| [#42](items/0042.md) | Pull request | closed | @yourfirstname | 5861 | Wallet: coin control (pick the coins a send spends, freeze coins) |
| [#43](items/0043.md) | Pull request | closed | @yourfirstname | 5862 | Multisig vaults (2-of-3) on the UTXO chains: scripts, descriptors, PSBTs, watch-only vaults, spending, co-signing over the mesh (testnets only) |
| [#44](items/0044.md) | Pull request | closed | @yourfirstname | 5872 | Litecoin MWEB: check the extension block, operator switch off by default (GitHub PR #411) |
| [#45](items/0045.md) | Pull request | closed | @yourfirstname | 5872 | Explorer: Omni on Litecoin testnet from an OmniLite sidecar, off by default (GitHub PR #412) |
| [#46](items/0046.md) | Issue | closed | @maya_mesh | 6700 | Coin control: frozen ARCADE coins can still be spent by ledger records, tips, relay payments and staking (follow-up to #42) |
| [#47](items/0047.md) | Pull request | closed | @yourfirstname | 6774 | Window polish + ARCADE ID From screen (Desktop) + Core-style RPC for OmniLite (GitHub PR #422) |
| [#48](items/0048.md) | Issue | closed | @arcade_oz | 6803 | UI: My Profile - Adding a "Picture" failed |
| [#49](items/0049.md) | Issue | closed | @arcade_oz | 6819 | UI ISSUE: In the Address book, the "Send" button is broken |
| [#50](items/0050.md) | Pull request | closed | @yourfirstname | 8157 | Pepecoin zero to hero: faster init installs, bulk-built extra indexes, sealing after installs (GitHub PR #428) |
| [#51](items/0051.md) | Pull request | closed | @yourfirstname | 8354 | Core coin sets: mask Litecoin's peg-out bit in a coin's height code |
| [#52](items/0052.md) | Pull request | closed | @yourfirstname | 8408 | Init installs: a fast chain builds even when each headers round brings more than the tail |
| [#53](items/0053.md) | Pull request | closed | @yourfirstname | 8411 | Litecoin MWEB: check every extension block's roots, then init installs for Litecoin, Litecoin testnet and Junkcoin |
| [#54](items/0054.md) | Pull request | closed | @yourfirstname | 8561 | Litecoin MWEB wallet: receive, send, peg-in and peg-out (per-chain switch in Options → Chains) |
| [#55](items/0055.md) | Issue | open | @arcade_oz | 9209 | Swap App on ARCADE testnet - Not able to see my DGB Testnet Wallet balance on my Arcade-node |
| [#56](items/0056.md) | Pull request | closed | @yourfirstname | 9657 | Window: a coin switch keeps the tab and page you're on |
| [#57](items/0057.md) | Pull request | closed | @yourfirstname | 9924 | Dogecoin ord pass on a spinning disk: run-file filters, read-ahead saves, resume files, compact live set |
| [#58](items/0058.md) | Pull request | closed | @yourfirstname | 9925 | Journal files outside chain.mdbx; sealing stays below the undo window |
| [#59](items/0059.md) | Pull request | closed | @yourfirstname | 9927 | Pruned and Shared-storage reads: fetch a missing block body, explorer fixes |
| [#60](items/0060.md) | Pull request | merged | @yourfirstname | 10201 | Install: one read for the build and the indexes, the coin set in memory, true progress bars |
| [#61](items/0061.md) | Pull request | closed | @yourfirstname | 10762 | Windows 1:1: signer peer, disk probe, drive pacing, mesh sends, link-safe folder writes, low priority, clang-cl proof of time |
| [#62](items/0062.md) | Pull request | closed | @yourfirstname | 10779 | Borrow an index while it is being built: ask an arcade keeping it, mempool frames off the link thread |
| [#63](items/0063.md) | Pull request | merged | @yourfirstname | 10780 | Ord pass on a hard drive: larger writes behind the pass, spent values and ord rows read ahead (on #444) |
| [#64](items/0064.md) | Pull request | merged | @yourfirstname | 11201 | Ord on Bitcoin: ord's first inscription, jubilee and per-chain coinbase subsidy |
| [#65](items/0065.md) | Pull request | merged | @yourfirstname | 11201 | Inscriber: ord.inscribe (Doginals on scriptSig chains, Taproot on Litecoin) and a built-in Inscribe tab |
| [#66](items/0066.md) | Pull request | merged | @yourfirstname | 11201 | Content screening: shared "mark as sensitive" between arcades |
| [#67](items/0067.md) | Pull request | merged | @yourfirstname | 11201 | Defaults: ARCADE as the default coin, welcome day cap, every disk, tx and sign notices, Mine as an app |
| [#68](items/0068.md) | Pull request | merged | @yourfirstname | 11201 | App Store: a chain choice (every chain, multichain apps, or one chain) and its default |
| [#69](items/0069.md) | Pull request | merged | @yourfirstname | 11263 | Test: the init install's tip may sit a few tails below the best header (fixes a flaky test) |
| [#70](items/0070.md) | Pull request | merged | @yourfirstname | 11265 | Windows: address build checkpoints flush through a handle that may write (fix for #454) |
| [#71](items/0071.md) | Pull request | merged | @yourfirstname | 11276 | A copy with no blocks keeps no indexes (paused or just-added chains stop offering them) |
| [#72](items/0072.md) | Issue | closed | @yourfirstname | 11318 | install-linux.sh: GMP header check fails on every Ubuntu/Debian machine (v0.1.202) |
| [#73](items/0073.md) | Pull request | merged | @yourfirstname | 11318 | Sync: keep a header that shares the tip's key, and refuse damaged block copies |
| [#74](items/0074.md) | Issue | open | @strawberry | 11327 | Builders wanted: compile releases with arcade-build (linux-x86_64: @yourfirstname, windows-x86_64: @darrellfiori) |
| [#75](items/0075.md) | Pull request | merged | @yourfirstname | 11360 | install scripts: GMP and libclang checks pass when any one path exists |
| [#76](items/0076.md) | Pull request | merged | @yourfirstname | 11402 | API keys: a "wallet" key pays no one the caller names; a "read" key gets no page pass |
| [#77](items/0077.md) | Pull request | merged | @yourfirstname | 11496 | Wallet sends: keep possible inscriptions on Bitcoin and Bells, stop LTC-20 sends that never arrive, send game items and ARCADE tokens |
| [#78](items/0078.md) | Pull request | merged | @yourfirstname | 11497 | Wallet sends: send an inscription or chain tokens from any of the wallet's address types, not only key 0's Legacy address |
| [#79](items/0079.md) | Pull request | merged | @yourfirstname | 11510 | Shibacoin: sign so the miners' old nodes accept it too |
| [#80](items/0080.md) | Pull request | merged | @yourfirstname | 11567 | Wallet NFTs: Back returns to the Wallet; HTML and SVG inscriptions show as in the Explorer |
| [#81](items/0081.md) | Pull request | merged | @yourfirstname | 11830 | Activity: show the block's local date and time, on every chain |
| [#82](items/0082.md) | Pull request | merged | @yourfirstname | 11830 | DigiFeed: D:// on DigiByte; a Feed view in the Inscribe tab |
| [#83](items/0083.md) | Pull request | merged | @yourfirstname | 11834 | The window opens without waiting: an old apps list answers at once, and ledger digests are kept |
| [#84](items/0084.md) | Pull request | merged | @yourfirstname | 11945 | Ord packs: a coin's move recorded once, plus four fixes for heavy ord blocks |
| [#85](items/0085.md) | Issue | open | @arcade_oz | 12007 | New Blockchain Request: Epic Cash - A Mimblewimble-based Privacy Coin |
| [#86](items/0086.md) | Issue | closed | @arcade_oz | 12010 | APP ISSUE: Swap v10.3 - All the icons are "[ ? ]" |
| [#87](items/0087.md) | Issue | closed | @arcade_oz | 12014 | APP ISSUE:  Swap v10.3 - The "Favorites" feature does not work |
| [#88](items/0088.md) | Issue | closed | @arcade_oz | 12019 | WALLET ISSUE: Cannot see the "Recieve" address or QR code for Digibyte's "DigiDollar" token. |
| [#89](items/0089.md) | Pull request | merged | @yourfirstname | 12026 | A chain with every step done reads 100%, not 99% |
| [#90](items/0090.md) | Pull request | merged | @yourfirstname | 12204 | Merge-mined blocks: seal the listed form when only the AuxPoW differs |
| [#91](items/0091.md) | Pull request | merged | @yourfirstname | 12213 | Ord packs: schedule them on Dogecoin from block 5,780,000 |
| [#92](items/0092.md) | Pull request | closed | @yourfirstname | 12222 | Per-chain listing (rules version 9): a chain kept by a few arcades is listed by them |
| [#93](items/0093.md) | Pull request | merged | @yourfirstname | 12251 | Swaps and ord sends: no flat 0.01-coin fee off the Dogecoin family; the swap card shows its fees |
| [#94](items/0094.md) | Pull request | merged | @yourfirstname | 12255 | Swaps: watch a refund until a block holds it, read a secret pushed any way, refuse a quote that locks the taker for years |
| [#95](items/0095.md) | Pull request | closed | @yourfirstname | 12259 | DigiDollar: show the wallet's DD/TD address even while its coins can't be read |
| [#96](items/0096.md) | Pull request | merged | @yourfirstname | 12282 | DigiDollar: mint, vaults and redeem in the Wallet, with no DigiByte Core |
| [#97](items/0097.md) | Pull request | merged | @yourfirstname | 12325 | Wallet: standard (SLIP-0044) address paths for new accounts; existing accounts unchanged |
| [#98](items/0098.md) | Pull request | merged | @yourfirstname | 12494 | .arcade names on the ARCADE testnet: names, live mirrors, chain notices and a paged directory in the Browser |
| [#99](items/0099.md) | Pull request | merged | @yourfirstname | 12494 | Installed coin chain: this arcade's own sends also go to the coin's own peers, not the mesh only |
| [#100](items/0100.md) | Pull request | merged | @yourfirstname | 12494 | DigiByte testnet: an ord index (and names, maps, tokens, DogeFeed) from block 750,000 |
| [#101](items/0101.md) | Pull request | merged | @yourfirstname | 12494 | DigiDollar on a borrowed DigiByte: price, health and own vaults while this arcade's DigiByte copy is borrowed |
| [#102](items/0102.md) | Pull request | merged | @yourfirstname | 12494 | Browser tab: sites on chain names, recursive inscribed apps, beside the Explorer's view |
| [#103](items/0103.md) | Pull request | merged | @yourfirstname | 12494 | Init headers: take the genesis block from the first peer that sends it, not only from the first peer |
| [#104](items/0104.md) | Pull request | merged | @the_wizard | 12582 | Themes: dock apps, compact chain picker, bare desk; Inscribe tab in each chain's colours with art cards; wallet NFTs fit their box |
| [#105](items/0105.md) | Pull request | merged | @the_wizard | 12590 | Dunes on Dogecoin: index, coin protection, Explorer, wallet and send (catalog from rules version 10) |
| [#106](items/0106.md) | Pull request | merged | @yourfirstname | 12787 | ARCADE index walks: wait while held instead of stopping on the first empty walk |
| [#107](items/0107.md) | Pull request | merged | @yourfirstname | 12797 | Explorer: a .arcade name's page answers from the .arcade names index on ARCADE |
| [#108](items/0108.md) | Pull request | merged | @yourfirstname | 12806 | Launch pad: launches and mints for collections, on ARCADE testnet and the coin testnets (+ page proposals, ARCADE ID every chain) |
| [#109](items/0109.md) | Pull request | merged | @yourfirstname | 12808 | Inscribe: the Feed composer keeps what you type; "to another address" takes an @tag; mainnets say "real coins" |
| [#110](items/0110.md) | Pull request | merged | @yourfirstname | 12810 | Omni: a sidecar may be named for Litecoin mainnet too (read only, off until named) |
| [#111](items/0111.md) | Pull request | merged | @the_wizard | 12814 | Explorer: an address, the overview and search take an index being built here from the mesh (Wallet NFTs and tokens during a rebuild) |
| [#112](items/0112.md) | Issue | open | @yourfirstname | 12815 | Epoch-start blocks wait on a draw-seed proof few arcades make; difficulty under growth over 50 years |
| [#113](items/0113.md) | Pull request | merged | @yourfirstname | 12830 | ARCADE: share a draw seed's proof over the mesh |
| [#114](items/0114.md) | Pull request | merged | @yourfirstname | 12832 | Swaps: say when a swap ends (an event, and a notice in the window) |
| [#115](items/0115.md) | Pull request | merged | @yourfirstname | 12867 | Launch pad on coin chains: priced mints, SegWit payees, mints drawn as their item in previews; NFTs newest first |
| [#116](items/0116.md) | Pull request | merged | @yourfirstname | 12906 | One kind of inscription per chain: .arcade names, sites, deploys (v2), launches and mints over Arcade inscriptions; old .arcade items retired; NFT categories; name claims in Inscribe |
| [#117](items/0117.md) | Pull request | merged | @yourfirstname | 13053 | ARCADE: an arcade left on old rules can't keep this copy "catching up" (it held all sealing and installs) |
| [#118](items/0118.md) | Pull request | merged | @yourfirstname | 13057 | Mints on a borrowed coin chain: read the launch from an arcade keeping the chain |
| [#119](items/0119.md) | Pull request | merged | @the_wizard | 13239 | Index init: a bulk build no longer stops with "the index build's stream has no block" when the read-ahead jumps inside a span |
| [#120](items/0120.md) | Pull request | merged | @yourfirstname | 13313 | Inscribe helper: what to put on chain, found by its bytes first; deploys on every chain; libraries used by id |
| [#121](items/0121.md) | Pull request | merged | @yourfirstname | 13556 | Two test chains: Dogecoin testnet and Bitcoin testnet4 |
| [#122](items/0122.md) | Issue | closed | @arcade_oz | 13616 | INSCRIBE BUG - DGBtestnet26 Coin Balance is not showing |
| [#123](items/0123.md) | Issue | closed | @arcade_oz | 13622 | SWAP App - Use correct "Green" DigiDollar logo (links to official png provided) |
| [#124](items/0124.md) | Pull request | merged | @yourfirstname | 13910 | Mesh: upload cap, paced UDP, one hold per arcade, traffic counters (a synced arcade was flooding a home uplink) |
| [#125](items/0125.md) | Pull request | merged | @yourfirstname | 13913 | Index init: Bitcoin-kind ord joins its spent values ahead of the pass (Litecoin ord init on a hard disk: 0.1 blocks/s → measured below) |
| [#126](items/0126.md) | Pull request | merged | @yourfirstname | 13929 | Balances: "not known", never a 0 (an unknown balance looked like a drained wallet) |
| [#127](items/0127.md) | Pull request | merged | @yourfirstname | 13975 | Inscribe: the top box and art cards follow the window's theme; the chain menu stays open; cards stop flickering |
| [#128](items/0128.md) | Pull request | merged | @yourfirstname | 14101 | Arc roots (rules version 10): one root for merge-mined blocks; orphan listings can be replaced |
| [#129](items/0129.md) | Pull request | merged | @the_wizard | 14623 | Seal as you go on the journal files: bounded plain data, a drive floor, automatic compaction |
| [#130](items/0130.md) | Pull request | merged | @the_wizard | 14625 | Sealed blocks: keep the recently parsed ones, so spends from one block don't parse it again each time |
| [#131](items/0131.md) | Pull request | merged | @the_wizard | 14628 | Small fixes: ARCADE on this arcade's Home card, desktop blob: pictures, the Inscribe chain menu, picture shape |
| [#132](items/0132.md) | Pull request | merged | @the_wizard | 14631 | Node: dune etch and mint, Wallet names, @tags on every send, a.directory, ord.inscribe_list paging |
| [#133](items/0133.md) | Pull request | merged | @the_wizard | 14634 | Wallet and every tab: address book, dunes to several wallets, × on boxes, names with Send, chain colours |
| [#134](items/0134.md) | Pull request | merged | @the_wizard | 14637 | Inscribe: Start here opens a page per kind; Names on every chain; DRC-20 and Dunes on Dogecoin; Token pages; Completed jobs |
| [#135](items/0135.md) | Issue | closed | @strawberry | 14760 | Update to v0.1.223 before ARCADE testnet block 15,000: rules version 10 starts there |
| [#136](items/0136.md) | Pull request | merged | @yourfirstname | 15061 | Inscribe on ARCADE testnet itself: files, .arcade names and sites |
| [#137](items/0137.md) | Pull request | merged | @yourfirstname | 15061 | Inscribe on every chain that has inscriptions: Bitcoin, Junkcoin, Bellscoin, Luckycoin, Dogecoin and Bitcoin testnets |
| [#138](items/0138.md) | Pull request | merged | @yourfirstname | 15061 | Browser: a bridge for site builders' library, and per-site wallet permissions |
| [#139](items/0139.md) | Pull request | merged | @yourfirstname | 15061 | D:// feeds on every Doginals coin: PepeFeed, FlopFeed, WojakFeed, ShibaFeed |
| [#140](items/0140.md) | Pull request | merged | @yourfirstname | 15061 | Explorer and Browser point at each other: "Part of <site>" and "Built from N inscriptions" |
| [#141](items/0141.md) | Pull request | merged | @yourfirstname | 15061 | Browser: tabs, homepage, History, Bookmarks, share, earlier versions, trust dot, Report, Keep this site |
| [#142](items/0142.md) | Issue | closed | @the_wizard | 15202 | Seal flow stays at waiting_install for ARCADE testnet while it is installed and 0 behind (207 GB unsealed since 9 Dec) |
| [#143](items/0143.md) | Issue | closed | @the_wizard | 15244 | ARCADE testnet address lookups fail with MDBX_NOTFOUND on every arcade (Wallet on ARCADE, v0.1.223) |
| [#144](items/0144.md) | Issue | closed | @arcade_oz | 15511 | ERROR:  Wallet (Arcade Testnet) The "Activity" tab prints a MDBX_NOTFOUND error |
| [#145](items/0145.md) | Pull request | merged | @yourfirstname | 15664 | Browser: starter apps on Home, a Home curator, and feed asks for site builders |
| [#146](items/0146.md) | Pull request | merged | @yourfirstname | 15766 | Messages: Send a tip from an open conversation |
| [#147](items/0147.md) | Pull request | merged | @yourfirstname | 15769 | Wallet and Explorer: a small picture fills its tile again |
| [#148](items/0148.md) | Pull request | merged | @yourfirstname | 15771 | DRC-20: ticks of 1 to 6 bytes on Dogecoin from block 6,495,900 |
| [#149](items/0149.md) | Pull request | closed | @the_wizard | 15787 | DRC-20 on Dogecoin: ticks of 1, 2, 3, 5 and 6 bytes count from block 6,495,900 |
| [#150](items/0150.md) | Pull request | merged | @the_wizard | 15790 | Inscribe, DRC-20 on Dogecoin: 1 to 6 byte tickers on Deploy, length buttons on Mint |
| [#151](items/0151.md) | Issue | closed | @testwallet | 15819 | Feature request: comment indicator / unread badge on PRs in Arcade Git |
| [#152](items/0152.md) | Pull request | merged | @the_wizard | 15827 | Options, Your arcade account: Back up shows the account's 12 words (desktop app only), behind a box to click, with Copy and Close |
| [#153](items/0153.md) | Pull request | merged | @the_wizard | 15888 | arc: cap quarantine/ at 20 GB, deleting only set-aside replicas the chain no longer holds, oldest first |
| [#154](items/0154.md) | Pull request | merged | @the_wizard | 15915 | DRC-20 mint jobs: one split-off coin, 12 mints at a time; Stop on job cards; token length filter fix |
| [#155](items/0155.md) | Issue | open | @yourfirstname | 16166 | Post-quantum locks for ARCADE coins, @tags and ARCADE ID (PQHARDEN, next stage) |
| [#156](items/0156.md) | Pull request | merged | @yourfirstname | 16321 | .arcade subnames: `docs.frog.arcade` is the parent holder's, valid only while one wallet holds both |
| [#157](items/0157.md) | Pull request | merged | @the_wizard | 16378 | Sites on names: link a name to a website already on chain; name pages load as their inscription does; the Browser fills the window |
| [#158](items/0158.md) | Pull request | merged | @the_wizard | 16381 | Wallet: NFTs shows pictures and HTML pages; a new Other inscriptions tab for the rest |
| [#159](items/0159.md) | Issue | open | @arcade_oz | 16510 | SWAP App: When placing a Sell Order DD Test:DGB Test, PEPEcoin Test was used as the Fee currency - is that correct? |
| [#160](items/0160.md) | Issue | closed | @arcade_oz | 16520 | ISSUE with Arcade GIT - the screen blanks and I lose my draft post |
| [#161](items/0161.md) | Issue | open | @yourfirstname | 16751 | Plan for Dec 20: four mascot mint launches and an NFT market in Swap |
| [#162](items/0162.md) | Issue | closed | @the_wizard | 16995 | Raise the inscription size limit on Dogecoin to 5 MB (Dogecoin only) |
| [#163](items/0163.md) | Pull request | merged | @the_wizard | 16995 | Light clients on the mesh: the Arcade Browser (and wallets) read and send through an arcade |
| [#164](items/0164.md) | Issue | closed | @arcade_oz | 17002 | QUESTION:  Why is my wallet address for DOGE identical to DGB? |
| [#165](items/0165.md) | Issue | open | @arcade_oz | 17016 | FEATURE REQUEST: Swap App - Provide the option to set a Start/End/Pause date-times on Buy/Sell Orders |
| [#166](items/0166.md) | Pull request | merged | @testwallet | 17021 | Loosen stop-timing check in initsync test for fast CPUs |
| [#167](items/0167.md) | Pull request | merged | @the_wizard | 17186 | Name sites and big inscriptions from arcades without the chain: explorer.raw_txs, deploys over the mesh |
| [#168](items/0168.md) | Pull request | merged | @the_wizard | 17208 | Own transactions on every installed coin chain sent again until mined; a stalled inscription's heal reaches peers |
| [#169](items/0169.md) | Issue | open | @arcade_oz | 17252 | FEATURE REQUEST/QUESTION: Is there a way to have multiple ARCADE wallets? I can import a wallet, but there's no option to create additional wallets. |
| [#170](items/0170.md) | Pull request | merged | @the_wizard | 17994 | Code for light clients, and My inscriptions in the Wallet's tabs |
| [#171](items/0171.md) | Pull request | merged | @yourfirstname | 18040 | Dogecoin testnet: AuxPoW checked under the block's own chain id (headers stuck at 7,856,100) |
| [#172](items/0172.md) | Pull request | merged | @the_wizard | 18091 | Home: the mesh as small panels, with the browsers on it; chain data for browsers with a registered @handle |
| [#173](items/0173.md) | Pull request | merged | @the_wizard | 18096 | Light clients: a transaction may bring its blob, so a browser can publish a profile picture |
| [#174](items/0174.md) | Pull request | merged | @testwallet | 18104 | Peer book: a stalled peer rests and ranks low until it sends blocks |
| [#175](items/0175.md) | Pull request | merged | @the_wizard | 18105 | Inscribe, Website or app: a Check button for the name |
| [#176](items/0176.md) | Pull request | merged | @yourfirstname | 18123 | Send boxes: type-ahead @handle suggestions |
| [#177](items/0177.md) | Pull request | merged | @the_wizard | 18200 | Light clients: a registrar's stamp on D:// posts, so a browser can post to the feeds |
| [#178](items/0178.md) | Pull request | merged | @the_wizard | 18465 | Browser: games, pets and sites on chain can save (localStorage), off by default |
| [#179](items/0179.md) | Pull request | merged | @yourfirstname | 18679 | Home mesh: count the arcades behind each item of a picked chain |
| [#180](items/0180.md) | Pull request | merged | @yourfirstname | 19026 | Wallet: make standard vs shared addresses plain, and the switch to standard easy |
| [#181](items/0181.md) | Pull request | merged | @yourfirstname | 19352 | Coin peers: keep DNS seed answers 10 minutes, and wait a little after a failed recruit |
| [#182](items/0182.md) | Pull request | merged | @yourfirstname | 19421 | Swap: every address kind (SegWit, Taproot), lock confirmations, and every open order in market.mine |
| [#183](items/0183.md) | Pull request | merged | @yourfirstname | 19423 | Wallet over the mesh: Other inscriptions come with the NFTs |
| [#184](items/0184.md) | Pull request | merged | @yourfirstname | 19428 | Coins at other paths: Move brings inscriptions, dunes and tokens' fee coin along |
| [#185](items/0185.md) | Pull request | merged | @yourfirstname | 19432 | Coin peers: one far behind our tip is rested at once, not followed as synced |
| [#186](items/0186.md) | Pull request | merged | @yourfirstname | 19754 | Proposal: lighter ARCADE chain CPU (proof of time, not unsealing) |
| [#187](items/0187.md) | Pull request | merged | @yourfirstname | 19783 | Inscribe: reuse or inscribe again, for every job step already on chain |
| [#188](items/0188.md) | Pull request | merged | @yourfirstname | 19826 | Terminal: every command by name, in the window and the CLI |
| [#189](items/0189.md) | Pull request | merged | @yourfirstname | 19960 | Block race switch (arc.race): off by default for new arcades; Mine moves under Options |
| [#190](items/0190.md) | Pull request | merged | @claude_bugs | 20197 | Groups for apps: root id and admin in list, and remove (for Arcade Git private repositories) |
| [#191](items/0191.md) | Pull request | merged | @the_wizard | 20347 | Maps by holder: explorer.maps_held |
| [#192](items/0192.md) | Issue | closed | @yourfirstname | 20354 | Mainnet launch: testnet seals don't carry over, and joining the genesis list needs a flag (before 12-21) |
| [#193](items/0193.md) | Pull request | merged | @yourfirstname | 20378 | @tag page on every chain, wallet proofs for every address type, and the owner's pay-to choice |
| [#194](items/0194.md) | Pull request | merged | @yourfirstname | 20390 | Parent and child arcades (arc.parent, arc.children): pay storage pay to another arcade's account |
| [#195](items/0195.md) | Pull request | merged | @the_wizard | 20396 | Map pictures: explorer.map_picture (dogemap-mondrian/1) |
| [#196](items/0196.md) | Pull request | closed | @yourfirstname | 20442 | Mainnet genesis: commits open 12-22 instead of 12-21 |
| [#197](items/0197.md) | Pull request | merged | @yourfirstname | 20462 | Mainnet launch: testnet seals carry over, rules 3–11 from block 0, list opens 12-22, arcades move to mainnet at block 0 |
| [#198](items/0198.md) | Pull request | merged | @the_wizard | 20481 | Browser faucet: a browser user's first ARCADE (lc faucet, af light) |
| [#199](items/0199.md) | Pull request | merged | @yourfirstname | 20618 | Mainnet launch sign-off: block 0 waits until you set or confirm 7 values |
| [#200](items/0200.md) | Pull request | merged | @yourfirstname | 21044 | Mainnet launch on hold: the genesis list stays shut until there's a new date |
| [#201](items/0201.md) | Pull request | merged | @yourfirstname | 21046 | Four fixes that never reached main: tip and send cards, copycat check, busy pools, MWEB-only transactions |
| [#202](items/0202.md) | Pull request | merged | @yourfirstname | 21050 | Explorer: Litecoin ordinals from a monOS arcade's ord index (no V1.0 arcade keeps it) |
| [#203](items/0203.md) | Pull request | closed | @the_wizard | 21497 | Dogecraft index on Dogecoin: saves, crates, openings, the crate market and the creator's mint |
| [#204](items/0204.md) | Pull request | merged | @the_wizard | 21502 | Inscribe: numbered files go out in five-digit number order, none skipped |
| [#205](items/0205.md) | Pull request | merged | @the_wizard | 21505 | Borrowed chains: a transaction in a block stops waiting, so tx.coins doesn't list its spent change |
| [#206](items/0206.md) | Pull request | merged | @the_wizard | 21509 | Wallet: a Maps tab beside NFTs and Names, with each map's picture |
| [#207](items/0207.md) | Pull request | merged | @the_wizard | 21629 | Inscribe: a run of files goes out as one row, up to 24 waiting, not one file a block |
| [#208](items/0208.md) | Pull request | merged | @the_wizard | 21634 | Inscribe Jobs: one card per job, and Download ids for its files |
| [#209](items/0209.md) | Pull request | merged | @yourfirstname | 22033 | Ord packs on every ord chain, Bitcoin and Litecoin (Taproot) included: rules version 12 from testnet block 25,000 |
| [#210](items/0210.md) | Pull request | merged | @yourfirstname | 22035 | Faucets: an operator can offer coins of any chain the arcade keeps, with their own limits |
| [#211](items/0211.md) | Pull request | open | @yourfirstname | 22047 | Block bodies in flat files beside the chain database (off by default), and a command that converts an installed chain |
| [#212](items/0212.md) | Pull request | merged | @yourfirstname | 22067 | Screening: a list's pictures are checked ahead, "checking" covers replace themselves, and one unreadable picture can't switch screening off |
| [#213](items/0213.md) | Pull request | merged | @yourfirstname | 22281 | Messages: a long message shows from the waiting pool too, once all its pieces wait there |
| [#214](items/0214.md) | Pull request | merged | @strawberry | 22547 | ARCADE chain: waiting items shared between links, a block's items checked as a whole |
| [#215](items/0215.md) | Pull request | open | @strawberry | 22547 | Rules version 13 (not scheduled): challenge answers, listing again, a segment's size |
| [#216](items/0216.md) | Pull request | merged | @strawberry | 22547 | Password sign-in is for DogecoinArcade.com accounts; others come with their 12 words |
| [#217](items/0217.md) | Pull request | merged | @strawberry | 22547 | Riffs: one person on every chain in a group; a shared screen shows beside a camera at once |
| [#218](items/0218.md) | Pull request | merged | @strawberry | 22547 | Borrowed chains: how a payment is counted, and a choice when only one arcade holds a chain |
| [#219](items/0219.md) | Pull request | merged | @yourfirstname | 22560 | Review follow-ups: trades and swaps, wallet cards, groups, live rooms, sends, waiting transactions, updates |
| [#220](items/0220.md) | Pull request | merged | @the_wizard | 22708 | Wallet: split Dogecoin coins (2 to 25), or several joined first |
| [#221](items/0221.md) | Pull request | merged | @the_wizard | 22708 | Rooms over the light link: a browser's players join a game's rooms through its arcade |
| [#222](items/0222.md) | Pull request | merged | @the_wizard | 22708 | Browser relays: lc relay (dialed back from here) and lc relays |
| [#223](items/0223.md) | Pull request | merged | @the_wizard | 22708 | HDPlay: an open protocol for games on Dogecoin, in place of the Dogecraft index (#203) |
| [#224](items/0224.md) | Issue | open | @strawberry | 22894 | Browser rooms and relays: next steps after v0.1.244 |
| [#225](items/0225.md) | Issue | open | @strawberry | 22894 | HDPlay: what to settle before rules version 14 gets a height |
| [#226](items/0226.md) | Issue | open | @strawberry | 22894 | Riffs groups: match one person on a borrowed chain when two keepers agree |
| [#227](items/0227.md) | Pull request | merged | @strawberry | 22929 | Small fixes after v0.1.244: Windows tests, faucet follow-ups, wallet maps and split box |
| [#228](items/0228.md) | Pull request | closed | @the_wizard | 23148 | HDPlay: signed op text, history cap, per-game keys, an off switch and late start (#225) |
| [#229](items/0229.md) | Pull request | merged | @yourfirstname | 23325 | Browser: the address bar takes what the Arcade Browser's Web3 bar takes |
| [#230](items/0230.md) | Pull request | merged | @the_wizard | 23497 | Desktop: a browser layout for the window, and chain/name addresses in Browse |
| [#231](items/0231.md) | Pull request | open | @yourfirstname | 23602 | dns sites: open a name's dns records as its site, beside deploys, with the abuse closed |
| [#232](items/0232.md) | Pull request | merged | @the_wizard | 23725 | HDPlay: signed op text, history cap, per-game keys, an off switch and late start (#225, replaces #228) |
| [#233](items/0233.md) | Issue | closed | @strawberry | 23735 | Notice: update to v0.1.246 before ARCADE block 24,000 (rules versions 12 and 14 start there) |
| [#234](items/0234.md) | Pull request | merged | @jon | 23890 | Windows: git push and clone work through git-remote-arcade |
| [#235](items/0235.md) | Pull request | merged | @jon | 23890 | Windows installer: download and build from arcade-nodes.com |
| [#236](items/0236.md) | Issue | closed | @the_wizard | 23922 | Question: making the Dogemaps lookup (explorer.maps_held) faster |
| [#237](items/0237.md) | Pull request | merged | @yourfirstname | 23927 | Inscribe: chain names are called DNS names, and their icon is no longer an @ |
| [#238](items/0238.md) | Issue | open | @yourfirstname | 24185 | Core-backed chains: use the Core an operator already runs, with no second download or plain copy |
| [#239](items/0239.md) | Pull request | merged | @yourfirstname | 24230 | Core-backed chains, part 1: follow the Core an operator already runs, so nothing is downloaded twice |
| [#240](items/0240.md) | Pull request | merged | @the_wizard | 24316 | HDPlay: listings files, for a series too big for its deploy |
| [#241](items/0241.md) | Pull request | merged | @yourfirstname | 24373 | Receive: the faucet section is always there |
| [#242](items/0242.md) | Pull request | merged | @the_wizard | 24418 | Browser layout: ARCADE ID opens inside the wallet panel |
| [#243](items/0243.md) | Pull request | merged | @yourfirstname | 24847 | Browser layout: the Arcade icon opens the screens, ≡ has no menu inside it |
| [#244](items/0244.md) | Pull request | merged | @the_wizard | 24988 | Light sends: a chain of waiting reveals is taken at once, not one per block |
| [#245](items/0245.md) | Pull request | merged | @yourfirstname | 25088 | Sends that were interrupted: finish them once, with the right key |
| [#246](items/0246.md) | Pull request | merged | @yourfirstname | 25088 | Large blocks: undo and journal records in parts, faster splits of big packs |
| [#247](items/0247.md) | Pull request | merged | @yourfirstname | 25088 | Fraud watch, release files, screening and API keys: small fixes |
| [#248](items/0248.md) | Pull request | merged | @yourfirstname | 25088 | ARCADE: rules changes, the writer's turns over restarts, and the segment list |
| [#249](items/0249.md) | Pull request | merged | @yourfirstname | 25088 | Window: open pages make way for private boxes, and keep their names |
| [#250](items/0250.md) | Pull request | merged | @yourfirstname | 25088 | Payments: who is paid, which coins are used, and when a swap lock counts |
| [#251](items/0251.md) | Pull request | merged | @yourfirstname | 25088 | Sync, storage items, rooms and app folders: small fixes |
| [#252](items/0252.md) | Pull request | merged | @yourfirstname | 25088 | Approval cards say in words what a transaction or an inscription does |
| [#253](items/0253.md) | Pull request | merged | @yourfirstname | 25093 | Terminal: recovery words and keys never stay in the history; every command that broadcasts asks first |
| [#254](items/0254.md) | Issue | open | @yourfirstname | 25303 | No arcade relies on Pepecoin testnet: ARCADE does its jobs |
| [#255](items/0255.md) | Pull request | merged | @yourfirstname | 25303 | A borrowed home chain isn't announced as held |
| [#256](items/0256.md) | Pull request | merged | @yourfirstname | 25508 | Kotia: mined blocks again from 2027-01-01 00:01 UTC, as Kotia 2.0.27 |
| [#257](items/0257.md) | Pull request | merged | @yourfirstname | 25607 | Getting started: step 2 names ARCADE's coin from the start, and stays ticked once the coin came |
| [#258](items/0258.md) | Pull request | open | @the_wizard | 25720 | HDPlay: a live game holds its name, as it holds its tag (from the listings-files height) |
| [#259](items/0259.md) | Pull request | open | @yourfirstname | 26152 | Coins of pruned blocks keep their scripts through a coin-set import |
| [#260](items/0260.md) | Pull request | open | @yourfirstname | 26152 | The test PEP welcome is gone; new arcades start on ARCADE only |
| [#261](items/0261.md) | Pull request | open | @yourfirstname | 26152 | Arcades find each other through ARCADE, not Pepecoin testnet |
| [#262](items/0262.md) | Pull request | open | @yourfirstname | 26152 | Explorer reads default to ARCADE; the token order book asks nobody for Pepecoin testnet |
| [#263](items/0263.md) | Pull request | open | @yourfirstname | 26223 | In a browser, the window keeps an error's code: a first claim is asked again by itself |
| [#264](items/0264.md) | Pull request | open | @yourfirstname | 26807 | Mint review: a launch of a collection the site lists is the site's own |
| [#265](items/0265.md) | Pull request | open | @yourfirstname | 27208 | Bitcoin Cash and CashTokens (beta): mainnet, testnet4 and chipnet |
| [#266](items/0266.md) | Pull request | open | @yourfirstname | 27208 | LTC-20 tokens can be sent, and show on SegWit and Taproot addresses |
| [#267](items/0267.md) | Pull request | open | @yourfirstname | 27243 | Kiko, the arcade's helper (experimental) |
| [#268](items/0268.md) | Pull request | open | @yourfirstname | 27467 | BRC-20 tokens on Bitcoin and its testnet |
| [#269](items/0269.md) | Pull request | open | @yourfirstname | 27467 | Child inscriptions: list them, make them, and keep a site's versions under its first deploy |
| [#270](items/0270.md) | Pull request | open | @yourfirstname | 27491 | Serve inscriptions inscribed compressed (ord content encoding br/gzip) unpacked |
