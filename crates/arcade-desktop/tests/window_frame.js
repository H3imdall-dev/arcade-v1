// The window's frame: the tab keys in both layouts, the ARCADE ID window over the frame, and files and links dropped on it.
//   node crates/arcade-desktop/tests/window_frame.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const read = (f) => fs.readFileSync(path.join(__dirname, "..", "dist", f), "utf8");
const cut = (s, from, to) => { const a = s.indexOf(from), b = s.indexOf(to, a); assert(a >= 0 && b > a, from); return s.slice(a, b + to.length); };
const classes = (...on) => { const s = new Set(on); return { contains: (c) => s.has(c), add: (c) => s.add(c), remove: (c) => s.delete(c), toggle: (c, on = !s.has(c)) => (on ? s.add(c) : s.delete(c), on) }; };
const press = (over) => { const e = { key: "Tab", code: "Tab", ctrlKey: true, shiftKey: false, defaultPrevented: false, preventDefault() { e.defaultPrevented = true; }, ...over }; return e; };
// What each engine sends for Shift+Tab, by its key or only by its code.
const BACK = [{ shiftKey: true }, { shiftKey: true, key: "Unidentified" }];

// The browser layout: three tabs, the middle one in use.
{
  const tabs = [0, 1, 2].map((u) => ({ k: "start", u }));
  let used = null, key = null;
  const box = { R: { classList: classes("rs") }, st: { tabs, focus: tabs[1] }, w3tabs: () => [], refOfTab: (t) => t, same: (a, b) => a.u === b.u,
    useRef: (r) => { used = r.u; }, document: { addEventListener: (_, f) => { key = f; } } };
  vm.runInNewContext(cut(read("rs.js"), 'document.addEventListener("keydown"', "\n  });"), box);
  for (const b of BACK) { const e = press(b); used = null; key(e); assert(used === 0 && e.defaultPrevented, "the tab before: " + e.key); }
  key(press()); assert.strictEqual(used, 2, "the tab after");
  used = null; key(press({ ctrlKey: false, shiftKey: true })); assert.strictEqual(used, null, "Shift+Tab alone moves the focus, not the tab");
}
// The classic layout's Browser screen.
{
  let to = null;
  const box = { root: { classList: classes("on") }, document: { documentElement: { classList: classes() } }, tabs: [{}, {}, {}], act: 1, saveTab() {}, loadTab: (i) => { to = i; } };
  vm.runInNewContext(cut(read("browse.js"), "function keys(e) {", "\n  }") + "\n;this.keys = keys;", box);
  for (const b of BACK) { to = null; box.keys(press(b)); assert.strictEqual(to, 0, "the tab before: " + (b.key || "Tab")); }
  box.keys(press()); assert.strictEqual(to, 2, "the tab after");
}
// The ARCADE ID window marks the page while it is open, and the layout goes by that mark. In the browser layout it is
// put on the page itself (a window inside the wallet panel is cut off at the panel's edge in WebKitGTK); clicking
// ARCADE ID there opens it inside the panel, and a sign request always opens the window.
{
  const fn = (name, end = "\n}") => cut(read("app.js"), name, end);
  const code = [fn("const aidRs = ", ";\n"), fn("function aidInPane() {", "\n"), fn("function aidOpen(asWindow) {"), fn("function aidClose() {", "\n"),
    fn("const aidAsWindow = ", ";\n")].join("\n") + ";this.o = aidOpen; this.c = aidClose; this.w = aidAsWindow;";
  for (const [layout, asWindow, where, up] of [["classic", false, "wallet", true], ["rs", false, "panel", false], ["rs", true, "body", true]]) {
    const at = [];
    const el = (id) => ({ id, hidden: true, classList: classes(...(id === "wallet" && layout === "rs" ? ["rs-drawer"] : [])), append() {}, prepend: () => at.push(id), after: () => at.push("panel"), scrollIntoView() {} });
    const els = {}, $ = (id) => (els[id] ||= el(id)), root = { classList: classes(...(layout === "rs" ? ["rs"] : [])) };
    $("w-main").hidden = false;
    let told = 0;
    const box = { $, Event: class { constructor(type) { this.type = type; } }, document: { documentElement: root, dispatchEvent: (e) => { told += e.type === "arcade-id-window" ? 1 : 0; }, body: { append: () => at.push("body") }, querySelector: () => ({ after: () => at.push("panel") }) },
      aidSites() {}, aidCamStop() {}, aidScreenStop() {} };
    vm.runInNewContext(code, box);
    box.o(asWindow);
    assert.deepStrictEqual([at, !$("aid-modal").hidden, root.classList.contains("aid-up"), $("aid-home-h").hidden], [[where], true, up, true], layout + " " + asWindow);
    assert.strictEqual($("aid-modal").classList.contains("aid-inpane"), where === "panel");
    assert.strictEqual(told, where === "panel" ? 0 : 1, "an open menu is closed when the window opens");
    assert.strictEqual(box.w(), where === "panel", "a sign request takes it out of the panel");
    box.c(); assert($("aid-modal").hidden && !root.classList.contains("aid-up") && !$("aid-home-h").hidden);
  }
  assert(/html\.rs\.aid-up body > main \{ z-index: 60; \}/.test(read("rs.css")));
  assert(/aid-inpane"\) && typeof aidClose === "function"\) aidClose\(\)/.test(read("rs.js")), "closing the wallet panel closes ARCADE ID in it");
}
// A file or a link dropped beside a place that takes it opens nothing; such a place is left alone.
{
  const on = {};
  vm.runInNewContext(cut(read("app.js"), 'for (const ev of ["dragenter"', "\n});"), { window: { addEventListener: (t, f) => { on[t] = f; } } });
  const drop = (types, at, taken = false) => { const e = { defaultPrevented: taken, stopped: false, preventDefault() { e.stopped = true; }, dataTransfer: { types }, target: { closest: (q) => q.split(", ").includes(at) || null } }; for (const t of ["dragenter", "dragover", "drop"]) { e.stopped = false; on[t](e); } return e.stopped; };
  for (const types of [["Files"], ["text/uri-list", "text/html"]]) {
    assert(drop(types, "div")); assert(!drop(types, "input[type=file]")); assert(!drop(types, "div", true), "taken already");
  }
  assert(!drop(["text/plain", "text/uri-list"], "input"), "a link goes into the address box"); assert(drop(["Files"], "input"));
  assert(!drop(["application/x-arcade-tab"], "div") && !drop(["text/plain"], "div"));
}
// Inscribe's drop place: its own handler takes the files, or in WebKitGTK the input lying over it.
for (const [ua, own] of [["Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15", true],
  ["Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)", false], ["Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36 Edg/140.0.0.0", false],
  ["Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/140.0.0.0 Mobile Safari/537.36", false], ["Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0", false]]) {
  const box = { navigator: { userAgent: ua } };
  vm.runInNewContext(cut(read("inscribe.js"), "const INPUT_DROPS", "take(e.dataTransfer); } });") + ";this.own = INPUT_DROPS; this.place = dropPlace;", box);
  let got = 0, clicks = 0;
  const input = { click() { clicks++; } }, z = box.place(input, () => got++), e = { target: {}, currentTarget: { classList: classes() }, prevented: 0, preventDefault() { e.prevented++; } };
  z.ondragover(e); z.ondrop(e); z.onclick({ target: {} }); z.onclick({ target: input });
  assert.deepStrictEqual([box.own, got, e.prevented, clicks], [own, own ? 0 : 1, own ? 0 : 2, 1], ua);
}
// WebKit knows user-select only with its prefix.
for (const m of read("rs.css").matchAll(/([\w-]*)user-select: (\w+);( user-select: (\w+);)?/g)) assert(m[1] === "-webkit-" && m[2] === m[4], m[0]);
console.log("ok");
