// The window's frame: the tab keys in both layouts, and the ARCADE ID window over the frame.
//   node crates/arcade-desktop/tests/window_frame.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const read = (f) => fs.readFileSync(path.join(__dirname, "..", "dist", f), "utf8");
const cut = (s, from, to) => { const a = s.indexOf(from), b = s.indexOf(to, a); assert(a >= 0 && b > a, from); return s.slice(a, b + to.length); };
const classes = (...on) => { const s = new Set(on); return { contains: (c) => s.has(c), add: (c) => s.add(c), remove: (c) => s.delete(c) }; };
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
// The ARCADE ID window marks the page while it is open, and the layout goes by that mark.
{
  const els = {}, $ = (id) => (els[id] ||= { hidden: true, append() {} }), root = { classList: classes() };
  const box = { $, document: { documentElement: root }, aidSites() {}, aidCamStop() {}, aidScreenStop() {} };
  vm.runInNewContext(cut(read("app.js"), "function aidOpen() {", "\n}") + "\n" + cut(read("app.js"), "function aidClose() {", "\n") + ";this.o = aidOpen; this.c = aidClose;", box);
  box.o(); assert(!$("aid-modal").hidden && root.classList.contains("aid-up"));
  box.c(); assert($("aid-modal").hidden && !root.classList.contains("aid-up"));
  assert(/html\.rs\.aid-up body > main \{ z-index: 60; \}/.test(read("rs.css")));
}
// WebKit knows user-select only with its prefix.
for (const m of read("rs.css").matchAll(/([\w-]*)user-select: (\w+);( user-select: (\w+);)?/g)) assert(m[1] === "-webkit-" && m[2] === m[4], m[0]);
console.log("ok");
