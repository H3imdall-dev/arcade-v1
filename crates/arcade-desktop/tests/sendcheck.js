// Before Send (dist/sendcheck.js): who a payment goes to. Run: node tests/sendcheck.js
const assert = require("assert"), fs = require("fs"), path = require("path"), vm = require("vm");
const file = path.join(__dirname, "../dist/sendcheck.js"), { scLookAlike, scNotes } = require(file);
const ME = "D7Yq1exampleOwnAddressAAAAAAAAAAA1", KALE = "DKaLe7hTq3mZp9XwB2nVfRc5sYgUeJ8dQz", FAKE = "DKaLyyyyyyyyyyyyyyyyyyyyyyyyyyJ8dQz".slice(0, 34);
const ALIKE = "DKaLe" + "x".repeat(23) + "eJ8dQz", OTHER = "DTotallyDifferentAddressForSomebody";
const lv = (x) => scNotes(x).map((n) => n.level), tx = (x) => scNotes(x).map((n) => n.text).join("\n");
// Look-alikes: the same start and end, not the same address. Real strangers, the address itself and short text aren't.
assert.equal(scLookAlike(ALIKE, [KALE]), KALE);
assert.equal(scLookAlike(KALE, [KALE]), "");
assert.equal(scLookAlike(OTHER, [KALE, ME]), "");
assert.equal(scLookAlike("ltc1qkale" + "q".repeat(27) + "x9k2", ["ltc1qkale" + "z".repeat(27) + "x9k2"]).slice(0, 9), "ltc1qkale");
assert.equal(scLookAlike("ltc1q" + "a".repeat(34), ["ltc1q" + "z".repeat(34)]), "", "the part every address shares doesn't count");
assert.equal(scLookAlike("@kale", ["@kale2"]), "");
{ // Random addresses never look alike.
  const A = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"; let s = 7;
  const next = () => (s = Math.imul(s ^ (s >>> 15), 2246822519) + 0x9e3779b9 >>> 0) >>> 7, r = () => "D" + Array.from({ length: 33 }, () => A[next() % 58]).join("");
  const L = Array.from({ length: 400 }, r); let hits = 0;
  for (const a of L) if (scLookAlike(a, L)) hits++;
  assert.equal(hits, 0);
}
const whole = { txids: ["a", "b"], whole: true }, them = (ids, w = true) => ({ txids: new Set(ids), whole: w });
assert.deepEqual(lv({ to: KALE, own: [ME], mine: whole, theirs: them(["b", "z"]) }), ["ok"]);
assert.deepEqual(lv({ to: KALE, own: [ME], mine: whole, theirs: them(["z"]) }), ["caution"]);
assert.match(tx({ to: KALE, own: [ME], mine: whole, theirs: them(["z"]) }), /first payment/);
// Cut-short histories: it doesn't claim more than it read. Nothing read: it says so.
assert.match(tx({ to: KALE, mine: { txids: ["a"], whole: false }, theirs: them(["z"], false) }), /in the newest ones it could read/);
assert.deepEqual(lv({ to: KALE }), ["grey"]);
assert.match(tx({ to: KALE, book: [{ name: "Kale", address: KALE }] }), /Kale in your address book/);
// The look-alike is red and comes first, and names the address it was taken for.
const red = scNotes({ to: ALIKE, own: [ME], mine: whole, theirs: them([]), paid: [KALE], balance: 100, amount: 95, fee: 1 });
assert.deepEqual(red.map((n) => n.level), ["red", "caution", "caution"]);
assert(red[0].text.includes(KALE) && /nearly everything/.test(red[2].text));
assert.match(tx({ to: ALIKE, book: [{ name: "Kale", address: KALE }] }), /looks like Kale's/);
// Nearly everything: from nine tenths up, not for your own address, not when the balance isn't known.
assert.deepEqual(lv({ to: KALE, paid: [KALE], balance: 100, amount: 80, fee: 1 }), ["ok"]);
assert.match(tx({ to: KALE, paid: [KALE], balance: 100, amount: 99, fee: 1 }), /everything this wallet has/);
assert.deepEqual(lv({ to: ME, own: [ME], balance: 100, amount: 99, fee: 1 }), ["grey"]);
assert.deepEqual(lv({ to: KALE, paid: [KALE], balance: null, amount: 99, fee: 1 }), ["ok"]);

// The box itself: Send waits for the look, never longer than its limit, and an old look never shows on a new review.
(async () => {
  const el = () => ({ hidden: true, disabled: false, kids: [], replaceChildren(...k) { this.kids = k; } }), E = { "w-confirm-checks": el(), "w-sendnow": el() };
  let api, waits = [];
  const g = { $: (id) => E[id], h: (t, a, ...k) => ({ t, a, text: k.join("") }), coins: (n) => `${n} DOGE`, setTimeout: (f, ms) => waits.push([f, ms]), Promise, Map, Set, api: (...a) => api(...a), console };
  vm.createContext(g); vm.runInContext(fs.readFileSync(file, "utf8"), g);
  const text = () => E["w-confirm-checks"].kids.map((k) => k.text).join("\n"), tick = () => new Promise((r) => setImmediate(r)), w = { address: ME, own: true, kinds: [{ address: ME }] };
  const chain = (hist, tx) => async (cmd, a) => cmd === "a.contacts" ? { contacts: [] } : cmd === "explorer.address" ? hist[a.address] || Promise.reject(new Error("no")) : tx[a.txid];
  const H = (rows) => ({ history: rows, tx_count: rows.length });
  api = chain({ [ME]: H([{ txid: "t1", sent: 5, height: 3 }, { txid: "t0", sent: 0, received: 9, height: 1 }]), [ALIKE]: H([]) }, { t1: { outputs: [{ address: KALE }, { address: ME }] } });
  await g.beforeSend({ key: "doge" }, w, { to: ALIKE, amount: 95, fee: 1, balance: 100 });
  assert(/Stop and compare/.test(text()) && text().includes(KALE) && /4 DOGE stays/.test(text()) && !E["w-sendnow"].disabled, text());
  // A lender that doesn't answer: Send comes back at the limit with a plain "couldn't tell", and the late answer still shows.
  let answer; const slow = new Promise((r) => { answer = r; });
  api = async (cmd) => (cmd === "a.contacts" ? { contacts: [] } : slow.then(() => H([])));
  waits = []; const p = g.beforeSend({ key: "doge" }, w, { to: KALE, amount: 1, fee: 1, balance: 100 });
  await tick(); assert(E["w-sendnow"].disabled && /Checking/.test(text())); assert(waits.at(-1)[1] <= 5000);
  waits.at(-1)[0](); await p; assert(!E["w-sendnow"].disabled && /couldn't tell/.test(text()));
  answer(); for (let i = 0; i < 9; i++) await tick(); assert.match(text(), /first payment/);
  // Two reviews at once: only the newest one's look shows. Several receivers: nothing old stays.
  let first; const hold = new Promise((r) => { first = r; });
  api = async (cmd, a) => (cmd === "a.contacts" ? { contacts: [] } : a.address === KALE ? hold.then(() => H([])) : H([]));
  g.beforeSend({ key: "doge" }, w, { to: KALE }); const q = g.beforeSend({ key: "doge" }, w, { to: ME }); await q; first(); for (let i = 0; i < 9; i++) await tick();
  assert.match(text(), /your own wallet/);
  await g.beforeSend({ key: "doge" }, w, { to: "" }); assert(E["w-confirm-checks"].hidden && !E["w-sendnow"].disabled);
  console.log("ok: before Send");
})().catch((e) => { console.error(e); process.exit(1); });
