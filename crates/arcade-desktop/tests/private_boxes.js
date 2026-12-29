// Open pages are put away for a private box: at once, and one that saves is closed first, hidden, its last save heard.
//   node crates/arcade-desktop/tests/private_boxes.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "..", "dist", "common.js"), "utf8");
const from = src.indexOf("const PRIVATE_SEL = "), to = src.indexOf("\n}, true);", src.indexOf('for (const k of ["keydown"', from));
assert(from >= 0 && to > from);

function page() {
  const on = {}, timers = [], place = [];
  let clock = 0;
  const el = (over) => ({ listeners: {}, style: { set: {}, setProperty(k, v) { this.set[k] = v; }, removeProperty(k) { delete this.set[k]; } },
    get isConnected() { return place.includes(this); },
    before(n) { place.splice(place.indexOf(this), 0, n); }, remove() { const i = place.indexOf(this); if (i >= 0) place.splice(i, 1); },
    replaceWith(n) { place.splice(place.indexOf(this), 1, n); }, blur() { this.blurred = true; },
    addEventListener(t, f) { (this.listeners[t] ||= []).push(f); }, dispatchEvent(e) { for (const f of this.listeners[e.type] || []) f(e); }, ...over });
  const frame = (url, replace) => { const w = { location: { replace } }; const f = el({ frame: true, getAttribute: () => url, contentWindow: w }); place.push(f); return f; };
  const box = el({ private: true, closest: () => box });
  const document = { activeElement: null, documentElement: { nodeType: 0 }, createElement: () => el({}),
    querySelectorAll: () => place.filter((e) => e.frame), querySelector: () => place.find((e) => e.frame) || null };
  const env = { document, Event: class { constructor(type) { this.type = type; } }, clearTimeout: (id) => { if (timers[id]) timers[id].f = null; },
    setTimeout: (f, ms) => timers.push({ f, at: clock + ms }) - 1, MutationObserver: class { observe() {} }, IntersectionObserver: class { constructor(f) { env.see = f; } observe() {} unobserve() {} },
    window: { addEventListener: (t, f) => { (on[t] ||= []).push(f); } } };
  vm.runInNewContext(src.slice(from, to + 10), env);
  const fire = (t, e) => { e = { type: t, stopped: false, preventDefault() { e.stopped = true; }, stopImmediatePropagation() { e.stopped = true; }, ...e }; for (const f of on[t] || []) f(e); return e.stopped; };
  const pass = (ms) => { clock += ms; for (const t of timers) if (t.f && t.at <= clock) { const f = t.f; t.f = null; f(); } };
  return { place, frame, box, document, fire, pass, see: (e, isIntersecting) => env.see([{ target: e, isIntersecting }]) };
}
const use = (p) => { p.document.activeElement = p.box; p.fire("focusin", { target: p.box }); };

// One that saves nothing goes at once.
{
  const p = page(), f = p.frame("http://x/content/1", () => assert(false, "not closed first"));
  use(p);
  assert(!p.place.includes(f) && p.place.length === 1);
  assert(!p.fire("keydown", { target: p.box }), "the box is free");
}
// One that saves: hidden and without input at once, a blank page in its place, only its saves heard; then it is gone.
for (const loads of [true, false]) {
  let blank = 0, away = 0;
  const p = page(), f = p.frame("http://x/site/a?saves=k", (to) => { assert.strictEqual(to, "about:blank"); blank++; });
  f.addEventListener("frame:away", () => away++);
  use(p);
  assert(f.hidden && f.inert && f.blurred && f.style.set.display === "none" && p.place.includes(f));
  use(p);
  assert.deepStrictEqual([blank, away, p.place.length], [1, 1, 2], "closed once, its note beside it");
  for (const k of ["keydown", "beforeinput", "paste"]) assert(p.fire(k, { target: p.box }), k + " waits while it closes");
  assert(!p.fire("message", { source: f.contentWindow, data: { arcade: "saves" } }), "its last save is heard");
  assert(p.fire("message", { source: f.contentWindow, data: { arcade: "propose" } }), "it asks for nothing any more");
  assert(!p.fire("message", { source: {}, data: { arcade: "propose" } }), "other windows are");
  if (loads) { f.dispatchEvent({ type: "load" }); p.pass(80); } else { p.pass(399); assert(p.place.includes(f)); p.pass(1); }
  assert(!p.place.includes(f) && p.place.length === 1, "gone");
  assert(!p.fire("keydown", { target: p.box }), "the box is free");
  // It comes back where it was, in sight, once the box isn't in use.
  p.see(p.place[0], true);
  p.document.activeElement = null;
  p.fire("focusout", {});
  p.pass(700);
  assert(p.place.length === 1 && p.place[0] === f && !f.hidden && !f.inert && !("display" in f.style.set), "back");
}
// Its place went to something else while it closed: it doesn't come back.
{
  const p = page(), f = p.frame("http://x/site/a?saves=k", () => {});
  use(p);
  p.place.length = 0;
  p.pass(400); p.document.activeElement = null; p.fire("focusout", {}); p.pass(700);
  assert.strictEqual(p.place.length, 0);
}
console.log("ok");
