# Any coin for any coin, browser off: a matching order book (plan, 2026-11-20)

Status: **plan, nothing built.** Martin, 2026-11-20: "Users on dogecoinarcade.com should be able to swap any coin for
any other coin without keeping their browser on... Users should be able to post an order whether it be an ask or a
bid and other users should be able to fill the order with an ask or a bid." **No operator coins**: every swap is user
to user. Fills: **partial, like an exchange** (Martin chose it).

## What already works (live)

- **Posting an ask or a bid with the tab closed** (the Swap app's "I want to buy (bid)" / "I want to sell (ask)";
  arcadesite/sitemaker.py; V1 `swap.place` key/payout, #117). The browser funds a key for the order, and the site's
  V1 runs it; what it gets, or the refund, goes to the visitor's own addresses.
- **Filling by taking an order with the tab closed** (`/account/swap/hand`, since 2026-11-13). The browser signs its
  own lock and a refund, hands the site the secret and a one-time claim key, and can close. Live 2026-11-14.
- V1 swaps any leg for any leg (coins, DigiDollars, DRC-20/PRC-20, ledger tokens, borrowed chains: batch 7, #312), and
  `swap.book` shows the orders of linked arcades as well as its own.

## What's missing

1. **Matching.** A bid that crosses an ask (same pair, bid price ≥ ask price) doesn't fill. Both wait until someone
   clicks one.
2. **Partial fills.** A V1 order is filled whole, once (`swap.take`: "Take an order whole").
3. **An order's key as the taker.** Own-key orders run only the maker side today. To fill a resting order, the new
   order's key has to take it: make the secret, lock from the key, claim to the order's payout.

## The design

- **Crossing:** when an order is placed (and again whenever the book changes), the site's V1 looks for resting orders
  on the same pair that cross it, best price first, then oldest first.
- **Filling:** for each crossing order, the new order's key takes it, at the **resting order's price** (price-time
  priority, as on an exchange). It takes as much as both can trade, in each leg's units.
  - The taking key makes the secret, locks its part, and claims the resting order's lock to the new order's payout.
    The resting order's arcade claims the other lock to its own payout, the same as any swap today.
  - Nobody has to be online. The site's V1 does the new order's side; the resting order's arcade does its side.
- **Partial fills in V1:** `swap.take` gets an amount.
  - The maker's arcade splits the order: the part taken goes ahead as its own swap, and the rest stays on the book as
    an order with the same key, price and payout.
  - On the taking side, whatever of the new order is left after its fills goes on the book as a resting order.
  - Divisible legs only: coins in satoshis, ledger tokens in units, DigiDollars in whole dollars, DRC-20/PRC-20 in
    whole tokens. An inscription is never split.
  - Each piece is a whole swap with two locks, so a fill too small to pay its network fees is refused (a per-chain
    minimum shown on the order form).
- **Operators directly** (Martin, 2026-11-20: "operators should be able to swap directly with each other without a
  third-party involved"): this already works. An operator's order from its arcade's own wallet (`swap.place`, no key)
  is seen by linked arcades (`swap.book`), and another operator takes it with `swap.take`. The two arcades talk over
  their mesh link, with no website in between, and each signs only its own side. Matching applies to these orders too:
  an operator's new wallet order that crosses a resting order fills it with this arcade's wallet as the taker, and
  partial fills split the same way.
- **Across arcades:** orders from other arcades in `swap.book` are filled the same way. The site's V1 takes them as an
  outside taker for the order's key (swap.quote / swap.told, as the website's taker does today).
- **One taker at a time:** a resting order held for one fill (swap.quote's hold) isn't offered to another until that
  fill locks or its hold ends. A part a fill doesn't lock goes back on the book.
- **Fees:** the existing maker fee (≤ 5%, paid in what the maker gives) and taker fee carry over. In a match the
  resting order is the maker and the new order the taker.

## The Swap app and the site

- **Posting an order:** if it crosses, the order form shows what would fill now ("fills 300 now at 0.0021, 700 stays on
  the book").
- **My orders:** each order's fills (pieces, each with its locks and claim), what's left, and Cancel (swap.release, the
  rest back to the visitor).
- **No change to signing:** the browser still only funds the order's key and signs its refund. After that the tab can
  close.

## Build steps

1. **V1, partial takes:** `swap.take` and `swap.quote` take an amount; the maker splits the order; tests for each leg
   kind.
2. **V1, an order's key as taker:** `swap.match` (or matching inside `swap.place`): find crossing orders, take each with
   the order's key, and put the rest on the book. Tests: crossing at the resting price, price-time order, a partial
   fill, a fill refused under the minimum, two arcades.
3. **Site:** matching on by default for own-key orders, the order form's "fills now" line, and My orders with pieces.
4. **Closed-net test:** visitor A posts an ask and closes the tab; visitor B posts a crossing bid and closes the tab.
   Both are paid, partly and then the rest. Also a refund when a fill stalls, and a cancel of the rest.
5. **Live on testnet**, then mainnet when Martin says so.

## Open for Martin

- The minimum fill per chain (network fees for two locks and two claims, about 0.02 of the coin on Dogecoin-like
  chains).
- Whether an order can be "fill now or cancel" (no resting), beside the normal "rest on the book".
