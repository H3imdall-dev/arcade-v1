# Models as its own app (moving the AI marketplace out of arcaded)

Status: PLAN, nothing built. Martin 2026-11-16: "we're supposed to have the AI marketplace as its own app only using
the arcade mesh". He chose a **separate helper program** for the seller side (a page can't stay running and call a
model server). Today the marketplace is inside arcaded (docs/LLM.md, `llmsvc.rs` 1,830 lines, the desktop Models
tab, `/openai/v1`), live since v0.1.98.

## 1. The three parts

| part | what it is | holds |
|---|---|---|
| **arcaded** | the arcade, as now | a general **mesh service channel** (§2), nothing about models |
| **arcade-models** | a small program the user runs beside arcaded (like the csm-voice server); own repo `@strawberry/arcade-models` | model servers, prices, slots, seller books (credit, used txids, refunds), buyer records, `sk-arcade-` keys, the OpenAI door |
| **Models app** | an inscribed page in the App Store | offers list, buy credit, chat / Speak box, keys, auto top-up, "Share your model" form |

- A **buyer** who only wants to try models in the page: the app alone is enough (§3).
- A **buyer** with OpenAI programs (coding tools, scripts): runs arcade-models for its `/v1` door.
- A **seller**: runs arcade-models, pointed at its model servers.

## 2. What arcaded keeps: the mesh service channel (`svc`)

General, for any service an app or helper offers; it knows nothing about models or prices.

- **Attach.** A helper opens arcaded's socket and sends `svc.attach {service: "models"}`; that connection stays open
  and carries requests both ways (arcaded pushes `{in: {id, from, body}}`, the helper writes `{out: {id, seq, end,
  body, blob?}}`). One helper per service name; Local only (this computer).
- **Offers.** `svc.offer {service, offer}`: arcaded signs it with the node key and floods it (as `lm` offers today,
  3 h life). `svc.offers {service}` lists everyone's, with the seller's @tag, link state and public name.
- **Ask.** `svc.ask {to, service, body}`: streamed answers (several per id, blobs for audio), over a mesh link,
  reaching the peer by name, relay or UDP introduction (today's `reach()`, ARCADE #19 fix), 20 min longest.
- **Paying.** `svc.pay {to_address, amount, memo}` (the account's ARCADE wallet, a card on the desktop the first
  time per service) and `svc.paid {txid}`: whether that tx is in a block, what it paid to which address, its memo.
- **Grants.** `svc.sign {service, text}`: the account key signs `arcade-svc <service> <text>` (Core-style
  signmessage); `svc.verify`. A helper can't sign anything else with the account key.
- **Pages.** App door `svc`: `offers`, `ask` (a yes card once per window, as `llm` today), and `local` (a call to
  this computer's attached helper, so the Models page can show and change the helper's settings; Admin only).
- Mesh frame kind `sv`. Older arcades ignore it.

About 400 lines, taken from `llmsvc.rs` (frames, offers, reach, ask/answer) made general.

## 3. arcade-models (the helper)

- Rust, one binary, its own home folder. Most of today's `llmsvc.rs` moves here unchanged: model server scan,
  OpenAI field filter, chat + speech, slots per server, reserve/settle in millionths, credit after a block, refunds,
  auto top-up, buyer records, keys.
- Seller: attaches as service `models`, publishes its offer through `svc.offer`, answers `svc` requests.
- Buyer: grants through `svc.sign`, top-ups through `svc.pay`, asks through `svc.ask`.
- OpenAI door on its own port, `http://127.0.0.1:8440/v1` (its own port, so the plain `/v1` path is free again);
  `sk-arcade-` keys as now.
- **Page-only buyers.** When no helper runs here, the Models page does the buyer's part itself through the `svc`
  door: offers, a grant signed by `svc.sign`, top-up by `svc.pay`, chat by `svc.ask`. Records then live in the
  page's storage. Selling always needs the helper.
- Releases: built and published like arcade-v1 releases (signed, on the network); install = one command next to
  arcaded's.

## 4. Order of work (each step its own PR, tested on a closed net first)

1. **arcaded: `svc` channel**, added beside `llmsvc` (nothing removed). Closed test with a tiny echo helper.
2. **arcade-models** from `llmsvc.rs` on top of `svc`. Closed test = today's llmnet.py + llmspeech.py + llmreach.py
   checks, run against the helper.
3. **Models app** page (desktop + website), screenshots, inscribed by @strawberry on arctest.
4. **Live switch:** the GX10 sells Qwen through arcade-models instead of llmsvc; the JB20B buys through the app.
5. **Removal release:** `llmsvc.rs`, the Models tab, `/openai/v1`, the `lm` frame and the `llm.*` commands come out
   of arcaded. The `arcade.llm` page API (APP_API B4) is kept as a thin shim over `svc` so existing apps work.
   Credit held at the GX10 today (0.999 ARCADE, one buyer) moves into the helper's books.

## 5. Open questions (for Martin, one at a time)

- Where arcade-models' code lives: `@strawberry/arcade-models` on ARCADE only, or also GitHub.
- Whether the page-only buyer path (§3) is wanted, or the helper is required for buyers too.
- Port 8440 for the helper's OpenAI door.
