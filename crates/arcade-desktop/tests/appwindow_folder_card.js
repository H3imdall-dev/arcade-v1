// The folder card an app window shows (dist/appwindow.js, arcade.folder.ask): a click or key that was meant for the app
// picks no folder, and a folder programs are built in is shown with a red line.
// Runs the real appwindow.js in a vm with a stub page and a stub api.
//   node crates/arcade-desktop/tests/appwindow_folder_card.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "..", "dist", "appwindow.js"), "utf8");
const settle = () => new Promise((r) => setTimeout(r, 0));

(async () => {
  const calls = [], replies = [], handlers = {};
  let clock = 5000, box = null;
  const mkEl = (tag) => ({ tag, children: [], style: {}, textContent: "", className: "", on: {},
    append(...c) { this.children.push(...c); }, replaceChildren(...c) { this.children = c; }, remove() { this.removed = true; }, focus() {}, setAttribute() {}, removeAttribute() {},
    addEventListener(k, f) { this.on[k] = f; } });
  const all = (e) => [e, ...(e.children || []).flatMap(all)];
  const find = (text) => all(box).find((e) => (e.textContent || "").includes(text));
  const open = async (dir) => { all(box).find((e) => e.onclick && e.textContent.endsWith(dir)).onclick(); await settle(); };
  const frameWin = { postMessage: (b) => { if (b && b.seq !== undefined) replies.push(b); } };
  const app = mkEl("iframe"); app.contentWindow = frameWin;
  const document = { title: "", hidden: false, head: mkEl("head"), getElementById: (i) => (i === "app" ? app : mkEl("div")), createElement: mkEl,
    body: { append(ov) { if (ov.className === "ov") { box = ov.children[0]; box.ov = ov; } } }, addEventListener() {} };
  const at = (p, dirs, code) => ({ path: p, name: p.split("/").pop(), is_root: p === "/home/me", code, crumbs: [{ name: "me", path: "/home/me" }], dirs, roots: [{ name: "me", path: "/home/me" }] });
  const api = async (cmd, body) => {
    calls.push([cmd, body]);
    if (cmd === "folder.browse") return !body.path || body.path === "/home/me" ? at("/home/me", ["repo", "notes"], false) : at(body.path, [], body.path.endsWith("/repo"));
    if (cmd === "apps.folder_set") return { granted: true, name: "notes" };
    if (cmd === "chains.list") return { chains: [] };
    return {};
  };
  const any = () => new Proxy(function () {}, { get: (t, k) => (k === "then" ? undefined : any()), apply: () => any() });
  const window = new Proxy({ addEventListener: (k, f) => { handlers[k] = f; }, open() {} }, { get: (t, k) => (k in t ? t[k] : any()), set: (t, k, v) => ((t[k] = v), true) });
  const ctx = { window, document, api, IN_BROWSER: false, homeCoins: (v) => v, URLSearchParams, URL, console, performance: { now: () => clock }, setTimeout: (f, ms) => { const h = setTimeout(f, ms); if (ms >= 500) h.unref(); return h; }, clearTimeout, TextEncoder, setInterval: () => 0, Date, Promise, Math, Number, String, JSON, Object, Array, Error,
    toast() {}, location: { search: "?id=x&title=SomeApp&frame=" + encodeURIComponent("http://127.0.0.1:8421/app/arctest/" + "cd".repeat(32)), origin: "http://127.0.0.1:8421" } };
  vm.createContext(ctx); vm.runInContext(src, ctx);
  const asked = handlers.message({ source: frameWin, data: { arcade: "folder", seq: 1, op: "ask", why: "to keep notes" } });
  await settle();
  const yes = find("Use this folder"), red = find("Programs are built");
  assert.ok(yes && red, "the card is up");
  await open("repo");
  assert.strictEqual(red.hidden, false, "a repository is marked");
  yes.onclick();
  assert.ok(!box.ov.removed, "a click in the first second picks nothing");
  clock += 999; yes.onclick();
  assert.ok(!box.ov.removed, "and starts the second again");
  clock += 500; box.on.keydown({ repeat: false, target: box });
  clock += 501; yes.onclick();
  assert.ok(!box.ov.removed, "so does a key");
  await open("me");
  await open("notes");
  assert.strictEqual(red.hidden, true, "a plain folder isn't");
  clock += 1001; yes.onclick();
  assert.ok(box.ov.removed, "after a quiet second it is an answer");
  await asked; await settle();
  assert.strictEqual(JSON.stringify(calls.find((c) => c[0] === "apps.folder_set")[1]), JSON.stringify({ id: "x", path: "/home/me/notes" }));
  console.log("folder card: ok");
})().catch((e) => { console.error(e); process.exit(1); });
