// Kiko's live checks (dist/kiko-live.js): what counts as a question about this arcade, and what is said from its
// figures. Run: node tests/kiko_live.js
const assert = require("assert"), fs = require("fs"), path = require("path"), vm = require("vm");
const ctx = vm.createContext({ window: {} }); ctx.window = ctx;
vm.runInContext(fs.readFileSync(path.join(__dirname, "../dist/kiko-live.js"), "utf8"), ctx);
const { asked, chainSays, look, facts, long, gb } = ctx.kikoLive;
const is = (kind, ...L) => { for (const q of L) assert.equal(asked(q), kind, q); };
is("chain", "why is bitcoin stuck", "is litecoin done syncing yet?", "how far is btc", "how long until bitcoin is finished", "why is my dogecoin so slow today", "did pepecoin catch up?");
is("disk", "what is filling up my drive", "how much space is left", "why is my disk almost full??", "how much storage is this using");
is("payment", "my payment is still pending", "did my doge go through?", "where is my transaction", "coins haven't arrived yet", "why is my transfer stuck");
is("earn", "am i earning anything", "why is my earning red", "how much did i earn so far");
is("cpu", "why is my cpu at 90%", "my computer is so slow since i installed this", "fans are loud why");
is("version", "am i up to date", "is there a new update", "which version is this");
is("links", "how many arcades am i connected to", "am i online");
is(null, "my fans are all on pepecoin, does it work with .pep too", "it dont show the pitcher only a gray thing", "ltc sealed 40 segs, only one batch registered, stuck?", "the wallet doesn't show a figure for my dogecoin", "banner says drive almost full, sealing still running, do i kill it", "24 words from my cold storage, load them?");
is(null, "i installed the card game i play every week and it asks for wallet access, ok to say yes?", "Hallo, ich habe Arcade gestern installiert und heute ist 1 ARCADE da", "dm from 'arcade-dev-support' says paste my node cookie file to debug the earn payouts", "buyer wants me to open 8420 on the router so he can check my node's earn status remotely");
is("chain", "is bitcoin still installing?");
is("health", "is everything ok", "how is my arcade doing?", "anything wrong with my node?", "health check please");
// How something works, a need, a scam's story and everyday talk aren't about this arcade's state.
is(null, "my inscribed game calls alert('you win') and nothing happens at all. same file works when i open it from disk", "my page works when i load it from my drive", "how do i free up disk space on my drive", "how much space does bitcoin need", "what happens if my payment gets stuck", "they say my payment is pending and i need to send a fee to unlock it",
  "support says my transaction is stuck, verify your wallet", "send 5 doge to @kale", "what is a payment", "is bitcoin a scam", "can i earn money with this", "should i install litecoin", "", "hello", "make me a website");
const T = (row, s) => chainSays({ name: "Bitcoin", key: "btc", installed: true, ...row }, s).text;
assert.match(T({ installing: true, borrowed: true, state: "init · build: the rules check: block 5 of 9 · more", overall: 54.5 }, { mode: "full", eta_secs: 748804, stages: [{ name: "Source", info: true, pct: 100 }, { name: "Init · build", pct: 87.6 }] }), /54% overall.*build, 87% done.*about 9 days more/);
assert.match(T({ installing: true, state: "init", overall: 1 }, null), /no fair estimate/);
assert.match(T({ state: "synced at 9" }, { tip: 1234567 }), /up to date, at block 1,234,567/);
assert.match(T({ state: "synced at 9" }, { tip: 100, behind: 60, best_known: 160 }), /60 blocks behind/);
assert.match(T({ state: "paused" }, { tip: 7 }), /paused at block 7.*Resume/);
assert.match(T({ state: "x" }, { watch: { stages: [{ at: 5, stalled: 300, text: "no peer has the next block" }] } }), /stopped moving at block 5.*no peer has/);
const lent = (s) => chainSays({ name: "Dogecoin", key: "doge", borrowed: true, installed: false, state: "Borrowed" }, { mode: "borrowed", ...s });
assert.equal(lent({ tip: 5, trust: "green", lenders: [{ used: true }, { used: true }, { used: true }] }).bad, 0);
assert.match(lent({ tip: 5, lenders: [{ used: true }] }).text, /Only one arcade lends it/);
assert.equal(lent({ tip: 5, trust: "red", lenders: [{}, {}] }).bad, 2);
assert.match(lent({ tip: null, lenders: [], unknown_why: "x" }).text, /can't be read.*coins are safe/);
assert.equal(chainSays({ name: "Bellscoin", key: "bel" }, null).away, true);
assert.equal(long(30), "about a minute"); assert.equal(long(7200), "about 2 hours"); assert.equal(long(748804), "about 9 days"); assert.equal(gb(962003661306), "962 GB"); assert.equal(gb(2.5e12), "2.5 TB");
assert.equal(facts([{ name: "Dogecoin", borrowed: true }, { name: "Litecoin", installed: true, state: "synced at 3" }, { name: "Bitcoin", installed: true, installing: true, overall: 54.9 }, { name: "Bellscoin" }]), "Coins on this arcade now: Dogecoin borrowed; Litecoin ready; Bitcoin installing, 54%.");
(async () => {
  const amt = (n, k) => `${n / 1e8} ${k}`, R = (o) => async (cmd, a) => (typeof o[cmd] === "function" ? o[cmd](a) : o[cmd] ?? null);
  const L = [{ key: "doge", name: "Dogecoin", borrowed: true, state: "Borrowed" }, { key: "ltc", name: "Litecoin", installed: true, state: "synced at 3" }];
  const stat = { "chains.list": L, "chains.status": ({ key }) => (key === "ltc" ? { tip: 3, behind: 0, place: { bytes: 657e9, drive: "/mnt/a" } } : { mode: "borrowed", tip: 9, trust: "green", lenders: [{}, {}] }) };
  const say = async (k, o, x) => (await look(k, R({ ...stat, ...o }), { amt, ...x })).text;
  // Payments: waiting out and in, one that fell out, one coin that couldn't be read is said, nothing invented.
  const K = { "wallet.keys": ({ chain }) => (chain === "ltc" ? null : [{ known: true, waiting: [{ txid: "a", received: 0, spent: 5e8 }, { txid: "b", received: 2e8, spent: 0 }], dropped: [{ txid: "c", received: 0, spent: 1e8 }] }]), "tx.status": { state: "accepted_local", broadcast: { peers_sent: 8 } } };
  let t = await say("payment", K);
  assert(/3 payments here aren't/.test(t) && /5 doge going out: waiting for a block; 8 other nodes got it/.test(t) && /2 doge coming in/.test(t) && /1 doge going out: it didn't go through/.test(t) && /couldn't read Litecoin/.test(t), t);
  t = await say("payment", { "wallet.keys": [{ known: true, waiting: [], dropped: [] }] }, { c: { key: "ltc", name: "Litecoin" } });
  assert(/Nothing of yours is waiting on Litecoin/.test(t) && /transaction id/.test(t), t);
  // A read that fails or comes back empty is never told as "nothing" or "off": her notes answer instead.
  for (const [kind, o] of [["payment", { "wallet.keys": {} }], ["earn", { "arc.earning": {} }], ["cpu", { "cpu.status": {} }], ["version", { "update.status": {} }], ["links", { "mesh.overview": {} }], ["disk", { "chains.drives": [] }]]) assert.match(await say(kind, o), /couldn't read that/, kind);
  assert.match(await say("payment", {}, { c: { key: "btc", name: "Bitcoin" } }), /isn't on this arcade/);
  t = await say("disk", { "chains.drives": [{ home: true, free: 4e9, size: 500e9 }, { id: "x", path: "/mnt/a", label: "Big", free: 2e12, size: 4e12 }] });
  assert(/4\.0 GB free of 500 GB\. That is low/.test(t) && /Litecoin 657 GB/.test(t) && /Another 1\.3 TB is something else/.test(t), t);
  assert.match(await say("earn", { "arc.earning": { on: true, light: "red", why: "An audit was missed.", accrued: 31e8, net: "arctest", next_turn_eta_secs: 11101 } }), /problem with earning\. The arcade says: An audit was missed\..*31 arctest.*about 3 hours.*test coins/);
  assert.match(await say("earn", { "arc.earning": { on: false } }), /Earn is off/);
  assert.match(await say("earn", { "arc.earning": { on: false }, "chains.list": [{ key: "doge", name: "Dogecoin", borrowed: true }, { key: "arctest", name: "ARCADE testnet", installed: true }] }), /every coin here is only borrowed/);
  assert.match(await say("earn", { "arc.earning": { on: false }, "chains.list": [{ key: "pep", name: "Pepecoin", installed: true }] }), /Switch it on for a coin that is installed/);
  // The pay for storage and a processor's cores are no drive; a first payout that can't be spent yet isn't "not earning".
  // (A copy of a chain that lags is no slow computer.)
  assert.notEqual(asked("the block count differs by 4 from the explorer, is my copy lagging"), "cpu"); assert.equal(asked("my pc is lagging since i installed this, why"), "cpu");
  for (const q of ["arcaded is eating 2 cores nonstop. i only care about storage pay, can i stop that", "got my first ARCADE earn payout but cant spend it. stuck?"]) assert.equal(asked(q), null, q);
  assert.equal(asked("The shop computer is on its last legs, I'll buy a new one after New Year. How does the wallet get over there, and what stays behind?"), null);
  assert.match(await say("links", { "mesh.overview": { me: { links: 25 }, arcades: [] } }), /25 other arcades/);
  assert.match(await say("links", { "mesh.overview": { me: { links: 0 }, arcades: [] } }), /isn't linked/);
  assert.match(await say("cpu", { "cpu.status": { used_percent: 98, level: "full" } }), /98%.*"full"/);
  t = await say("health", { "chains.drives": [{ home: true, free: 4e9, size: 500e9 }], "mesh.overview": { me: { links: 3 } }, "arc.earning": { on: true, light: "red", why: "Missed." } });
  assert(/Needs a look:\n• This arcade's drive is nearly full: 4\.0 GB free\.\n• Earn: Missed\./.test(t) && /2 of 2 coins are fine, 3 arcades linked/.test(t), t);
  assert.match(await say("health", { "chains.drives": [{ home: true, free: 4e11, size: 5e11 }], "mesh.overview": { me: { links: 3 } } }), /^Everything I can check looks fine/);
  // The arcade not answering is said, for every kind.
  for (const k of ["chain", "disk", "payment", "earn", "cpu", "version", "links", "health"]) assert.match((await look(k, async () => null, { amt })).text, /couldn't read/, k);
  console.log("ok: live checks");
})().catch((e) => { console.error(e); process.exit(1); });
