# The Storage app as node storage management (plan, 2026-11-19)

Martin, 2026-11-19: "I want the app to work with arcade V1 as a node storage management system. Where people can opt
into being additional keepers for data that they value and opt out of keeping any data that they wish to forget."

The ARCADE Storage app (published from @strawberry, `~/arcade-storage-app`) is today a read-only view of the
network's storage. This plan makes it the place where an operator manages what **their** arcade keeps. Every write
goes through Arcade V1 and its approval card, never straight from the page. It must fit Martin's dynamic-share rule
(docs/FOGSTORE.md and the keep-share work): an arcade on tiny hardware that borrows everything, up to a frontier
arcade with huge storage.

## 1. What an arcade can hold, and what counts

Every blob copy on an arcade has one **role**:

| Role | How it gets there | Counts toward the floor | Earns |
|---|---|---|---|
| **Chosen keeper** | The arcade keeps the blob's whole segment (by its keep share, or by "Keep this") | Yes, once registered and audited | Yes (registry weight B/n) |
| **Publisher pin** | The arcade published it | No (the publisher can vanish) | No |
| **Grace copy** | New data held for the grace window | Yes, during grace only | No |
| **Viewer cache** | Viewed through this arcade | No | No |
| **Pinned extra** | "Keep this blob" on a single blob (new) | No | No |

This follows Martin's rule of 2026-11-18: "Keep-by-choice works by whole segment. Viewer copies are a bonus that
doesn't count toward the floor."

## 2. Keep: "I value this"

From any blob, a publisher's territory on the fog map, or a segment, the app offers two choices:

1. **Keep its segment.** This arcade becomes a chosen keeper of that blob's whole segment, e.g. "P#3 · 16 MB · 4/7
   copies".
   - It is counted, sealed and paid.
   - It uses the keep share. If the share is full, the card says what it would replace, or asks to raise the share.
   - The card shows the size, the copies before and after, the pay estimate (weight B/n), and the seal time on this
     machine (seal speed from sysinfo).
2. **Pin just this blob.** An extra, uncounted copy of one blob.
   - It is never dropped by fading, and is served to anyone who asks.
   - It counts against the keep share but earns nothing.
   - This is for "I want this to exist" without taking a whole segment.

A publisher's territory offers "Keep every segment that holds @publisher's blobs", with the total size and pay.

## 3. Forget: "I don't want this here"

"Forget this" on a blob, a publisher or a segment:

- **Drops this arcade's copies:** the viewer cache, the grace copy, a pinned extra, and, if it's a chosen keeper,
  the segment.
- **Never fetches or serves it again from this arcade:** it goes on a local forget list. Mesh asks for it get
  "not here", and fog blooms skip it.
- **The floor must hold.** If this arcade is a counted keeper and the segment would drop below its floor:
  1. It hands the segment to the next ranked arcade with room, the same path as a lost keeper's refill.
  2. It drops its copy only after the new keeper is registered and has passed an audit.
  3. Until then the app shows "forgetting: waiting for a new keeper (n/7)".
  - If no arcade has room, it stays a keeper and says so. The operator can still forget the blob's bytes outside
    the segment's sealed copy.
  - Forgetting is never a way to lose data the network owes others.
- **A publisher can un-pin its own blobs.** The blob stays on chain as a fingerprint. Its keepers keep it as long as
  it's paid for its class.
- **The card shows what forgetting does:** "copies 4/7 → 3/7 until a new keeper joins", "you stop earning X a
  month".
- **Forget is local.** It never deletes anything for other arcades, and nothing is written on chain except
  leaving a keeper slot (the registry's normal unregister).
- **Not censorship.** Another arcade can still keep and serve it.

## 4. My storage (the per-arcade list)

A new **Mine** tab in the app:

- **Keep share:** a bar showing used, free and the setting, with the Options presets (Off, a share of free space,
  Custom). "None · borrows everything" on a borrowed arcade.
- **Kept by choice:** segments and pinned blobs, each with its size, copies, earnings and Undo.
- **Forgotten:** blobs, publishers and segments, each with when, why ("forgotten by you") and Undo.
- **Handing over:** segments waiting for a new keeper.
- **Totals:** chosen keeper, publisher, grace, viewed, and the share of the map in the fog for this arcade.

## 5. How the writes go

- **The app never writes by itself.** It sends a request to V1 the way the Git app's /r/repo writes do: the app asks,
  and V1 shows its approval card. On a page served by this arcade, the request comes from the operator's own
  session.
- **New V1 commands** (Admin or Local; listed on every API surface under the "everything matches" rule):
  - `fog.keep {segment | blob | publisher, mode: "segment" | "pin"}`
  - `fog.forget {segment | blob | publisher}`
  - `fog.undo {id}`
  - `fog.mine` (the list for the Mine tab)
- **The approval card** shows what will change: size, copies before and after, pay, and seal time.
- **Reads for the map:** `explorer.arc_blobs` with holders by role, plus the per-arcade section (keep share, used,
  segments kept, overlap). These are being built for v0.1.140.

## 6. The fog map (design A, chosen 2026-11-19)

- **Every tile is a blob,** grouped by publisher. Tap an arcade and its blobs come out of the fog. A hex ring marks a
  blob it keeps as a chosen keeper; a dot marks a publisher, grace or viewer copy.
- **The side panel shows:**
  - the keep-share bar;
  - counts by role;
  - segment chips ("P#3 · 7/7");
  - earning weight;
  - overlap bars with other arcades (tap one to draw both).
- **Tap a tile to see its journey:** publisher → grace (counted) → chosen keepers sealing, then counted → viewers
  fading → a lost keeper replaced.
- **Keep and Forget buttons** sit on every tile, territory and segment chip.
- **Data:** the mockup's holdings are simulated. The real app reads `arc_blobs`. Anything still estimated is
  labeled.

## 7. Dynamic shares across the range

- **A borrowed arcade on tiny hardware:**
  - "Pin" and "Keep segment" are greyed, with a reason ("no keep share: borrows everything").
  - "Forget" still works on its viewer cache.
- **A frontier arcade:**
  - Suggestions to keep the short segments first ("these 3 segments are below their floor").
  - Room left for its Chains & Coins choices and its AI models.
- **No defaults turn on by themselves.**

## 8. Build and tests

- **arcaded:**
  - the `fog.*` commands;
  - the local forget list, honored by fetch, serve and blooms;
  - hand-over before drop (the refill path, waiting for registration plus one audit);
  - pin storage;
  - the reads.
- **The app:** the fog map (design A), the Mine tab, and the Keep and Forget cards.
- **Closed-net tests:**
  - A keeps a short segment and it is counted after its first audit.
  - A forgets a segment it's a counted keeper of: B picks it up, and A drops only after B is audited.
  - A forgets a blob and never serves it again; C can still fetch it from B.
  - A borrowed arcade's Keep buttons are refused with a reason.
  - Undo brings a forgotten blob back on the next view.
- **Screenshots for Martin** of the map, a node panel, a journey, the Mine tab and both cards, at desktop and phone
  widths.
- **Ships in a normal release, then the app publishes from @strawberry** once tested and complete.

## 9. Open questions for Martin

1. Pinned single blobs: decided 2026-11-19, they use the keep share and earn nothing.
2. Permanent floor: decided 2026-11-19, 3 now and raised later (rules v6, docs/FOGSTORE.md).

## 10. Settings move to the app (Martin, 2026-11-19)

- **"All of the options should go into the arcade storage app and be removed from the Options tab."**
  - Keep ARCADE data (the keep share presets and the disk line) and the blob cache leave the desktop Options tab.
  - The Home keep prompt opens the app.
  - Every change goes through a V1 approval card.
- **Options keeps one line** linking to the app.
- **Chains & Coins keeps the disk line** as information.
- **"Share system info" stays in Options:** it's about the machine, not storage.
- **Later (keeper lane, docs/KEEPERLANE.md decision 5):** what a keeper chooses to keep (tags it follows, classes, a size
  limit, blocked tags) lives in the same app settings.
