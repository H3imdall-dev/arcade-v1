// The second look at an answer a model wrote (dist/kiko-check.js): what it finds, and what it leaves alone.
//   node crates/arcade-desktop/tests/kiko_check.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const g = {}; g.window = g;
vm.runInNewContext(fs.readFileSync(path.join(__dirname, "../dist/kiko-check.js"), "utf8"), g);
const { look, noCommand, offTopic, notes } = g.KikoCheck;
const src = fs.readFileSync(path.join(__dirname, "../../arcaded/src/commands.rs"), "utf8");
const names = new Set([...src.matchAll(/^\s*"([a-z0-9_]+(?:\.[a-z0-9_]+)*)" (?:Public|Read|Message|Post|Tip|Wallet|Admin|Local)/gm)].map((m) => m[1]));
assert(names.size > 500);

// Commands that don't exist, and what only looks like one.
assert.deepEqual([...noCommand("how do i empty it", "Run wallet.sweep_all chain=doge.", names)], ["wallet.sweep_all"]);
for (const a of ["There is no wallet.sweep_all here.", "Run wallet.send chain=doge.", "Save it as a.png or wallet.json.", "Open wallet.doge in the browser.", "Call arcade.market.book() on your page.", "See https://x.org/tx.foo for more.", "Read tx.status, then tx.resend."])
  assert.deepEqual([...noCommand("how", a, names)], [], a);
assert.deepEqual([...noCommand("what does tx.magic do", "I don't know tx.magic. tx.magic isn't in the help.", names)], []);
assert.deepEqual([...noCommand("how", "Run wallet.sweep_all.", null)], [], "the list isn't there: nothing is claimed");

// Words about something else: for a question about code only.
const Q = "my indexer saw the doge height go backwards after a restart, how do i handle a rewind in my database";
const OFF = "To the shop: open Apps and press Install. You get it for free.";
assert(offTopic(Q, OFF) && !offTopic(Q, "The height goes back when a rewind happens: undo those blocks in your database first."));
assert(!offTopic("how long", OFF), "too short to tell");
assert.equal(look(Q, OFF, names, true).again.length, 1); assert.equal(look(Q, OFF, names, false).again.length, 0);

// Facts that cost coins when they're left out: added when missing, not when the answer says them, and not to other talk.
const one = (q, a, rx) => { const n = notes(q, a); assert.equal(n.length, 1, q); assert.match(n[0], rx); };
one("can i re-run last quarter's file, client_ref is the invoice id", "Yes, a client_ref never pays twice.", /5,000 receipts/);
one("my agent has an api key with just wallet permission, it cant spend, right?", "Right, it can't send coins.", /pays fees/);
one("i want a fresh receive address for every order, getnewaddress?", "There's no getnewaddress command here. Use multisig.address.", /no command that gives a new address/);
one("a site shows an arcadelink:// code to log in", "Read what it says before you sign.", /12 words/);
one("tx.coins total leaves out a coin", "It's under held_back. Unfreeze it with wallet.freeze and spend it.", /gives the inscription away/);
one("which coins can my script use", "Take them from listunspent and build the transaction.", /tx\.coins/);
one("which permission does the api key need for token.send", "Most likely tip. Test it with a tiny amount first.", /No API key can call/);
one("which permission does the api key need for token.send", "I'm not sure, it looks like a local-only command. If a key gets 403, that's your answer.", /No API key can call/);
one("can my dashboard read balances with the .cookie file", "Yes, point it at the file.", /every command of this arcade/);
one("wrong mime type for my wasm file", "Inscribe it again as application/wasm.", /octet-stream/);
for (const [q, a] of [["does client_ref stop a double send?", "Yes: the same client_ref gives the first answer back."], ["can i re-run an old file by client_ref", "Only the last 5000 receipts are kept."],
  ["which key do i need to read my wallet", "One with read."], ["how do i start a wasm game", "Inscribe, Website or app."], ["a coin is held_back", "It may carry an inscription, so it's left out."],
  ["which api key for wallet.send", "None: no API key can call it, only this computer's own socket."], ["token.send sent too little", "units are base units."],
  ["how do i pay", "Wallet, Send."], ["how does an octopus tie knots", "With its arms."]]) assert.deepEqual([...notes(q, a)], [], q);
assert(notes("api key with wallet permission can't spend? it re-runs old client_ref lists and reads listunspent", "Fine: listunspent works.").length <= 2, "two at most");
console.log("ok: the second look at Kiko's answers");
