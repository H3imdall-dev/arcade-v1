// Home's getting-started card, step 2: it names the coin the arcade says from the start, and a coin that came stays
// ticked while the new wallet's own records hold it. The app and the browser view show the same file (dist/app.js).
//   node crates/arcade-desktop/tests/start_card.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "..", "dist", "app.js"), "utf8");
const from = src.indexOf("const START = "), to = src.indexOf("// Restore a wallet from its words right on Home");
assert(from >= 0 && to > from);

const text = (e) => (typeof e === "string" ? e : e.kids.map(text).join(""));
const h = (tag, attrs, ...kids) => ({ tag, attrs: attrs || {}, kids: kids.flat().filter((k) => k != null && k !== false).map((k) => (k.tag ? k : String(k))) });
const els = { "h-start": {}, "h-steps": { replaceChildren(...li) { this.li = li; } } };
let answer;
const env = { api: async () => answer, $: (id) => els[id], h, HOME: { key: "peptest", name: "Pepecoin testnet" }, homeTicker: () => "PEPtest", num: String,
  coinNum: (v) => String(v / 1e8), ago: () => "just now", restoreBox: () => h("div", {}), refresh: () => {}, Date, JSON };
vm.runInNewContext(src.slice(from, to) + "\n;globalThis.draw = drawStart;", env);
const step2 = async (st) => {
  answer = st;
  await env.draw();
  const li = els["h-steps"].li[1], title = li.kids[1].kids[0];
  return { done: li.attrs.class === "done", title: text(title), all: els["h-steps"].li.map(text).join(" | ") };
};

(async () => {
  const chain = { key: "arctest", name: "ARCADE testnet", unit: "ARCADEtest" };
  const st = { wallet: true, chain, balance: 0, arrived: false, waiting_for_chain: false, claim: null, faucet: null };
  const claim = (status) => ({ tag: "zucchini", status, note: "" });
  let s = await step2({ wallet: false, chain });
  assert.deepStrictEqual([s.done, s.title], [false, "Waiting for 0.01 ARCADEtest"], "named before there is a wallet");
  assert(!s.all.includes("PEPtest") && s.all.includes("ARCADE testnet"));
  // Never came: it waits, whatever a faucet says it paid.
  for (const x of [st, { ...st, faucet: { status: "paid", txid: null, at: 1 } }]) {
    s = await step2(x);
    assert.deepStrictEqual([s.done, s.title], [false, "Waiting for 0.01 ARCADEtest"]);
  }
  s = await step2({ ...st, balance: 1e8, arrived: true });
  assert(s.done && s.all.includes("Here: 1 ARCADEtest"));
  // In use by the wallet's own records, and with a claim waiting for it: still ticked, and nothing says it never came.
  for (const c of [null, claim("funding")]) {
    s = await step2({ ...st, arrived: true, claim: c });
    assert.deepStrictEqual([s.done, s.title], [true, "0.01 ARCADEtest for your @handle"]);
    assert(s.all.includes("Received.") && !/waiting for the test coin|asked for by itself|Why:/i.test(s.all), s.all);
  }
  s = await step2({ ...st, arrived: true, waiting_for_chain: true });
  assert(s.done && !s.all.includes("The coin is asked for"), "after a restart, before the chain is reached again");
  s = await step2({ ...st, arrived: true, claim: claim("sent") });
  assert(s.done && s.all.includes("used to publish your @handle"));
  // ARCADE stalled: it says the coin and the claim wait, and names no other chain's coin.
  s = await step2({ ...st, stalled: true, claim: claim("funding") });
  assert(!s.done && s.title === "Waiting for 0.01 ARCADEtest" && s.all.includes("No new block of the ARCADE testnet chain") && s.all.includes("@zucchini: on hold until"), s.all);
  s = await step2({ ...st, stalled: true, arrived: true, claim: claim("sent") });
  assert(s.done && s.all.includes("on hold until") && !s.all.includes("No new block"), s.all);
  s = await step2({ ...st, claim: claim("funding") });
  assert(!s.all.includes("on hold"), "it moves again");
  // An older arcade that doesn't say `arrived`: as before.
  s = await step2({ ...st, arrived: undefined, claim: claim("funding") });
  assert(!s.done && s.all.includes("waiting for the test coin"));
  // Another coin named while nothing else changed: drawn again.
  s = await step2({ ...st, chain: { key: "peptest", name: "Pepecoin testnet", unit: "PEPtest" }, claim: claim("funding") });
  assert.strictEqual(s.title, "Waiting for 1 PEPtest");
  console.log("ok");
})().catch((e) => { console.error(e); process.exit(1); });
