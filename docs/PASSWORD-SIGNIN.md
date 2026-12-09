# Password sign-in without a public vault

Status: **design, for Martin's review. Nothing built.** 2026-12-09.

## 1. The problem

A password account keeps the 12 words sealed under the password (AES-256-GCM, key from PBKDF2-SHA512). Today that
sealed record is handed to anyone who asks for it:

- **The website.** `GET /signin/<tag>` answers with the sealed record. The browser opens it with the password.
  The site's limits (20 tries per IP in 5 minutes, 30 different visitors per name in an hour) only slow down
  *fetching* it. One fetch is enough.
- **The arcades.** `vault.get` is a public command. Without `here` it searches every arcade it knows
  (`accountsvc::find_vault`, up to 8 at a time) until one has the record. The website calls it too, for accounts made
  elsewhere (`auth.py` `vault_from_v1`), and `/signin-import` fetches another site's `/signin/<tag>`.
- **Imported wallets.** `GET /signin/<tag>/imported` serves a second record, sealed under the same password.

Once someone has a copy, they can guess the password offline, as fast as their hardware allows, with no limit and no
trace. The KDF is 600,000 rounds in today's pages, but `vault.put` and the website accept records made with as few
as 1,000. A weak password falls in minutes; at 1,000 rounds, in seconds.

## 2. The decision

1. **The vault leaves the arcades.** No arcade keeps, serves or searches for sealed records. `vault.put`,
   `vault.get`, `vault.delete` and `find_vault` go.
2. **A website keeps the vaults of the accounts made on it, and nobody else's.** DogecoinArcade.com keeps its own
   (it already does: `st.vault()`). Every DogecoinArcade.com account with a username and password keeps working
   there.
3. **The website hands a vault out only after the password has been checked.** No sealed record leaves the server
   before then (section 3).
4. **Every other place signs in with keys:** the 12 words typed into the browser, or ARCADE ID (the app or the
   device link). The 12 words give the key, the key gives the address, the address gives the @tag
   (`hometag::of_address`). No vault is needed.
5. **Another website may offer its own password**, but only to lock the words *on that device*. The words stay in
   the browser, encrypted under that password or a passkey. That site's server never gets them, or any sealed copy
   of them.

## 3. The website: check the password before the vault goes out

### 3.1 Two keys from one password

The browser makes one key from the password with the same KDF as now, then splits it with HKDF-SHA512:

    master   = PBKDF2-SHA512(password, salt, 600,000 rounds)
    loginKey = HKDF(master, info "ARCADE login v2")   -> sent to the server
    sealKey  = HKDF(master, info "ARCADE seal v2")    -> opens the vault, never leaves the browser

The server can't get `sealKey` from `loginKey`, so it still can't open the vault. Argon2id would be better than
PBKDF2, but browsers don't offer it built in; PBKDF2 at 600,000 rounds stays, and section 3.3 is what really
protects weak passwords.

### 3.2 What the server keeps per account

    tag, pubkey, address            as now
    salt                            the KDF salt (not secret)
    verifier                        Argon2id(loginKey, server salt), with a server-wide secret (pepper) kept
                                    outside the database
    blob                            the vault, sealed under sealKey (v2)
    imported                        the imported-wallets record, sealed under sealKey too

### 3.3 Signing in

1. `GET /signin/<tag>/salt` returns the salt. For a name the site doesn't have, it returns a made-up salt that
   stays the same each time (HMAC of the name under a server secret). That way the answer doesn't tell anyone
   which names have password accounts.
2. The browser works out `loginKey` and sends `POST /signin/<tag>` with it.
3. The server checks it against `verifier`.
   - **Right:** the answer is the vault and the imported-wallets record. The browser opens them, then signs in with
     the seat key exactly as today (`/auth/challenge`, `/auth/login`).
   - **Wrong:** the answer is only "wrong password", and the try is counted.
4. **Limits on wrong tries:**
   - per name: 5 wrong, then waits that double each time (1 min, 2, 4, … up to 1 day);
   - per IP: as today;
   - across the whole site: an alarm when wrong tries jump.

   Every guess has to go through the server, so a weak password holds for years instead of seconds.
5. **Locking someone out is harmless.** An attacker can make a name wait, but the 12 words and ARCADE ID always
   still work. The waiting page says so.

### 3.4 Moving existing accounts over

Old (v1) records have no `verifier`, and nothing can check a password against them without opening them. So:

1. **v1 accounts sign in as today, with tighter limits.** The record is still handed out, but at most 3 different
   visitors per name a day (today: 30 an hour), and for signing in on this site only (section 4).
2. **On that sign-in the browser upgrades the record.** With the words open, it picks a new salt, makes
   `loginKey` and `sealKey`, and seals the vault and the imported-wallets record again under `sealKey`. It sends
   `POST /account/vault/v2 {salt, loginKey, blob, imported}`, signed with the seat key and with the @tag's
   address over "ARCADE vault v2 @tag address sha256". The server stores the `verifier` and drops the v1 record. From
   then on, that account signs in only by section 3.3.
3. **Every password user is shown their 12 words once**, with "write them down" and an offer to pair ARCADE ID. This
   happens on that first new sign-in, not only when they ask.
4. **Old copies stay out there.** Copies fetched before this change can still be cracked. The upgrade gives a new
   salt and a new seal, but the words inside are the same. For accounts whose record was handed to a stranger, and
   for any weak password, offer "make new words": new keys, then coins, the @tag and imported wallets moved to them,
   as one guided step. A strength check on the password picks who to show it to. Nobody is forced.
5. **No deadline.** v1 records keep working (with the tight limits) until each account signs in once, so nobody
   with only a password is locked out. Martin can set a cut-off later.

### 3.5 Changing the password

`POST /account/vault` (already there) takes the new salt, `loginKey`, vault and imported-wallets record, while
signed in. It ends every other session, as now.

## 4. What stops crossing between sites and arcades

| Today | After |
|---|---|
| `/signin/<tag>` answers anyone, for any account | only `POST /signin/<tag>` with the right `loginKey` (v2); v1 under the tight limits, for this site's own pages only (Origin checked, no CORS) |
| `/signin/<tag>?here=0` searches V1.0 and other sites | gone: no search |
| `/signin-import` fetches another site's vault | gone |
| `/signin/<tag>/imported` answers anyone | only beside the vault, after the password check |
| `vault_from_v1` (`vault.get` from the site) | gone |
| V1.0 `vault.put`, `vault.get`, `vault.delete`, `find_vault`, `ask_vault` | gone; the `sitevault/` rows are deleted on the update |
| V1.0 `account.signin {tag, password}` (the desktop app's "Dogecoin Arcade account" sign-in) | gone: the app signs in with the 12 words or a device link from a browser where the account is open |

**Signing in on another website (pepecoinarcade.com, txtok.app, any portal):**

1. **ARCADE ID first.** The page shows a code; the app or phone signs; the site gets the address and the @tag.
   The words never reach that site.
2. **Device link.** From a browser where the account is already open: `id.link_start` / `id.link_send` /
   `id.link_poll` (already built). The words arrive sealed for that one browser.
3. **The 12 words, as a fallback.** The page says plainly that the site's own scripts can read the words while they
   are typed.

After any of these, the site may offer "a password for this site on this device". The words are kept in the browser
(IndexedDB, encrypted with WebCrypto under that password, or a passkey where the browser has one). The site's server
keeps only its normal session.

## 5. Other websites must update too

Every website that offers arcade sign-in (pepecoinarcade.com, txtok.app, any other portal) moves to the same scheme.
Nothing here works for them unless they change their own site.

**Where their vaults live today matters.** A site built on Arcade V1 keeps its password accounts' vaults *in its
arcade* (`vault.put`, the `sitevault/` rows), not in its own database. Removing `vault.*` from the arcade would delete
those accounts' only copy. So the arcade change waits until each site has moved them out.

What each website does:

1. **Keep its own vaults in its own database** and serve them only by section 3.3 (salt, login key, verifier, try
   limits). For the move, the transition release adds `vault.export` (Local: this computer only), which hands
   the site its arcade's `sitevault/` rows once, to import as v1 records.
2. **Upgrade v1 records on sign-in** as in section 3.4.
3. **Stop fetching vaults from anywhere else:** no `vault.get` without `here`, no `/signin/<tag>` from other sites, no
   `/signin-import`, no open `/signin/<tag>/imported`.
4. **Offer ARCADE ID, the device link and the 12 words** for accounts made elsewhere, and optionally "a password for
   this site on this device".

What we give them so they don't each build it:

- **A shared browser module** (`signin-v2.js`, served at `/r/signin-v2.js` like the other page shims): the two keys,
  sealing, the upgrade, "show my words", the device-local password. It's the same code DogecoinArcade.com uses.
- **A reference server side**: DogecoinArcade.com's routes and tables, written up in docs/API.md "Sign-in for
  websites" (salt, `POST /signin/<tag>`, verifier, limits, upgrade), with a test list to check their own against.
- **A notice**: an Arcade Git issue on `@strawberry/arcade-v1` and a post on the feed, naming the release that
  removes `vault.*` and the date it goes out.

**The timeline:**

1. **Release A (transition):** `vault.export` added; `vault.get` stops searching other arcades (`find_vault`) and
   answers only `here`, so a site still works for its own accounts; the arcade logs each `vault.*` call, so we can
   see who still uses them.
2. **Notice period:** each website moves its vaults out and switches. Arcade Git issue + feed post at release A.
3. **Release B (removal):** `vault.put`, `vault.get`, `vault.delete` and `account.signin`'s vault path go. It ships
   only when the log shows no site still calling them, or when the notice period is over, whichever Martin picks.
   `vault.export` stays, so a site that hadn't moved yet can still get its rows out.
4. **Release C:** `vault.export` and the `sitevault/` rows go.

## 6. Order of work

1. **Website, v2 sign-in** (DogecoinArcade site): `/signin/<tag>/salt`, `POST /signin/<tag>`, the verifier table,
   the try limits, the upgrade route, signin.js / wallet.js (two keys, the upgrade, "show my words"). Old
   `/signin/<tag>` kept for v1 under the tight limits.
2. **Website, stop crossing:** remove the search of other sites and of V1.0, `/signin-import`, the open
   `/signin/<tag>/imported`; check Origin on the v1 route.
3. **Other websites and the app:** sign-in pages offer ARCADE ID, the device link and the 12 words; "a password for
   this device" in the browser.
4. **Arcade V1, release A:** `vault.export`, `vault.get` for `here` only, call log; `signin-v2.js` served;
   docs/API.md "Sign-in for websites" rewritten; the notice to other websites (section 5).
5. **Other websites switch** (their work; we answer questions and check their sites against the test list).
6. **Arcade V1, release B:** remove `vault.put`/`get`/`delete`, `find_vault`, `account.signin`'s vault path
   (`vault.export` stays). Release C: `vault.export` and the `sitevault/` rows go.
7. **Later:** the "make new words" step for exposed or weak accounts; a cut-off for v1 records if Martin wants one.

## 7. Tests

- A v2 vault is never in any answer before a right `loginKey` (every route, including `/imported`).
- Wrong tries per name back off and are counted per name and per IP. A locked name still opens with ARCADE ID and the
  words.
- An unknown name and a known one give salts that look the same; timings close.
- v1 → v2 upgrade: needs both signatures, drops the v1 record, then the v1 route answers nothing for that name.
- Another origin gets nothing from `/signin/*` (no CORS, Origin checked).
- Release A: `vault.get` never asks another arcade; `vault.export` answers this computer only.
- Release B: an arcade answers `vault.get` as an unknown command. Release C: no `sitevault/` rows left.
- In a visible browser: sign up, sign in, upgrade an old account, change the password, sign in elsewhere with ARCADE
  ID, the device link and the words.

## 8. Open questions for Martin

1. The tight v1 limit: 3 different visitors per name a day, or another number?
2. A cut-off date for v1 records, or never?
3. Should "make new words" be offered to every account whose v1 record was ever served to a stranger? The site's
   attempt log shows who fetched each record, for as long as it keeps those rows.
4. Is a passkey wanted for "a password for this site on this device", or the password only to start with?
5. How long a notice period other websites get before release B (for example 30 days), or "when the log shows
   nobody calling `vault.*`"?
