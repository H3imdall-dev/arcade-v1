// The Feed tip card an app window shows (dist/appwindow.js, arcade.feed act kind "tip"): it must name the coin, the
// chain and the person paid, mark real coins, and show nothing (and send nothing) when the arcade can't say them.
// Runs the real appwindow.js in a vm with a stub page and a stub api; the card's Yes button is pressed for it.
//   node crates/arcade-desktop/tests/appwindow_tip_card.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "..", "dist", "appwindow.js"), "utf8");
const TXID = "ab".repeat(32);

// One app window; `tipTo` is what feed.tip_to answers (a function may throw). Returns what happened.
async function run(msg, tipTo, est) {
  const calls = [], cards = [], replies = [], told = [];
  let clock = 5000;
  const mkEl = (tag) => ({ tag, children: [], style: {}, textContent: "", className: "",
    append(...c) { this.children.push(...c); }, remove() { this.removed = true; }, focus() {}, setAttribute() {}, addEventListener() {} });
  const text = (e) => (typeof e === "string" ? e : [e.textContent, ...e.children.map(text)].filter(Boolean).join(" | "));
  const frameWin = { postMessage: (b) => { if (b && b.seq !== undefined) replies.push(b); if (b && b.arcade === "app" && b.card) told.push(b.card); } };
  const app = mkEl("iframe"); app.contentWindow = frameWin;
  const handlers = {}, early = [];
  const document = { title: "", hidden: false, getElementById: (i) => (i === "app" ? app : mkEl("div")), createElement: mkEl,
    body: { append(ov) { const box = ov.children[0]; cards.push(text(box)); const btns = box.children[box.children.length - 1]; 
      // Yes at once (a key or click meant for the app) is no answer; after a quiet second it is.
      setTimeout(() => { const y = btns.children[1]; y.onclick(); early.push(!!ov.removed); clock += 1001; y.onclick(); }, 0); } },
    head: mkEl("head"), addEventListener() {} };
  const api = async (cmd, body) => {
    calls.push([cmd, body]);
    if (cmd === "apps.perms") return { feed: true, wallet: true };
    if (cmd === "chains.list") return { chains: [{ key: "arctest", home: true }] };
    if (cmd === "feed.tip_to") return tipTo();
    if (cmd === "inscribe.estimate") return { fee: 1, locked: 1, ...est };
    if (cmd === "ord.inscribe_estimate") return { chain: "Dogecoin", unit: "DOGE", format: "doginal", transactions: 2, fee: 1, postage: 1, max_file_bytes: 400000, ...est };
    if (cmd === "ord.inscribe") return { id: "j1", txids: [], sent: 1, total: 1, state: "sent" };
    if (cmd === "apps.allowance") return { id: "x", per_day: 0 };
    if (cmd === "feed.act") return { txid: "00".repeat(32), fee: 1 };
    return {};
  };
  const any = () => new Proxy(function () {}, { get: (t, k) => (k === "then" ? undefined : any()), apply: () => any() });
  const window = new Proxy({ addEventListener: (k, f) => { handlers[k] = f; }, open() {} }, { get: (t, k) => (k in t ? t[k] : any()), set: (t, k, v) => ((t[k] = v), true) });
  const ctx = { window, document, api, IN_BROWSER: false, homeCoins: (v) => v, URLSearchParams, URL, console, performance: { now: () => clock }, setTimeout: (f, ms) => { const h = setTimeout(f, ms); if (ms >= 500) h.unref(); return h; }, clearTimeout, TextEncoder, setInterval: () => 0, Date, Promise, Math, Number, String, JSON, Object, Array, Error,
    location: { search: "?id=x&title=SomeApp&frame=" + encodeURIComponent("http://127.0.0.1:8421/app/arctest/" + "cd".repeat(32)), origin: "http://127.0.0.1:8421" } };
  vm.createContext(ctx); vm.runInContext(src, ctx);
  await handlers.message({ source: frameWin, data: { arcade: "feed", seq: 1, ...msg } });
  assert.ok(early.every((gone) => !gone), "a Yes before the quiet second closes no card");
  assert.strictEqual(told.length, 0, "the app isn't told of a card as it opens");
  return { calls, cards, reply: replies[replies.length - 1], act: calls.find((c) => c[0] === "feed.act"), names: calls.map((c) => c[0]) };
}

const tip = { op: "act", kind: "tip", target: TXID, amount: 500000000, chain: "doge" };
const DOGE = { to: "DAuthorAddr1111111111111111111111", tag: "alice", chain: "doge", name: "Dogecoin", unit: "DOGE", test: false };

(async () => {
  // 1. An app picks Dogecoin: the card says DOGE, Dogecoin, who is paid, and that these are real coins.
  let r = await run(tip, () => DOGE);
  assert.strictEqual(r.cards.length, 1, "one card");
  const card = r.cards[0];
  assert.ok(card.includes("5 DOGE"), "the amount with its unit: " + card);
  assert.ok(card.includes("Dogecoin"), "the chain's name: " + card);
  assert.ok(card.includes("@alice") && card.includes(DOGE.to), "the author's @tag and address: " + card);
  assert.ok(/real coins/.test(card), "real coins are marked: " + card);
  assert.ok(r.names.indexOf("feed.tip_to") >= 0 && r.names.indexOf("feed.tip_to") < r.names.indexOf("feed.act"), "asked before the send: " + r.names);
  assert.strictEqual(JSON.stringify(r.calls.find((c) => c[0] === "feed.tip_to")[1]), JSON.stringify({ target: TXID, chain: "doge" }));
  assert.ok(r.act, "sent after Yes");
  assert.strictEqual(r.act[1].chain, "doge", "the same chain goes to feed.act");
  assert.strictEqual(r.act[1].amount, 500000000);
  assert.strictEqual(r.act[1].target, TXID);
  assert.strictEqual(r.reply.ok, true);

  // 2. Test coins, an author without a @tag: the unit and the address, no real-coin mark.
  r = await run({ ...tip, chain: undefined, amount: 150000000 }, () => ({ to: "nTestAuthor22222222222222222222222", tag: null, chain: "peptest", name: "Pepecoin testnet", unit: "PEPtest", test: true }));
  assert.ok(r.cards[0].includes("1.5 PEPtest") && r.cards[0].includes("Pepecoin testnet") && r.cards[0].includes("nTestAuthor22222222222222222222222"), r.cards[0]);
  assert.ok(!/real coins/.test(r.cards[0]) && !r.cards[0].includes("@"), r.cards[0]);
  assert.strictEqual(r.act[1].chain, undefined, "no chain picked: none sent");

  // 3. The arcade can't say who is paid (no such post, a chain it can't write to): no card, nothing sent.
  r = await run(tip, () => { throw new Error("that post isn't in a block yet; tip it once it is"); });
  assert.strictEqual(r.cards.length, 0, "no card");
  assert.ok(!r.act, "nothing sent");
  assert.ok(r.reply && r.reply.ok === false && /isn't in a block/.test(r.reply.error), JSON.stringify(r.reply));

  // 4. An answer with blanks is refused the same way: never a card with a hole in it.
  for (const blank of [{ ...DOGE, unit: "" }, { ...DOGE, name: "" }, { ...DOGE, to: "" }, null]) {
    r = await run(tip, () => blank);
    assert.strictEqual(r.cards.length, 0, "no card for " + JSON.stringify(blank));
    assert.ok(!r.act && r.reply.ok === false, JSON.stringify(r.reply));
  }

  // 5. A tip of nothing is refused before any lookup; a like needs no card and no lookup.
  r = await run({ ...tip, amount: 0 }, () => DOGE);
  assert.ok(!r.cards.length && !r.act && !r.names.includes("feed.tip_to") && r.reply.ok === false);
  r = await run({ ...tip, kind: "like" }, () => DOGE);
  assert.ok(!r.cards.length && r.act && !r.names.includes("feed.tip_to") && r.reply.ok === true);

  // 6. An app's inscription with an app card's JSON beside it is refused without a question; other JSON is shown whole.
  for (const json of [{ app: { name: "Mine", transfer_to: "x" } }, '{"game":{"name":"Mine"}}']) {
    r = await run({ arcade: "inscribe", data: "x", json }, () => DOGE);
    assert.ok(!r.cards.length && r.reply.ok === false && /Apps tab/.test(r.reply.error), JSON.stringify(r.reply));
    assert.ok(!r.names.includes("inscribe"));
  }
  r = await run({ arcade: "inscribe", data: "x", json: { score: 12 } }, () => DOGE);
  assert.ok(r.cards[0].includes('{"score":12}') && r.names.includes("inscribe"), r.cards[0]);

  // 6b. What the content does with a name, and its text, are on the card of both kinds of inscription; metadata is whole.
  const key = { says: [{ level: "red", text: "Adds a deploy key to the name frog.doge: DStranger" }] };
  for (const kind of [{}, { format: "ord", chain: "doge", metadata: { long: "m".repeat(400) + "end" } }]) {
    r = await run({ arcade: "inscribe", data: '{"p":"deploy-key"}', note: "save your score", ...kind }, () => DOGE, key);
    const c = r.cards[0];
    assert.ok(c.includes("frog.doge: DStranger") && c.split('{"p":"deploy-key"}').length === 2, c);
    assert.ok(!kind.metadata || c.includes("end"), "the metadata's end: " + c);
  }
  // 6c. An allowance's card says what else it lets the app do.
  r = await run({ arcade: "svc", op: "ask_allowance", service: "models", per_day: 0.01 }, () => DOGE);
  assert.ok(/in your name without asking/.test(r.cards[0]) && /credit you already bought/.test(r.cards[0]), r.cards[0]);

  // 7. A delete is asked first, with what it names.
  r = await run({ ...tip, kind: "delete" }, () => DOGE);
  assert.ok(r.cards.length === 1 && r.cards[0].includes(TXID) && r.act, JSON.stringify(r.cards));

  console.log("appwindow tip card: ok");
})().catch((e) => { console.error("FAILED:", e.message); process.exit(1); });
