# Launch slots

A launch with a fixed supply can sell out while mints wait in the pool. Without slots, a late mint still pays the
maker and gets nothing. With slots, a late mint is never mined, so it never pays.

## How it works

- The maker makes one **slot coin** per item, all outputs `0..supply` of one transaction (`"slots": <txid>` in the
  launch). Each slot is `<maker pubkey> OP_CHECKSIG` (P2PK), so the maker's wallet, which spends P2PKH coins, never
  spends a slot by accident. At most 2,000 slots.
- The maker signs each slot ahead, **SINGLE|ANYONECANPAY at input 1**, over output 1: the price plus the slot's value,
  to the launch's `pay`. The signatures go in a blob the launch names (`"sigs": <item id>`):
  `{"p":"slots","v":1,"tx","value","pk","pay","out","sigs":[scriptSig hex per slot]}`.
  `out` must be exactly the launch's price plus `value`, and `pay` the launch's: `arcade.mint` refuses a document
  that says anything else (until 2026-12-07 a larger `out` passed, and a minter would have paid more than the terms).
- A minter completes one free slot: input 0 its own coin, input 1 the slot, output 0 its item coin (it holds the mint),
  output 1 the maker's payment, output 2 the mint's OP_RETURN, output 3 its change. Its own inputs are signed ALL.
- **The rule** (arcade_ledger::launchpad::check): a mint of a launch with `slots` counts only when its transaction
  spends one of those slot coins. Two mints for one slot are a double spend: only one is ever mined.
- Nobody can change what the maker gets (the signature covers output 1), and anybody can add inputs and outputs.

## Commands

- `arcade.launch {..., slots: true}` sends three transactions: the slots, the signatures (a Permanent blob), and the
  launch. Without `send` it only quotes.
- `arcade.mint {launch}` finds a slot no block and no waiting transaction has spent (starting at a random one),
  checks its signature, and builds the mint. When every slot is taken it refuses.

## Limits

- The slot coin must still be unspent. If the maker spends one by hand, that item can't be minted.
- Slots are on the ARCADE chain. On coin chains a mint is an ord inscription whose reveal transaction would need the
  slot as input 1; that is not built yet.
- A launch without slots still works as before, with the red warning when waiting mints reach those left.
- Anybody may spend a slot without minting, as long as output 1 pays the maker. On a priced launch that costs the
  price. On a free launch it costs only a fee, so all slots can be burnt and the launch stops. Use slots with a price.
