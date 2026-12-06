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
| Kotia (kot) | 3 | 3 |
| Flopcoin (flop) | 3 | 3 |
| ARCADE | 3 | 3 |
| every test chain and regtest | 1 | 1 |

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
"Words from ARCADE" or "Words from another wallet". Signing in with a password (`account.signin`) checks the words
against the @tag's address and finds the scheme the same way (or takes `paths`).

**Switching.** `wallet.paths_set {paths}` (Wallet → Functions → Coins at other paths → Switch) moves the account in use
to the other scheme: the same words, the other scheme's addresses from then on; its @tag stays (the home key is the
same under both). `wallet.paths {check: true}` reads the chains again and says when they point at the other scheme
(`differs`). The Functions tab does both, and looks for coins at the other paths, once per window.

**Wallet proofs of the other scheme.** When the chain's proof set for this account names its addresses under the other
scheme (another arcade with the same words uses the other one), the proofs are not replaced by themselves: the two
would replace each other every round. `wallet.paths` shows it (`proofs_conflict`); replacing them is
`a.wallets_publish {force: true}`, or switch this account. A standard account never publishes an empty set.

**Imported words** (`wallet.import`): tried at both coin types; the answer lists each candidate's address and balance,
and the one with coins is imported (or the one `paths` names). With coins at neither (or both), `paths_unknown`: the
error lists both addresses, and the caller says which.

**Coins at other paths** (`wallet.other_paths`, Wallet → Coins at other paths): the active account's addresses at the
other scheme's coin type, and for a standard account its home key's address on each coin, with their coins;
`wallet.other_paths_move` sends one address's coins to the account's own address.

### @tag payments across chains

A payment in one coin to a @tag claimed on another chain (`wallet.send` / `psbt.send` / feed tips to `@alice`) goes,
in `crate::hometag::pay_address`:

1. the tag's own chain: its holder's address;
2. the holder published wallet proofs (A:// op 7 on ARCADE) naming an address on that coin: that address;
3. proofs for other coins but none for this one: refused ("paste their address"), unless the two chains derive the
   same key under both schemes (Dogecoin beside ARCADE, test chains), where the same key is theirs either way;
4. no proofs at all: the same key's address where the coin shares the tag chain's coin type under the shared scheme
   (accounts made before the standard scheme); otherwise refused.

A standard account has a different key on each coin, so it publishes its wallet-proof set as soon as it can pay for
it (no profile needed), and payments to its @tag find its real addresses.

### One person across chains (profiles, messaging keys, tags)

The same rule finds who a person is on another chain (`crate::hometag::person_on`, `person_home`, `home_of`):

1. their wallet proofs map their address on each coin (and back: whoever proved an address is its person);
2. the same key only between chains that derive the same keys under both schemes, or for a holder with no proofs at
   all (the shared scheme's holders, as before; proofs that can't be read here count as none);
3. never another chain's same-key address for a holder whose proofs don't name it.

A profile (`/u/<tag>`, `explorer` tag pages) lists the tags and addresses found that way; a message to @x is sealed to
the messaging key x published at their own address on the chain (`msgsvc::who`); feed posts and tips count for the
person whose address wrote or received them. When neither applies, the answer says it can't be found: nothing is
guessed.
