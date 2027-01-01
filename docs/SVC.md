# Services over the mesh (`svc`)

A general channel for programs on this computer to offer a service to other arcades and to ask theirs. Arcaded only
carries it; it knows nothing about what a service does. The first user will be the AI marketplace's helper
(arcade-models), moving the marketplace out of arcaded. Code: `crates/arcaded/src/svcmesh.rs`.

## A helper (the service's side)

Open the API socket and send `{"cmd": "svc.attach", "service": "<name>"}`. The name is 1-32 characters of a-z, 0-9
and `-`. The connection then stays open:

- **arcaded writes** `{"ok": true, "result": {service, node, pay_to, tag}}` first (this arcade's node id, its ARCADE
    address and @tag), then:
  - `{"in": {id, from, who, tag, body}}` for each request. `from` is the asking arcade's node id. `who` is the
    asker's ARCADE address, proved by a grant its wallet signed for this service at this arcade (null when it has
    no ARCADE wallet), and `tag` is that address's @tag.
  - `{"cancel": {id, why}}` when the asker's link goes down.
  - `{"offered": bool}` or `{"error": ...}` for the helper's own lines.
- **the helper writes:**
  - `{"out": {id, ev?, blob?, end?, err?}}`, any number per request. `blob` is base64 bytes, split into 48 KiB
    frames on the wire. The last answer carries `end: true` or `err`.
  - `{"offer": {...}}`: its offer, at most 16 KiB. This arcade signs it with its node key and spreads it over the
    mesh, again every 10 minutes while the helper stays attached. `{"offer": null}` withdraws it.

There is one helper per service name. When the helper's connection closes, its open requests get "the service
stopped", and its offer is withdrawn at once.

## Commands

| command | perm | what |
|---|---|---|
| `svc.offers {service?}` | Read | every arcade's offer: service, arcade, tag, public name, pay_to, linked, offer |
| `svc.services` | Read | the helpers attached here, with their open requests and `streams` |
| `svc.ask {to, service, body, timeout?, stream?}` | Local | ask a service at an arcade (this one too). Returns `{last, answers: [{ev, blob?}]}`. With `"stream": true` on the socket, one line per answer as it comes, then `{ok, result: {last}}`. |
| `svc.open {to, service, body}` | Local | API socket only: open a stream (below); the connection becomes it |
| `svc.pay {to, amount, memo, client_ref?}` | Tip | ARCADE to an address, with a memo of up to 80 bytes |
| `svc.paid {txid, memo?}` | Read | whether it is in a block (`in_block`), what it `paid` this arcade's address, and whether `memo_found` |

**Reaching an arcade:** an ask reaches it by its public name, a relay, or a UDP introduction, waiting up to 25 s.
It may take up to 20 minutes, with at most 3 minutes between answers.

## Streams

A long-lived two-way byte stream between a program here and a service's helper at an arcade (this one too: `to`
`"self"`), for as long as both keep it: a terminal, a tunnel. No overall time limit. Code:
`crates/arcaded/src/svcstream.rs`.

**The asker** opens a socket connection per stream and sends `{"cmd": "svc.open", "to": "<node id>|self", "service":
"<name>", "body": ...}` (`body` any JSON, at most 48 KiB packed). The arcade is reached as an ask is (up to 25 s, 60 s
through a relay), then arcaded waits for the helper's answer:

- refused, unreachable or no answer: one line `{"ok": false, "error": ...}` and the connection is done. An arcade
  that says nothing at all within 25 s gets "that arcade doesn't take streams (update it)"; one that heard the open
  but whose helper didn't answer within about a minute gets "the service at that arcade didn't answer the open in
  time".
- accepted: `{"ok": true, "result": {"stream": <id>}}`, and from then on the connection is the stream:
  - **arcaded writes** `{"data": "<base64>"}` as bytes arrive, `{"error": ...}` for a line of the asker's it
    couldn't take, and `{"close": {"why": ...}}` last; then it ends the connection.
  - **the asker writes** `{"data": "<base64>"}` (at most 1 MiB a line) and `{"close": {}}` to end it (what it wrote
    before still goes first). Closing the connection ends the stream at once.

**The helper**, over its `svc.attach` connection:

- arcaded writes `{"open": {id, from, who, tag, body}}` (`who` and `tag` proven as for asks); the helper answers
  `{"accept": {id}}` or `{"refuse": {id, why}}` within 60 s, else it is refused for it.
- then both ways `{"data": {id, b64}}`; arcaded also writes `{"took": {id, n}}` as the far end takes bytes (`n`: all
  of this stream's bytes it took so far), and `{"close": {id, why}}` once the stream ended, whoever ended it. The
  helper writes `{"close": {id, why?}}` to end one.
- when the helper detaches, its streams close (what it wrote still goes first).

**Limits.** At most 1 MiB sent and not yet taken by the far end, per direction per stream: the receiving arcade
counts bytes as written to its local end's connection and acknowledges every 256 KiB. Arcaded holds at most 1 MiB
more waiting to go per stream; a writer past that waits (for a helper that is its whole connection, so a helper with
many streams can use `took` to keep each one under 2 MiB ahead). A keepalive goes every 30 s; a stream that heard
nothing from the other side for 90 s closes. A stream closes when the last link to that arcade goes. At most 64
streams with one arcade and 256 in all (either way); more are refused.

## Wire

Frames are `{"t": "sv", ...}`; older arcades ignore the kind.

- `offer {s, o, at, tag, name, pay_to, body, sig}`, flooded and kept 30 minutes.
- `q {id, seq, end}` plus a piece of the request (zlib JSON `{service, body, grant}`, 48 KiB pieces), over crvia.
- `a {id, seq, end, ev?, err?}` plus a piece of answer bytes.

- Streams, by the opener's stream `id` (`up: true` when the opener sent it):
  - `o {id}` plus the zlib JSON `{service, body, grant}` (one frame, at most 48 KiB); `oa {id}` accepted,
    `or {id, why}` refused. The far arcade sends `k` at once when it has the open, so the opener knows it takes
    streams while its helper decides.
  - `d {id, up, seq}` plus up to 48 KiB of data; `c {id, up, seq, why}` closes, at the `seq` after its side's last
    piece (pieces and the close are put back in order: they may come over two links).
  - `dk {id, up, n}`: bytes taken so far (every 256 KiB); `k {id, up}`: keepalive.
  - They ride the service lane with asks. An arcade without streams ignores them.

A grant is a Core-style signmessage, by the asker's ARCADE address, of
`arcade-svc grant <service> <arcade> <address> <expires>`. It lasts a year at most.

## Spending allowances (2026-11-21)

An app may be given an allowance for a service: up to N ARCADE a day that it spends without a card, so it can keep
its own credit topped up while it runs unattended. Any app, any service.

- `arcade.svc.askAllowance(service, perDay, reason?)` asks the person on a card ("<app> asks to spend up to N ARCADE
  a day on AI models (reason)"); `arcade.svc.allowance(service)` reads `{per_day, spent_today, left, payments}`.
- A payment the app asks for with `arcade.svc.local(service, {what: "buy", amount, ...})` that fits what is left today
  (UTC) is counted at once (`apps.allowance_use`) and goes without a card; one beyond it asks as before. A payment that
  fails is given back.
- With an allowance for a service, the app's other uses of it (asks, chats, the helper's reads) need no
  once-a-window card either, nor does spending credit already bought there, which isn't counted against the N a day. The
  card says so. A new key still asks.
- The person sees and changes it in the app's details (Apps → Details → Allowances; 0 takes it away), or with
  `apps.perms {id, set: {allowances: {<service>: N}}}`. Uninstalling the app takes its allowances away, with its
  switches and its folder.
