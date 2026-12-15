# Light clients on the mesh

A light client is a program that links to an arcade but keeps no chain of its own: a browser (the Arcade Browser), a
phone wallet. It reads chains, name sites and inscriptions through the arcade it links to, and sends its own signed
transactions through it. Keys never leave the client.

The code is in `crates/arcaded/src/lightsvc.rs`.

## Linking

A light client links exactly as an arcade does:
- over TCP to the mesh port (`host:8421`), or
- over `wss://<host>/mesh`.

It uses the same handshake and its own ed25519 identity, and gives **no listen port**, so nobody dials it back. Then it
says what it is:

```
→ {"t":"lc","op":"hi","app":"Arcade Browser","v":"0.1.0"}
← {"t":"lc","op":"hi","chains":[{"key":"doge","net":"…","name":"Dogecoin","h":6498973,"home":true},…],"name":"…","v":"…"}
```

An arcade from before this change ignores the kind, so the client hears nothing back and tries another arcade.

An arcade serving `MAX_LIGHT` (512) light links answers `{"t":"lc","op":"hi","err":"…"}`.

Each arcade lists the light clients linked to it in `mesh.overview` under `light_clients`, by what they said they are (`app` and `v`, e.g. "Arcade Browser 0.1.0"), with their proven @handle.

A light link is never:
- a holder;
- named to other arcades (`op me` links);
- listed as an operator.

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
| `coins` | `chain`, `addresses` | spendable coins (`sitesvc::coins`); coins holding inscriptions are held back |
| `fee` | `chain` | the fee rate and dust (`sitesvc::fee`) |
| `send` | `chain`, `hex` (or the blob) | broadcast (`sitesvc::broadcast`): checked first, then relayed |

**Index reads need a proven @handle, as for arcades.** These are the reads in `handlegate::GATED_READS`: inscriptions,
tokens, names and the like. The client proves the handle with the same `op me` frame an arcade sends:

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

## Limits

- 60 questions per 10 seconds per light link.
- 1 MB per question.
- 16 MB per answer.
- The inbound link caps per IP and in all apply as for any link.
