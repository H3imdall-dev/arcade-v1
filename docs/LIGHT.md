# Light clients on the mesh

A light client is a program that links to an arcade but keeps no chain of its own: a browser (the Arcade Browser), a
phone wallet. It reads chains, name sites and inscriptions through the arcade it links to, and sends its own signed
transactions through it. Keys never leave the client.

The code is in `crates/arcaded/src/lightsvc.rs`.

## Linking

A light client links exactly as an arcade does:
- over TCP to the mesh port (`host:8421`), or
- over `wss://<host>/mesh`. A website's page can't link to the arcade on its visitor's own computer
  (`ws://127.0.0.1:8420/mesh` is refused with an `Origin` that isn't this computer's). An arcade published under its own
  name takes links from web pages: that is how light clients reach it.

It uses the same handshake and its own ed25519 identity, and gives **no listen port**, so nobody dials it back. Then it
says what it is:

```
→ {"t":"lc","op":"hi","app":"Arcade Browser","v":"0.1.0"}
← {"t":"lc","op":"hi","chains":[{"key":"doge","net":"…","name":"Dogecoin","h":6498973,"home":true},…],"name":"…","v":"…"}
```

An arcade from before this change ignores the kind, so the client hears nothing back and tries another arcade.

`hi` may carry `"unlisted": true`: the arcade then leaves this client out of the list of browsers it tells the mesh
("Who is on the mesh") and only counts it. A client that doesn't send it (every older one) is listed as before.

`hi` is refused with `{"t":"lc","op":"hi","err":"…"}` (no `id`) when the arcade already serves `MAX_LIGHT` (128)
light links, or `MAX_LIGHT_PER_IP` (16) from the client's address. A light client always links in: `hi` on a link the
arcade dialed is refused too.

Light clients have a pool of their own. A link's place among the arcade's inbound links (256 in all, 32 per address)
is given back as soon as it says `hi`, so light clients never take the places other arcades link into.

A chain whose first install is still running isn't listed in `chains`.

Each arcade lists the light clients linked to it in `mesh.overview` under `light_clients`, by what they said they are (`app` and `v`, e.g. "Arcade Browser 0.1.0"), with their proven @handle.

## Who is on the mesh

Every arcade shows the browsers on the whole mesh, not only its own (`crates/arcaded/src/browsers.rs`). An arcade signs
the list of the light clients linked to it and tells it as it tells its shared system info: to each new link, and passed
on from arcade to arcade.

```
{"t":"lb","v":1,"node":"<arcade>","at":1800000000,"n":3,"anon":1,"list":[{"id":"3fa9c1d2e4b50718","app":"Arcade Browser 0.1.0","since":1799999000,"tag":"name"},…],"sig":"…"}
```

- `id` is the client's id for the UTC day: the first 8 bytes, in hex, of sha256("arcade-browser-id" || the day
  (seconds / 86400, 8 bytes big-endian) || its mesh id's 32 bytes). Every arcade it links to that day lists it by the
  same id, so it shows once; the next day's id has nothing to do with it, and no id is the mesh id or a part of it, so
  a browser can't be followed from day to day by its id. `tag` its @handle when that arcade checked the proof. Only a
  browser whose user proved a registered @handle is listed by itself; the others are only counted (`anon`). Never an
  address, nor anything the client asked for.
- It goes out when the list changes (2 minutes apart at least) and every 10 minutes while there are any. A list is
  dropped 25 minutes after its `at`, so an arcade that went away takes its list with it.
- `n` counts every light client linked to that arcade; `anon` those it only counts and doesn't list: those with no
  proven @handle and the ones that asked not to be listed (`unlisted` in `hi`). A record without `anon` counts none (an
  entry with no `tag` in it is counted, not listed).
- `mesh.overview` has them under `browsers`, each once, with the arcades it links to (`via`), and under `new_users`
  how many each arcade only counts (`[{node, count}]`; the Home tab shows "N new users" for it).
- It is shown only: an arcade reports its own clients, and nothing that pays, weighs or opens a read uses it.

## The link

After `hi` the link is served by a loop of its own. It takes only `lc` questions, the `op me` proof (below) and pings,
ignores every other kind of frame, and is sent none of the arcades' traffic (gossip, holds, rooms). So a light link
is never:
- a holder, or dialed back;
- counted as an arcade to the others (`op me` links): they are told it is here, as above;
- listed as an operator or as an arcade in `mesh.overview`, even if it sent `op me` before `hi`.

A question sent before `hi` is answered `say lc hi first`. The arcade pings every 15 seconds; a link with nothing
heard for 2 minutes ends.

## Questions

```
→ {"t":"lc","op":"q","id":7,"ask":{"do":"x","chain":"doge","cmd":"explorer.address","req":{"address":"D…"}}}
← {"t":"lc","op":"a","id":7,"result":{…}}                     small JSON
← {"t":"lc","op":"a","id":7,"seq":0,"end":false,"what":{"z":true}} + zlib slice …   big JSON
← {"t":"lc","op":"a","id":7,"seq":0,"end":true,"what":{"ctype":"image/png","len":1234}} + bytes   content
← {"t":"lc","op":"a","id":7,"err":"…"}
```

A big question, such as a transaction over 48 KB of hex, comes in slices:
- `{"op":"q","id","seq","end"}`, each slice carrying part of the blob;
- `ask` goes in the first slice only.

| `do` | Asks | Answers |
|---|---|---|
| `chains` | | the chains served here, with their tips |
| `x` | `chain`, `cmd`, `req` | an Explorer read from `explorer::FORWARDABLE`, with pictures as links |
| `content` | `id` | an inscription's bytes (`namesites::content`), screened as `/content` is |
| `site` | `path` (`/site/<name>/…` or `/lib/…`), `query` | a name site's file (`namesites::route`), screened; `what` has `code` and `location` |
| `app` | `chain`, `id` | an app from that chain's arcade ledger (`pagechain::content`); app pages are code, so not screened, and anything else is |
| `git` | `path` (`/r/git/…`), `query`, `from` | a read of the ARCADE chain's repositories (`arcgit::page_read`: `repos`, `repo`, `items`, `releases`, `blob/<id>`, `release-file/…`), up to 4 MB from byte `from`; `what` has `code`, `gzip`, `size` (of the whole) and `from` |
| `blobs` | `ids` (256 at most) | the small blobs among them held here, one after another; `what.sizes` has each one's length, null for one to ask for with `git` |
| `coins` | `chain`, `addresses` | spendable coins (`sitesvc::coins`); coins holding inscriptions are held back |
| `fee` | `chain` | the fee rate and dust (`sitesvc::fee`) |
| `send` | `chain`, `hex` (or the blob) | broadcast (`sitesvc::broadcast`): checked first, then relayed |
| `send` | `chain`, `hex` *and* a blob | an ARCADE transaction and the bytes of the blob it brings (a profile's picture), 256 kB at most: the bytes must be the ones its blob record names, and are let go when the transaction is refused |
| `stamp` | `chain`, `record` | this arcade's D:// registrar stamp on a post, comment or quote its author signed (`dproto::stamp`, as `dogefeed.stamp`), and the address its 0.1 coin fee goes to |
| `act_stamp` | `chain`, `op`, `target`, `inputs`, `recipient`, `fee` | the same for a like, follow or tip the client builds (`dproto::sign_action`): the 80 bytes to put in it |

**Only a client whose user has a registered @handle is answered.** Without one, what it takes to get one is open:
`chains`, `coins`, `fee`, `send`, and `x` for `explorer.tag` (is a name taken, and by whom). So a new user can make a
wallet, receive a little ARCADE and claim a name. Anything else answers "index data is only shared with arcades whose
operator has a published @handle…" (`handlegate::NEED`). The client proves the handle with the same `op me` frame an arcade sends:

```
{"t":"op","op":"me","tag":"name","proof":{"net":"arctest","addr":"<home address>","sig":"<signmessage>"}}
```

`sig` is `signmessage` with the Pepecoin magic, over these words:

```
arcade operator
node <client id>
handle @<tag>
chain <net>
```

Here `<client id>` is the client's mesh id: the hex of its ed25519 public key.

## Asking a model (Kiko in the browser)

A light client has no models helper, so it may ask a model through its arcade, when the arcade's owner turned that on
(`light.models {on: true}`, or Options → Kiko; **off by default**). The code is in `crates/arcaded/src/lightmodels.rs`.
The questions are `x` reads without a chain, and the client must have proved a registered @name:

| `cmd` | `req` | Answer |
|---|---|---|
| `model.list` | `{}` | `{models: [{id, arcade, tag, state, small}], left, why, per_day, max_out, experimental}`: the models it may ask now |
| `model.ask` | `{messages, model?, arcade?}` | `{job}`: the answer is being made (one at a time for a client), or `{error}`: why not |
| `model.answer` | `{job}` | `{wait: seconds, so_far}` (`so_far`: what is written of it, when the model's helper sends `{delta}` pieces), then `{content, model, by, left}` or `{error}`, again for two minutes |
| `model.stop` | `{job}` | `{stopped}`: it isn't wanted any more, and the client may ask again (it still counts toward the day) |

- **Who pays:** the arcade's owner, from their credit at the seller (or nothing, with a model of their own). Their
  limits: `per_day` answers for one @name (30), `arc_day` ARCADE a day for all browsers together (1), `max_out` tokens an
  answer (700). An answer counts from its start, and the most it may cost (its question's bytes and `max_out` at the
  offer's prices) is held from what is left of `arc_day` until its cost is known. An error gives both back; an answer
  stopped, or one that ends with no word from the seller, keeps both.
- **Which model:** only Qwen4 35B and others of about that size or bigger (27 billion parameters and up, read from the
  name the seller gives it; a name that tells no size counts as smaller), so that people can expect the same of Kiko
  everywhere. `small: true` lets smaller ones answer too (off by default, not recommended: they are wrong more often), and
  `model.list` marks them `small`, so the browser can say so. Of these, the one the owner named (`model`, or
  `model@arcade`), else a ready offer on the mesh, the bigger ones first, then the cheapest, one the owner has credit at
  first. Only an offer whose answer fits in what is left today is listed or asked, whatever a
  client names; with `arc_day` 0 only free ones, this arcade's own among them.
- **Sizes:** at most 40 messages of plain text, 48 KB together, role system, user or assistant. Four answers are made
  at once, at most two of them for one @name whatever keys it asks with (a stopped one counts until it has ended). An
  answer holds at most 48 KB. One not fetched within 10 minutes is dropped, and one that was, two minutes later (so a
  dropped link can fetch it again). Only the client that asked can fetch it.
- **Experimental:** Kiko is an experiment and gets things wrong; `model.list` says `experimental: true`. A browser that
  offers her says so before the first question, as the arcade's window does (she can be wrong, check every payment, test
  chain first, others can read the questions, no 12 words or keys), and keeps the word on her window.
- **Privacy:** the arcade keeps and logs no question and no answer. The arcade and whoever runs the model can read them,
  and a client should say so.
- An arcade with this off refuses (an error), so a client goes on to its next arcade; so does one asked about a job it
  doesn't have. Any other refusal is an `{error}` answer: the question isn't handed on to other arcades. An arcade from
  before this says "not an explorer read".

## Answered here first

- `x` is answered from what this arcade holds (`local`, as for arcades' own forwarded reads). Only if that fails is it
  asked of other arcades.
- `content` is served if held here; otherwise it is looked for on the mesh.
- Every `site` read may reach the mesh.

- `git` is answered here; only a blob that isn't here, or any read while this arcade borrows the ARCADE chain, reaches
  the mesh. `blobs` never does.

Those four draw on one budget shared by all light clients: `MESH_PER_WINDOW` (40) per 10 seconds. Past it, `x`
gives the local answer (or its error), and `content`, `site` and `git` answer "try again in a few seconds". So an arcade
serving light clients can't be used to flood the rest of the mesh.

## Repositories

A repository's `repo` answer names its manifest, a blob listing its packs and their indexes. So a client reads `repo`,
the manifest (`git`, `/r/git/blob/<manifest>`), every index at once (`blobs`), then the packs the files it shows are
in. Git objects are named by their own hash, so a client can check every file it was sent.

A pack may be bigger than an answer: ask again with `from` at the end of what came, until `size` is reached.

## Limits

Per light link, every 10 seconds:
- 60 question frames (each slice of a sliced question counts);
- 16 MB of answers.

For all light links together, every 10 seconds:
- 64 MB of answers;
- 40 questions asked on of the mesh (above).

Each question:
- at most 256 KB when sent in slices;
- at most 48 KB of hex when the transaction is in the question itself.

Each answer: at most 16 MB.

Past an allowance, the answer is an error with a short reason ("too many questions", "… try again in a few
seconds"); the link stays up.

Answers are made on the link's own thread, so a slow lookup holds up only that client.
