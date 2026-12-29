# Wallet

A wallet is a 12-word BIP39 phrase (no passphrase), kept encrypted in this arcade's database. Each account added here
(own wallet, accounts from 12 words, accounts signed in) has its own words. Keys are BIP32: tag slot `i` on a chain is
`m/44'/<coin>'/0'/0/i`; the other address types use the same coin type at `m/49'` (nested SegWit), `m/84'` (native
SegWit) and `m/86'` (Taproot); multisig vaults `m/48'/<coin>'/<vault>'/<type>'` (docs/MULTISIG.md).

## Address paths

`<coin>` depends on the account's **path scheme** (`arcade_wallet::keys::Paths`), stored beside its words:

- **Shared**: ARCADE's first scheme. Dogecoin's coin type 3 on every mainnet coin except Bitcoin (0); 1 on test
  chains. Every account made before the standard scheme (nothing stored) stays on it forever: its @tags and coins live
  at those addresses. Other wallets show the same coins only when set to coin type 3 for every coin but Bitcoin.
- **Standard**: each coin's registered SLIP-0044 number, as other wallets derive. New words made here use it, so the
  same words show the same coins in standard wallets.

| chain | shared | standard |
|---|---|---|
| Pepecoin (pep) | 3 | 3434 |
| Litecoin (ltc) | 3 | 2 |
| DigiByte (dgb) | 3 | 20 |
| Dogecoin (doge) | 3 | 3 |
| Bitcoin (btc) | 0 | 0 |
| Bellscoin (bel) | 3 | 762 |
| Luckycoin (lky) | 3 | 790 |
| Junkcoin (jkc) | 3 | 2013 |
| Shibacoin (shic) | 3 | 4474 |
| Wojakcoin (wjk) | 3 | 20760 |
| Kotia (kot) | 3 | 10 |
| Flopcoin (flop) | 3 | 3 |
| ARCADE | 3 | 3 |
| every test chain and regtest | 1 | 1 |

Kotia's standard coin type is 10 since v0.1.246 (it was 3 here before, which other Kotia wallets don't use). Coins a
standard account has at the old address are found by `wallet.other_paths` and moved with `wallet.other_paths_move`; an
address used on Kotia never tells which scheme an account is on.

Both numbers are in `ChainParams` (`bip44_coin_type` shared, `slip44_coin_type` standard).

**Stored with the words.** The scheme is part of the stored words, one record (`arcade_wallet::keys::stored_phrase`):
shared words are stored as they always were; standard words start with `standard-paths `. A build from before the
standard scheme reads that record as the words, finds no 12 words, and so gets no keys for a standard account rather
than shared-path keys (no downgrade to wrong addresses). The arcade-signer seals the scheme with its own copy of the
words the same way and reads it with the seed at an approval.

**Restoring words** (`wallet.create` or `account.add` with a phrase): the request may say `paths` (`shared` = words
from ARCADE, `standard` = words from another wallet). Otherwise the scheme is found from the chains: wallet proofs
naming one scheme's addresses; else history at one scheme's first addresses (an @tag on the home chain or ARCADE, or
coins on any chain read here) and none at the other's; else an @tag held by a home key both schemes share, with its
wallet proofs read and none there (an account made before the standard scheme: a standard account claims its @tag only
once its proofs are in a block). The answer says which and why. When none of that tells (a fresh install that has read
no chain yet, say), **nothing is guessed**: the request is refused with code `paths_unknown` and the window asks
"Words from ARCADE" or "Words from another wallet". Only the first address of each kind is read on each coin
(`m/<purpose>'/<coin>'/0'/0/<slot>`, slot 0 unless the @tag sits on another), no later addresses and no change ones, so
another wallet's words can show a part of its coins or none: the window says so and to keep that wallet. Signing in with a password (`account.signin`) checks the words
against the @tag's address and finds the scheme the same way (or takes `paths`).

**Switching.** `wallet.paths_set {paths}` (Wallet → Functions → Standard or shared addresses → Switch to standard addresses…, then Switch now; Wallet offers
only shared → standard, the command takes either) moves the account in use
to the other scheme: the same words, the other scheme's addresses from then on. An @tag on ARCADE, a test chain,
Bitcoin or Dogecoin stays (its key is the same under both). The switch is refused, saying what is open, while the
account has work that needs the old scheme's keys: a swap still running (its claim or refund is signed with the key
its lock names), an open swap or DigiDollar order, an @tag claim on its way on a chain where the schemes differ, or an
@tag held on such a chain (it would drop out of the wallet). Words, scheme and the forgotten address rows change in
one write. `wallet.paths {check: true}` reads the chains again and says when they point at the other scheme
(`differs`), each mainnet coin's first address under both schemes (`coins`) and what is in the way of a switch
(`blockers`: kind, what, todo). Wallet shows the type by the wallet picker without being asked (`wallet.paths`):
"Standard addresses ✓", "Shared addresses · switch to standard", "Standard · coins left at shared addresses" or
"Address types disagree"; a click opens Wallet → Functions → Standard or shared addresses. There a standard account
is shown as done, with nothing to press. A shared account gets the per-coin table and the switch to standard as a plan
first: the checklist of what is in the way (Switch now stays off until it is empty), which coins get new addresses
and which stay, then one Switch now. A proof conflict offers only the way towards standard: a shared arcade switches
too, a standard arcade sends `a.wallets_publish {replace: true}`. It looks again, and for coins at the other
addresses, once per window and after a switch.

**Wallet proofs of the other scheme.** When the chain's proof set for this account names its addresses under the other
scheme (another arcade with the same words uses the other one), the proofs are not replaced by themselves: the two
would replace each other every round. `wallet.paths` shows it (`proofs_conflict`, kept per account); replacing them
is `a.wallets_publish {replace: true}` and nothing else (taking an address off the card, or `force`, publishes at
once but never over the other scheme's set), or switch this account. A standard account never publishes an empty set.

**A standard account's first @tag.** `tag.claim` waits until the account's wallet proofs are in a block, and says
what it waits for with code `proofs_wait`: the ARCADE to pay for them hasn't arrived; they are sent and wait for a
block; or they can't be read here (with why). The first-run screen keeps the name and asks again by itself.

**Imported words** (`wallet.import`): tried at both coin types; the answer lists each candidate's address and balance,
and the one with coins is imported (or the one `paths` names). With coins at neither (or both), `paths_unknown`: the
error lists both addresses, and the caller says which.

**Coins at other paths** (`wallet.other_paths`, Wallet → Functions → Coins left at your old shared addresses, or on a shared
account Coins at your standard addresses; shown only when some are found):
the active account's addresses at the other scheme's coin type, and for a standard account its home key's address on
each coin, with their coins; `wallet.other_paths_move` sends one address's coins to the account's own address. Move all
asks for every move first (`send: false`), shows the totals and fees per coin, then sends them one by one. For each address the list gives the plain sum, the coins carrying something (with the inscriptions this
arcade's ord index reads on them, and dunes on Dogecoin), frozen coins, and tokens the address itself holds (DRC-20
style ticks, arcade tokens, Omni with a sidecar).

`wallet.other_paths_move` (Move; Move all does each address in turn) moves everything of one address to the account's
own address of the same kind and slot, in one transaction:

- each coin carrying (or maybe carrying) an inscription, a .arcade item or dunes goes **whole**: it is an input in
  order, first, and its own output of the same value, so every sat on it, an inscription at any offset included,
  lands on the new address. Nothing on such a coin is ever spent as fee or change;
- plain coins pay the fee, and the rest lands there too; only when the old address has none to spare do the wallet's
  own plain coins pay;
- tokens held by the address itself don't move with coins (they move by their own transfers, signed with the old
  key): they stay, and so does one small coin (three token transfers' fees plus dust) to pay for those transfers;
- frozen coins (coin control, mint jobs) stay;
- one move takes at most 200 coins that go whole and 300 plain ones (what a transaction can hold), those known to hold
  something first, then the larger ones, and `left` says how many wait for the next: Move again. On Dogecoin a move
  takes one coin that may hold dunes, as its first (dunes with no dunestone all land on the first output).

The preview (`send: false`) says what moves, what stays and why, before anything is signed for the network.

### @tag payments across chains

A payment in one coin to a @tag claimed on another chain (`wallet.send` / `psbt.send` / feed tips to `@alice`) goes,
in `crate::hometag::pay_address`:

1. the tag's own chain: its holder's address;
2. the two chains derive the same key under both schemes (the test chains beside ARCADE's testnet, say): the same
   key's address, whatever the proofs say. It is theirs under either scheme, and where they were paid before proofs
   counted;
3. the holder published wallet proofs (A:// op 7 on ARCADE) naming an address on that coin: that address. Of
   several, the same key's address when the set names it (a shared-scheme holder with an imported wallet stays where
   they were); else the newest, and of several from one block the greatest address;
4. proofs for other coins but none for this one: refused ("paste their address");
5. no proofs at all: the same key's address where the coin shares the tag chain's coin type under the shared scheme
   (accounts made before the standard scheme); otherwise refused.

Who holds the tag and what they proved are other arcades' answers while the chain they are written on is only borrowed
here, so more are asked before a payment (`hometag::agreed`, `proof_agreed`): up to five that answer directly, one per
network (an IPv4 /24 or IPv6 /48), and one that names somebody else stops it ("use their address instead").
- On a borrowed ARCADE two must say the same, else nothing is sent.
- On the other borrowed chains tags live on (`hometag::agreed_word`), and for who wrote a tipped post
  (`feedsvc::author_word`), two that say the same say nothing; fewer let it go with a yellow `caution` on the card.
- For a bare `@alice` the same is asked of every other borrowed chain tags live on: a holder there makes it "say which".
- Paid at the same key's address because no proofs are known (5): one that has proofs of theirs, and none of that
  address, stops it.

An arcade that keeps the chain itself asks nobody.

A standard account has a different key on each coin, so it publishes its wallet-proof set as soon as it can pay for
it (no profile needed), and payments to its @tag find its real addresses.

### One person across chains (profiles, messaging keys, tags)

The same rule finds who a person is on another chain (`crate::hometag::person_on`, `person_home`, `home_of`):

1. the same key between chains that derive the same keys under both schemes, first: proofs never move a person
   there;
2. elsewhere their wallet proofs map their address on each coin (and back: whoever proved an address is its person),
   or the same key for a holder with no proofs at
   all (the shared scheme's holders, as before; proofs that can't be read here count as none);
3. never another chain's same-key address for a holder whose proofs don't name it.

A profile (`/u/<tag>`, `explorer` tag pages) lists the tags and addresses found that way; a message to @x is sealed to
the messaging key x published at their own address on the chain (`msgsvc::who`); feed posts and tips count for the
person whose address wrote or received them. When neither applies, the answer says it can't be found: nothing is
guessed.
