# No home chain (plan, 2026-11-20)

Status: **plan; step 1 shipped in v0.1.150.**

Martin, 2026-11-20:
- "We don't need any home chain because all chains are index and shared."
- "All chains should be treated identically."
- "It should not be referred to as the home chain. We don't need a home chain."

Decisions (multiple choice, the same day):
- **What a new wallet shows first:** ARCADE. The wallet opens on ARCADE, the @handle is claimed there, and the starter
  coin is ARCADE from the mesh faucet.
- **Old Pepecoin testnet records** (@handles, profiles, follows, messages): keep reading them. Pepecoin testnet
  becomes an ordinary chain, still indexed and shared. Its tags keep working as @name.peptest, and new records go on
  ARCADE.
- **CPU:** low priority plus a cap by default (shipped in v0.1.150, #343).

## Today

Arcade V1 starts with one chain as its "home", `node.params` (Pepecoin testnet).
- **Scale:** 254 uses in 65 files, and about 390 mentions of the home chain in the daemon and desktop code.
- **What it decides:**
  - which chain the wallet and Explorer open on;
  - where the starter coin comes from;
  - where messaging keys, profiles and the ledger's older records live;
  - which chain the "home indexes" belong to;
  - the special cases in Chains & Coins (the row, borrowing, hide).

## Steps

1. **Shipped in v0.1.150 (#342):** every chain gets the same row in Chains & Coins (Manage…, Hide, Borrow); there's
   no chain chooser on first start, which goes straight to the wallet and @handle.
2. **Words:** no "home chain" anywhere a person reads it: UI texts, errors, docs/API.md, the whitepaper. Where a
   chain is meant, name it (ARCADE, Pepecoin testnet).
3. **ARCADE first:** the wallet, Explorer and chain picker open on ARCADE. A new wallet's @handle is claimed on
   ARCADE, and its starter coin is ARCADE from the mesh faucet. (Most of this already runs on ARCADE since home
   chain phase 3.)
4. **Indexes alike:** the home chain's indexes become ordinary per-chain indexes (`home_indexes` folded into the
   per-chain set). Pepecoin testnet keeps its tag, profile, follow and message indexes as any chain does.
5. **`node.params` stops meaning "the" chain:** each use is changed to name the chain it means, the ARCADE chain or
   the chain a request names. Done module by module, with tests: wallet, explorer, messages, tags, ledger, faucet,
   borrow.
6. **A start with no home:** a fresh install with nothing installed borrows what it needs. Nothing about its chains
   is special.

## Open for Martin

- The site (app.dogecoinarcade.com) still signs accounts on Pepecoin testnet. Should it move new accounts to ARCADE
  in the same way?
- Messaging keys published on Pepecoin testnet: keep reading them, and publish new ones on ARCADE?
