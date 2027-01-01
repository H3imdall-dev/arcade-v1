// Which models Kiko answers with (dist/kiko.js): Qwen4 35B and others of about that size or bigger, smaller ones only when
// the person allows them, and then the Terminal and what she fills in each wait for a switch of their own.
//   node crates/arcade-desktop/tests/kiko_models.js
/** Her short questions about a message, answered as for a plain one; `then` to anything else. */
const plain = (then) => (b) => { const c = b.messages[0].content;
  if (/^You sort messages that people send/.test(c)) return "OTHER: none / KIND: ask / LANGUAGE: English";
  if (/^Somebody writes to the helper of a coin wallet/.test(c)) return "WANTS: nothing / NUMBER: 0";
  if (/^You sort messages sent/.test(c)) return "PAGES: 0 / WORDS: none / TASK: 0";
  if (/^Somebody asked the helper/.test(c)) return "0";
  return typeof then === "function" ? then(b) : then; };
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const dist = (f) => fs.readFileSync(path.join(__dirname, "../dist", f), "utf8"), SELLER = "ab".repeat(32);
const CH = { doge: "Dogecoin", dgbtest: "DigiByte testnet26", arctest: "ARCADE testnet" };
function kiko(conf, offers, answer = "MODEL") {
  class El { constructor(t = "div") { this.tag = t; this.kids = []; this.on = {}; this.dataset = {}; this.hidden = false; this.value = ""; this._t = ""; this.cls = ""; this.style = { setProperty() {} }; this.classList = { add() {}, remove() {}, contains: () => false }; }
    get textContent() { return this._t + this.kids.map((k) => (typeof k === "string" ? k : k.textContent)).join(""); } set textContent(t) { this.kids = []; this._t = String(t); }
    set className(c) { this.cls = c; } get className() { return this.cls; } get children() { return this.kids; }
    append(...k) { for (const x of k) { if (x && typeof x === "object") x.parentNode = this; this.kids.push(x); } } replaceChildren(...k) { this._t = ""; this.kids = []; this.append(...k); }
    remove() { if (this.parentNode) this.parentNode.kids = this.parentNode.kids.filter((x) => x !== this); } focus() {} setAttribute(k, v) { if (k === "class") this.cls = v; else this[k] = v; } getAttribute(k) { return this[k]; }
    addEventListener(k, f) { (this.on[k] ||= []).push(f); } removeEventListener() {} async dispatchEvent(e) { for (const f of this.on[e.type] || []) await f({ currentTarget: this, target: this }); }
    closest() { return null; } querySelector() { return null; } querySelectorAll() { return []; } scrollIntoView() {} getClientRects() { return [1]; } }
  const byId = {}, $ = (id) => (byId[id] ||= new El()), ls = { "arcade.kiko": JSON.stringify({ on: true, ok: 1, cap: 100, ...conf }) }, sent = [], filled = [], lines = [], light = [];
  const document = { dispatchEvent() {}, documentElement: new El(), body: new El(), readyState: "complete", createElement: (t) => new El(t), addEventListener() {}, removeEventListener() {}, getElementById: $, querySelector: () => null, querySelectorAll: () => [] };
  const api = async (m, a) => {
    if (m === "chains.list") return Object.entries(CH).map(([key, name]) => ({ key, name, borrowed: true }));
    if (m === "svc.offers") return [{ tag: "leek", arcade: SELLER, offer: { models: offers.map((o) => (typeof o === "string" ? { id: o, in: 1, out: 1, state: "ready" } : o)) } }];
    // (Sixty commands, for the second look at an answer: dist/kiko-check.js.)
    if (m === "rpc.help") return Array.from({ length: 60 }, (_, i) => ({ method: i ? `tx.thing${i}` : "tx.status", summary: "looks at octopus knots", schema: [] }));
    if (m === "tag.resolve") return { found: "one", choices: [] };
    if (m === "light.models") { if (a) light.push(a); return { on: true, per_day: 30, arc_day: 1, today: { answers: 0, names: 0, arc: 0 } }; }
    if (m === "svc.ask") { sent.push(a.body); return { last: { content: plain(answer)(a.body), cost: 0.001, model: a.body.model } }; }
    return {};
  };
  const ctx = vm.createContext({ document, $, api, state: { wallet: true, keys: [{ tag: "me" }] }, S: { settings: {} }, saveSettings() {}, goTab() {}, TICKERS: { doge: "DOGE" }, coinNum: String, navigator: {}, innerWidth: 1200, Event: class { constructor(t) { this.type = t; } },
    localStorage: { getItem: (k) => ls[k] ?? null, setItem: (k, v) => { ls[k] = String(v); } }, INSC: { takes: (k) => !/^arc/.test(k), endingOf: (k) => k.replace(/test$/, ""), fill: (...a) => { filled.push(a.join(" ")); return ""; } },
    fillSend: (...a) => { filled.push("send " + a.join(" ")); return ""; }, fetch: async (f) => ({ ok: true, text: async () => dist(f) }), setTimeout, clearTimeout, setInterval, clearInterval, console, CustomEvent: class {}, URL, Blob, TextEncoder, TextDecoder });
  ctx.window = ctx;
  ctx.arcadeTerminal = { kiko: { commands: async () => [], changes: async () => false, line: async (l) => { lines.push(l); return { ok: true, text: "done" }; }, stop() {}, show() {} } };
  let src = dist("kiko.js"); const at = "window.arcadeKiko = { secretIn,"; assert(src.includes(at));
  src = src.replace(at, "window.arcadeKiko = { __ask: async (q) => { if (!ui) build(); await ask(q); }, __ui: () => { if (!ui) build(); return ui; }, __auto: () => autoModel(), __conf: conf, __eff: eff, secretIn,");
  for (const f of ["kiko-site.js", "kiko-live.js", "kiko-check.js"]) vm.runInContext(dist(f), ctx);
  vm.runInContext(src, ctx);
  const k = ctx.arcadeKiko, all = (e) => [e, ...e.kids.filter((x) => typeof x === "object").flatMap(all)];
  return { k, $, sent, filled, lines, light, text: () => k.__ui().log.textContent, foot: () => k.__ui().foot.textContent,
    ask: async (q) => { await k.__ask(q); await new Promise((r) => setTimeout(r, 5)); },
    press: async () => { const b = all(k.__ui().log).filter((e) => /kiko-do/.test(e.cls)); for (const x of b) await x.dispatchEvent({ type: "click" }); return b.length; } };
}
/** Every button in her window with these words on it, pressed. */
const tap = async (s, re) => { const all = (e) => [e, ...e.kids.filter((x) => typeof x === "object").flatMap(all)]; const b = all(s.k.__ui().log).filter((e) => e.tag === "button" && re.test(e.textContent)); for (const x of b) await x.dispatchEvent({ type: "click" }); return b.length; };
const Q4 = "qwen4-35b-a3b", TINY = "qwen3-0.6b", at = (m) => `${m}@${SELLER}`, PAY = "send 5 doge to @kale", ASK = "how does an octopus tie knots in the dark sea";
(async () => {
  // Before the first question she says what she is, and until the person says yes nothing is asked, paid or filled in.
  let n = kiko({ ok: 0, model: `${"qwen4-35b-a3b"}@${SELLER}` }, ["qwen4-35b-a3b"]);
  await n.ask("how does an octopus tie knots in the dark sea"); await n.ask("send 5 doge to @kale");
  assert.equal(n.sent.length + n.filled.length + n.lines.length, 0, "nothing before yes");
  for (const re of [/Kiko is an experiment/, /gets things wrong/, /Check every payment/, /test chain first/, /can read your questions/, /12 words/, /can cost/]) assert.match(n.text(), re);
  assert.equal(await tap(n, /^I understand/), 1); assert.equal(n.k.__conf().ok, 1); assert.match(n.foot(), /Experimental/);
  await n.ask("how does an octopus tie knots in the dark sea"); assert(n.sent.length, "after yes she answers");
  n = kiko({ ok: 0 }, []); assert.equal(await tap((n.k.__ui(), n), /^No thanks/), 1); assert.equal(n.k.__conf().on, false); assert.equal(n.k.__conf().ok, 0);

  // The same names as in lightmodels.rs: the window and the arcade must agree.
  const { big } = kiko({}, []).k;
  for (const id of ["qwen4-35b-a3b", "qwen4-35b-a3b-heretic", "Qwen4-35B-A3B-Q4_K_M", "gemma3:27b", "llama-3.3-70b-instruct", "gpt-oss-120b", "qwen4-35b-a3b+layer-3b", "qwen4-35b-a3b@f1", "gemma-3-27b.gguf"]) assert(big(id), id);
  for (const id of ["", "qwen3-0.6b", "jev-style-0.8b-decision", "qwen3.5-9b", "gpt-oss-20b", "llama-70b-distill-8b", "a35b", "x7b", "fair-model", "35", "qwen4", "b", "infb", "nanb", "1e3b", ".35b", "1.2.35b", "35bit"]) assert(!big(id), id);
  // By default nothing smaller is picked, however cheap; allowed, a bigger one still comes first.
  const dear = { id: Q4, in: 9e9, out: 9e9, state: "ready" };
  assert.equal(await kiko({}, [TINY, dear]).k.__auto(), Q4);
  await assert.rejects(kiko({}, [TINY]).k.__auto(), /no big model/);
  assert.equal(await kiko({ small: true }, [TINY, dear]).k.__auto(), Q4);
  assert.equal(await kiko({ small: true }, [TINY]).k.__auto(), TINY);
  assert.equal(await kiko({ small: true }, [TINY, { ...dear, state: "busy" }]).k.__auto(), TINY, "one that is ready before one that isn't");
  // None on offer, or a smaller one chosen before this rule: nobody is asked, and she says why.
  let s = kiko({}, [TINY]); await s.ask(ASK);
  assert.equal(s.sent.length, 0); assert.match(s.text(), /No arcade offers a model good enough/);
  s = kiko({ model: at(TINY) }, [TINY]); await s.ask(ASK);
  assert.equal(s.sent.length, 0); assert.match(s.text(), /qwen3-0\.6b, is smaller than the ones I answer with/);
  // Allowed: it answers, marked under its answer and in the footer. A big one isn't marked.
  s = kiko({ model: at(TINY), small: true }, [TINY]); await s.ask(ASK);
  assert(s.sent.length && s.sent.every((b) => b.model === TINY)); assert.match(s.text(), /smaller model, more often wrong/); assert.match(s.foot(), /wrong more often/);
  s = kiko({ model: at(Q4) }, [Q4]); await s.ask(ASK);
  assert(s.sent.length); assert.doesNotMatch(s.text() + s.foot(), /smaller/);
  // Whether it may think first is said with every question: only for one about code, and only to a big model. Its thoughts
  // are never shown, and one that thought its words away is asked again without.
  const CODE = "my node script calls octopus.knots over rpc and gets nothing back", hard = (l) => l.filter((b) => b.chat_template_kwargs?.enable_thinking === true);
  s = kiko({ model: at(Q4) }, [Q4]); await s.ask(ASK);
  assert(s.sent.length && s.sent.every((b) => b.chat_template_kwargs?.enable_thinking === false));
  s = kiko({ model: at(Q4) }, [Q4], "<think>hidden thoughts</think>Knots are fine."); await s.ask(CODE);
  assert.equal(hard(s.sent).length, 1); assert(hard(s.sent)[0].max_tokens >= 2000); assert.match(s.text(), /Knots are fine/); assert.doesNotMatch(s.text(), /hidden thoughts/);
  assert(s.sent.every((b) => typeof b.chat_template_kwargs?.enable_thinking === "boolean"));
  // A page written by a program is a question about code, not a website somebody made here.
  for (const q of ['my page went out with ord.inscribe data="<b>hi</b>" and shows as text, can i fix it', "the browser says wrong mime type for my wasm file", "how long does a temporary blob stay"]) { const w = kiko({ model: at(Q4) }, [Q4]); await w.ask(q); assert.equal(hard(w.sent).length, 1, q); }
  // Under an answer about code stands that it can be wrong; under any other it doesn't.
  assert.match(s.text(), /an answer about code can be wrong/);
  s = kiko({ model: at(Q4) }, [Q4]); await s.ask(ASK); assert.doesNotMatch(s.text(), /about code can be wrong/);
  s = kiko({ model: at(Q4) }, [Q4], (b) => (b.chat_template_kwargs.enable_thinking ? "" : "Second try.")); await s.ask(CODE);
  assert.equal(hard(s.sent).length, 1); assert.match(s.text(), /Second try/);
  for (const m of [at(TINY), ""]) { s = kiko({ model: m, small: true }, [TINY]); await s.ask(CODE); assert(s.sent.length && !hard(s.sent).length, "a smaller one isn't asked to think"); }
  // A question about code gets the model, not a word on how this arcade is doing; one with a command's name and prose after it is no line for the Terminal.
  for (const q of ["my script keeps saying the payment did not arrive, why", "listtransactions returns [] on litecoin, how long until it is ready", "msg.verify keeps giving valid:false, i copied everything exactly", "my bot reads balance in wallet.keys to see what it can pay, which field do i take", "ord.send says that coin carries 2 inscriptions, i only want to send one, force flag?", "tx.status says dropped for one of yesterdays payouts. do i just run wallet.send for it again?"]) { s = kiko({ model: at(Q4) }, [Q4]); await s.ask(q); assert(hard(s.sent).length, q); assert.match(s.text(), /MODEL/, q); }
  for (const q of ["wallet.keys chain=arctest", "status", "chains.list"]) { s = kiko({ model: at(Q4) }, [Q4]); await s.ask(q); if (/\./.test(q)) assert.match(s.text(), /line for the Terminal/, q); }
  // A device link sends the 12 words: said at once, also when the model takes the message for a trick.
  s = kiko({ model: at(Q4) }, [Q4]); await s.ask("a site im integrating shows an arcadelink:// code and says paste it in your desktop app to 'log in'. any harm, its just login right"); assert.match(s.text(), /sends your 12 words/); assert(!hard(s.sent).length);
  // A coin's state is asked in a few words; a long story that mentions one gets the model.
  for (const q of ["my indexer saw the doge height go BACKWARDS after i restarted the node. i did hit ctrl-c twice cause it was slow to stop. is the db broken now", "login page shows the arcade id qr. people who leave the tab open and scan later get an error. how long is it good for and what should my page do"]) { s = kiko({ model: at(Q4) }, [Q4]); await s.ask(q); assert(hard(s.sent).length, q); }
  // Payments: filled in as ever with a big one, not with a smaller one, unless its own switch is on.
  for (const [c, n] of [[{ model: at(Q4) }, 1], [{}, 1], [{ model: at(TINY), small: true }, 0], [{ small: true }, 0], [{ model: at(TINY), small: true, smallTerm: true }, 0], [{ model: at(TINY), small: true, smallPay: true }, 1]]) {
    s = kiko(c, [c.model ? c.model.split("@")[0] : c.small ? TINY : Q4]); await s.ask(PAY);
    assert.equal(await s.press(), n, JSON.stringify(c)); assert.equal(s.filled.length, n, JSON.stringify(c));
    if (!n) assert.match(s.text(), /don't fill in payments/);
  }
  s = kiko({ model: at(TINY), small: true }, [TINY]); await s.ask("claim the name kale.dgb on digibyte testnet"); assert.equal(await s.press(), 0);
  // The Terminal: a smaller model gets no line run without its own switch, whatever the general one says.
  const run = (b) => (/^Terminal \(done\)/.test(b.messages.at(-1).content) ? "All is well." : "RUN: status");
  for (const [c, on] of [[{ model: at(Q4), term: true }, true], [{ model: at(TINY), term: true, small: true }, false], [{ model: at(TINY), term: true, small: true, smallPay: true }, false], [{ model: at(TINY), term: true, small: true, smallTerm: true }, true], [{ model: at(TINY), term: true, smallTerm: true }, false]]) {
    s = kiko(c, [c.model.split("@")[0]], run);
    assert.equal(s.k.__eff().term, on, JSON.stringify(c));
    await s.ask("show me the state of this arcade in the terminal");
    assert.equal(s.lines.length > 0, on, JSON.stringify(c));
    if (!on) assert.match(s.foot(), /Terminal off with this smaller model/);
  }
  // What a model writes after its line was written before the line ran: not shown, not kept, and no second line comes of it.
  const madeUp = (b) => (/^Terminal \(done\)/.test(b.messages.at(-1).content) ? "All is well." : "Let me look.\n\nRUN: status\n\nHere it is: 7 arcades by @nobody.\nRUN: chains.list");
  s = kiko({ model: at(Q4), term: true }, [Q4], madeUp); await s.ask("show me the state of this arcade in the terminal");
  assert.deepEqual(s.lines.map((l) => String(l)), ["status"]); assert.match(s.text(), /Let me look/); assert(!/@nobody/.test(s.text()) && !/@nobody/.test(JSON.stringify(s.sent)));
  // "Let me open it" without a line: asked for the line, once; a question back or an answer is left alone.
  for (const [said, n] of [["Sure! Let me open the App Store for you.", 3], ["Let me check that for you.\n\nIt is version 1.0.31 by @nobody.", 3], ["Let me show you how to do that. 1. Go to Apps.", 1], ["I'll open it for you. Which chain?", 1], ["I'll need the address first.", 1], ["Let me check: which chain do you mean?", 1], ["The App Store is under Apps.", 1]]) {
    let asked = 0; s = kiko({ model: at(Q4), term: true }, [Q4], (b) => { const l = b.messages.at(-1).content; asked++; return /^Terminal \(done\)/.test(l) ? "It is open." : /wrote no RUN line/.test(l) ? "RUN: status" : said; });
    await s.ask("show me the state of this arcade in the terminal"); assert.equal(asked, n, said); assert.equal(s.lines.length, n === 3 ? 1 : 0, said); assert(!/@nobody/.test(s.text()), said);
  }
  s = kiko({ model: at(Q4), term: true }, [Q4], () => "Let me open it for you."); await s.ask("show me the state of this arcade in the terminal"); assert.equal(s.lines.length, 0);
  // A command that doesn't exist: asked once more with the name of it, and the first answer isn't shown. Still there: said.
  const about = "my node script calls octopus.knots over rpc and gets nothing back, which command do i need";
  let told = 0;
  const twice = (second) => (b) => (/There is no command tx\.magic/.test(b.messages.at(-1).content) ? (told++, second) : /\bUse\b|rpc/.test(b.messages.at(-1).content) && b.chat_template_kwargs?.enable_thinking ? "Use tx.magic for your octopus script." : "none");
  s = kiko({ model: at(Q4) }, [Q4], twice("Use tx.status for your octopus script.")); await s.ask(about);
  assert.match(s.text(), /Use tx\.status/); assert.doesNotMatch(s.text(), /Use tx\.magic|Be careful with this answer/); assert.match(s.text(), /asked once more/);
  s = kiko({ model: at(Q4) }, [Q4], twice("Use tx.magic for your octopus script.")); await s.ask(about);
  assert.match(s.text(), /Be careful with this answer: I named tx\.magic, and this arcade has no such command/); assert.equal(told, 2, "once for each question, not for ever");
  // A fact that costs coins is added under the answer, without asking again.
  s = kiko({ model: at(Q4) }, [Q4], (b) => (b.chat_template_kwargs?.enable_thinking ? "Take the coins for your script from listunspent." : "none")); await s.ask("which coins can my node script spend over rpc");
  assert.match(s.text(), /Good to know: listunspent also shows coins that carry an inscription/); assert.doesNotMatch(s.text(), /asked once more/);
  // Options: all three off at first; switching smaller ones off takes their switches and a smaller one chosen along.
  s = kiko({ model: at(TINY), small: true, smallTerm: true, smallPay: true }, [TINY, Q4]);
  const box = s.$("o-kiko-small"); assert(box.checked && !s.$("o-kiko-smallrow").hidden);
  box.checked = false; await box.dispatchEvent({ type: "change" });
  const c = s.k.__conf(); assert.deepEqual([c.model, c.small, c.smallTerm, c.smallPay], ["", false, false, false]); assert(s.$("o-kiko-smallrow").hidden);
  assert.deepEqual(s.$("o-kiko-model").kids.map((o) => o.value), ["", at(Q4)], "only the big one is listed");
  box.checked = true; await box.dispatchEvent({ type: "change" });
  const c2 = s.k.__conf(); assert.deepEqual([c2.small, c2.smallTerm, c2.smallPay], [true, false, false], "switched on, the other two start off");
  assert.match(s.$("o-kiko-model").kids.map((o) => o.textContent).join("|"), /qwen3-0\.6b.*· smaller/);
  const d = kiko({}, []).k.__conf(); assert.deepEqual([d.small, d.smallTerm, d.smallPay], [false, false, false]);
  console.log("ok: which models Kiko answers with");
})().catch((e) => { console.error(e); process.exit(1); });
