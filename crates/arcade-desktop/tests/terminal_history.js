// What the Terminal's history keeps: no recovery words, no private keys, and none left from before.
//   node crates/arcade-desktop/tests/terminal_history.js
// Every phrase and key here is made up (words picked in list order, letters repeated); none is a wallet's.
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert"), crypto = require("crypto");
const read = (f) => fs.readFileSync(path.join(__dirname, "..", "dist", f), "utf8");
const cut = (s, from, to) => { const a = s.indexOf(from), b = s.indexOf(to, a); assert(a >= 0 && b > a, from); return s.slice(a, b + to.length); };
const js = read("terminal.js"), words = read("secretline.js");

const list = words.match(/new Set\(`([^`]+)`/)[1].replace(/\\\n/g, "").split(/\s+/);
assert.strictEqual(crypto.createHash("sha256").update(list.join("\n") + "\n").digest("hex"),
  "2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda", "the BIP39 English list, whole and in order");

// The Terminal's own rules, over a stand-in window.
const CMDS = [["wallet.send", "quote", ["to", "amount", "chain"]], ["tx.status", "", ["txid", "chain"]], ["status", "", []], ["a.post", "sign", ["text"]], ["group.say", "sign", ["id", "text"]],
  ["wallet.import", "secret", ["phrase"]], ["screening.set", "danger", ["key"]]].map(([method, confirm, ps]) => ({ method, confirm, schema: ps.map((name) => ({ name, secret: ["phrase", "key"].includes(name) })) }));
function term(saved) {
  const box = { saved: JSON.stringify(saved), localStorage: { getItem: () => box.saved, setItem: (_, v) => { box.saved = v; } } };
  vm.runInNewContext(words + "\n" + cut(js, '  const HIST = "arcade.term.hist"', "\n") + cut(js, "  const store = {", "\n") + cut(js, "  let hist = store.get", "\n")
    + "let CMDS = null, BY = new Map();\n" + cut(js, "  const BUILTINS = ", "\n") + cut(js, "  function tokenize(line) {", "\n  }\n") + cut(js, "  const SECRET_WORDS = ", "\n")
    + cut(js, "  function mayKeep(line) {", "\n  }\n") + cut(js, "  function cleanHist() {", "\n  }\n")
    + "function add(line) { const [name, ...rest] = tokenize(line);" + cut(js, "    const keep = () => {", "\n    };\n") + "keep(); }\n"
    + "this.add = add; this.clean = cleanHist; this.table = (l) => { CMDS = l; BY = new Map(l.map((c) => [c.method, c])); cleanHist(); };", box);
  box.hist = () => JSON.parse(box.saved);
  return box;
}
const some = (from, n, step = 37) => Array.from({ length: n }, (_, i) => list[(from + i * step) % 2048]);
const wif = "K" + "xY7z".repeat(12) + "abc", hex = "ab12".repeat(16);

const t = term([]); t.table(CMDS);
const p12 = some(5, 12), typo = p12.map((w, i) => (i % 4 === 1 ? w + "q" : w));
const never = {
  "12 words alone": p12.join(" "), "15": some(9, 15).join(" "), "18": some(70, 18).join(" "), "21": some(3, 21).join(" "), "24": some(100, 24).join(" "),
  "after a mistyped command": "walet.import " + p12.join(" "), "after a real command": "a.post " + p12.join(" "), "in quotes": `group.say abc "${p12.join(" ")}"`,
  "in capitals": p12.join(" ").toUpperCase(), "commas": p12.join(","), "numbered": p12.map((w, i) => `${i + 1}. ${w}`).join(" "),
  "three mistyped": typo.join(" "), "first four letters": p12.map((w) => w.slice(0, 4)).join(" "), "echo": "echo " + p12.join(" "),
  "half of them": p12.slice(0, 6).join(" "), "one word of a phrase pasted a line each": list[900], "phrase= still": "foo phrase=x", "a secret command": "wallet.import x",
  "a WIF key alone": wif, "a WIF key after a command": "tx.status " + wif, "an xprv": "xprv9" + "s21Zr".repeat(21), "0x key": "status 0x" + hex, "64 hex alone": hex, "64 hex after a mistyped command": "walet.import " + hex,
  "a field": "view fill #x hello",
};
for (const [what, line] of Object.entries(never)) { t.add(line); assert.deepStrictEqual(t.hist(), [], "kept: " + what); }

const keeps = ["wallet.send to=@frog amount=1.5PEP chain=pep", "status", "help wallet", "exit", "clear", "view explorer pep block 1000", "tx.status txid=" + hex + " chain=pep",
  "view browse " + hex + "i0", "wallet.send to=ltc1q" + "w5n9".repeat(9) + "zz amount=1LTC chain=ltc", "walet.send to=@frog amount=1.5PEP",
  "a.post \"Good morning everyone, the new release is out today and we would love to hear what you think about it before the weekend\"",
  "group.say abc \"I will be back at the house by seven, could you please bring the big ladder and two cans of paint with you\""];
for (const l of keeps) t.add(l);
assert.deepStrictEqual(t.hist(), keeps, "ordinary lines stay");

// A history saved before: cleaned when the window opens, and again once the commands are known.
const old = term(["status", p12.join(" "), "walet.import " + p12.join(" "), wif, "walet.import " + hex, "tx.status txid=" + hex, list[900]]);
old.clean();
assert.deepStrictEqual(old.hist(), ["status", "walet.import " + hex, "tx.status txid=" + hex, list[900]]);
old.table(CMDS);
assert.deepStrictEqual(old.hist(), ["status", "tx.status txid=" + hex]);
assert(/\n  cleanHist\(\);\n/.test(js) && /BY = new Map\(CMDS\.map[^\n]+\n    cleanHist\(\);/.test(js), "at both times");
// One secretLine, secretline.js's: another of that name in the Terminal would hide it, and phrases would be kept.
assert(!/(function|const|let|var)\s+secretLine\b/.test(js), "the Terminal has no secretLine of its own");

// The docked box is private while the line holds a phrase or a key, whatever it was typed after; not at ordinary words.
{
  const box = { CMDS };
  vm.runInNewContext(words + "\nconst BY = new Map(CMDS.map((c) => [c.method, c]));\n" + cut(js, "  const SECRET_WORDS = ", "\n") + cut(js, "  function takesSecret(l) {", "\n  }\n") + "this.takes = takesSecret;", box);
  for (const l of [p12.join(" "), "walet.import " + p12.join(" "), wif, "wallet.import ", "view fill #x hello"]) assert(box.takes(l), "private: " + l.slice(0, 12));
  for (const l of ["", "status", "view", "wallet.send to=@frog", list[900], "tx.status txid=" + hex]) assert(!box.takes(l), "not private: " + l);
}
console.log("terminal history: ok");
