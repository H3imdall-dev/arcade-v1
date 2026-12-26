// The cards an app window draws (dist/appwindow.js): one at a time whoever asks, each with its own quiet second; an
// inscription's content on its card; a claim sent with what its card showed; the frame held to the app's own page.
// Runs the real appwindow.js in a vm with a stub page and a stub api.
//   node crates/arcade-desktop/tests/appwindow_cards.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "..", "dist", "appwindow.js"), "utf8");
const FRAME = "http://127.0.0.1:8421/app/arctest/" + "cd".repeat(32);
const tick = async () => { for (let i = 0; i < 20; i++) await new Promise((r) => setImmediate(r)); };

function open(answers, { inBrowser = false, origin = "http://127.0.0.1:8421" } = {}) {
  const calls = [], replies = [], shown = [], handlers = {}, every = [];
  const w = { calls, replies, shown, clock: 5000 };
  const mkEl = (tag) => ({ tag, children: [], style: {}, textContent: "", className: "",
    append(...c) { this.children.push(...c); }, remove() { const i = shown.indexOf(this); if (i >= 0) shown.splice(i, 1); }, focus() {}, setAttribute() {}, removeAttribute() {}, addEventListener() {} });
  const text = (e) => (typeof e === "string" ? e : [e.textContent, ...e.children.map(text)].filter(Boolean).join(" | "));
  const frameWin = { postMessage: (b) => { if (b && b.seq !== undefined && !b.heard) replies.push(b); } };
  const app = mkEl("iframe"); app.contentWindow = frameWin;
  const head = mkEl("head");
  const document = { title: "", hidden: false, head, getElementById: (i) => (i === "app" ? app : mkEl("div")), createElement: mkEl,
    body: { append(ov) { if (ov.className === "ov") shown.push(ov); } }, addEventListener() {} };
  const api = async (cmd, body) => {
    calls.push([cmd, body]);
    if (answers[cmd]) return answers[cmd](body);
    if (cmd === "apps.perms") return { wallet: true };
    if (cmd === "chains.list") return { chains: [{ key: "arctest", home: true }] };
    if (cmd === "wallet.requests") return [];
    return {};
  };
  const any = () => new Proxy(function () {}, { get: (t, k) => (k === "then" ? undefined : any()), apply: () => any() });
  const window = new Proxy({ addEventListener: (k, f) => { handlers[k] = f; }, open() {} }, { get: (t, k) => (k in t ? t[k] : any()), set: (t, k, v) => ((t[k] = v), true) });
  const ctx = { window, document, api, IN_BROWSER: inBrowser, homeCoins: (v) => v + " coins", URLSearchParams, URL, console, performance: { now: () => w.clock }, setTimeout: (f, ms) => { const h = setTimeout(f, ms); h.unref(); return h; }, clearTimeout,
    TextEncoder, TextDecoder, Uint8Array, ArrayBuffer, atob, setInterval: (f) => { every.push(f); return 0; }, location: { search: "?id=x&title=SomeApp&frame=" + encodeURIComponent(origin + FRAME.slice(21)), origin } };
  vm.createContext(ctx); vm.runInContext(src, ctx);
  let seq = 0;
  w.ask = (m) => handlers.message({ source: frameWin, data: { seq: ++seq, ...m } });
  w.poll = () => every[every.length - 1]();
  w.box = () => shown[shown.length - 1].children[0];
  w.words = () => text(w.box());
  w.press = (i) => { const row = w.box().children[w.box().children.length - 1]; row.children[i].onclick(); };
  w.head = head; w.app = app;
  return w;
}
const find = (w, cmd) => w.calls.filter((c) => c[0] === cmd);

(async () => {
  // 1. A send this page filed and a card the app opens: never both on the page.
  const send = () => ({ kind: "coins", what: "5 coins", to: "Addr", outputs: [], fee: 1, units: 5 });
  let w = open({ "wallet.requests": () => [{ id: "r1" }], "wallet.preview": send, "wallet.approve": () => ({ status: "sent" }) });
  w.poll(); await tick();
  assert.ok(/Approve this send/.test(w.words()), w.words());
  w.ask({ arcade: "mine", op: "stop" }); await tick();
  assert.strictEqual(w.shown.length, 1, "the app's card waits");
  assert.ok(/Approve this send/.test(w.words()), "the send card stays the one shown");
  w.clock += 5000;
  w.press(0); await tick();
  assert.ok(/stop mining/.test(w.words()) && w.shown.length === 1, "answered, then the app's card");
  w.press(1); await tick();
  assert.strictEqual(w.shown.length, 1, "its quiet second starts when it is drawn, not while it waited");
  w.clock += 1001; w.press(1); await tick();
  assert.strictEqual(w.shown.length, 0);
  assert.ok(find(w, "mine.stop").length === 1 && !find(w, "wallet.approve").length);

  // 2. The other way round: the send waits for the app's card.
  w = open({ "wallet.requests": () => [{ id: "r1" }], "wallet.preview": send });
  w.ask({ arcade: "mine", op: "stop" }); await tick();
  w.poll(); await tick();
  assert.ok(w.shown.length === 1 && /stop mining/.test(w.words()));
  w.press(0); await tick();
  assert.strictEqual(w.shown.length, 0);
  w.poll(); await tick();
  assert.ok(/Approve this send/.test(w.words()));
  w.press(1); await tick();
  assert.strictEqual(w.shown.length, 1, "a click right after the card appears approves nothing");

  // 3. An inscription's card shows its content, and the arcade is told an app asks.
  const est = { "inscribe.estimate": () => ({ fee: 1, locked: 1 }), "ord.inscribe_estimate": () => ({ unit: "DOGE", chain: "Dogecoin", format: "doginals", transactions: 2, fee: 1, postage: 1, max_file_bytes: 400000 }) };
  for (const [ask, cmd] of [[{}, "inscribe"], [{ format: "ord", chain: "doge" }, "ord.inscribe"]]) {
    w = open(est);
    w.ask({ arcade: "inscribe", data: "my score‮ 12", ...ask }); await tick();
    assert.ok(w.words().includes("my score� 12"), w.words());
    w.clock += 1001; w.press(1); await tick();
    assert.strictEqual(find(w, cmd)[0][1].by_app, true);
    w = open(est);
    w.ask({ arcade: "inscribe", encoding: "base64", data: Buffer.from('{"a":"é"}').toString("base64"), ...ask }); await tick();
    assert.ok(w.words().includes('{"a":"é"}'), "text sent as base64 is shown as text: " + w.words());
    w = open(est);
    w.ask({ arcade: "inscribe", encoding: "base64", data: Buffer.from([1, 0, 255]).toString("base64"), ...ask }); await tick();
    assert.ok(/can't be shown/.test(w.words()), w.words());
  }
  w = open(est);
  w.ask({ arcade: "inscribe", data: "one\r\ntwo" }); await tick();
  assert.ok(w.words().includes("one\ntwo"), "a line's end is no odd character");
  // Refused by the arcade's quote: no card, nothing written.
  w = open({ "inscribe.estimate": (b) => { assert.strictEqual(b.by_app, true); throw new Error("make it in the arcade's own Inscribe screen"); } });
  w.ask({ arcade: "inscribe", data: "{}" }); await tick();
  assert.ok(!w.shown.length && !find(w, "inscribe").length && w.replies[0].ok === false);

  // 4. A claim goes out with the pool and the cost its card showed.
  const quote = { pool: "ab".repeat(32), lot: 3, piece: "a piece", price: 500, fee: 30, fee_text: "0.0000003", pool_pays: false, seller: "S" };
  w = open({ "prize.claim": (b) => (b.send ? { txid: "t", piece: "a piece" } : quote) });
  w.ask({ arcade: "claim", secret: "s", price: 1, max_fee: 1e9 }); await tick();
  w.clock += 1001; w.press(1); await tick();
  const sent = find(w, "prize.claim")[1][1];
  assert.deepStrictEqual([sent.pool, sent.lot, sent.price, sent.max_fee, sent.pool_pays, sent.send], [quote.pool, 3, 500, 30, false, true]);

  // 5. The frame may hold this app's page only, said before the page is loaded.
  assert.strictEqual(w.head.children[0].content, "frame-src " + FRAME);
  assert.ok(w.app.src.startsWith(FRAME + "?pass="));
  assert.ok(src.indexOf("document.head.append(only)") < src.indexOf("el.src = frame"));

  // (A rule can't name an IPv6 address: there, this arcade's own pages.)
  w = open({}, { inBrowser: true, origin: "http://[::1]:8421" });
  assert.strictEqual(w.head.children[0].content, "frame-src 'self'");

  console.log("appwindow cards: ok");
})().catch((e) => { console.error("FAILED:", e.stack); process.exit(1); });
