// Talking to Kiko (dist/kiko-voice.js) and where her window stands (dist/kiko-window.js), on a made-up window.
//   node crates/arcade-desktop/tests/kiko_voice.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const dist = (f) => fs.readFileSync(path.join(__dirname, "..", "dist", f), "utf8");
const tick = (n = 5) => new Promise((r) => setTimeout(r, n));
class El {
  constructor(r = { left: 0, top: 0, width: 0, height: 0 }) { this.r = r; this.on = {}; this.style = {}; this.hidden = false; this.set = new Set(); this.classList = { add: (c) => this.set.add(c), remove: (c) => this.set.delete(c), toggle: (c, v) => (v ? this.set.add(c) : this.set.delete(c)) }; }
  addEventListener(n, f) { (this.on[n] ||= []).push(f); }
  fire(n, e = {}) { for (const f of this.on[n] || []) f({ button: 0, pointerId: 1, target: this, preventDefault() {}, ...e }); }
  getBoundingClientRect() { const px = (v, d) => (v && v !== "auto" ? parseFloat(v) : d); return { ...this.r, left: px(this.style.left, this.r.left), top: px(this.style.top, this.r.top) }; }
  focus() { this.focused = true; }
}
function world(extra = {}) {
  const store = {}, W = new El(), D = new El();
  const g = { console, setTimeout, clearTimeout, Math, JSON, Number, String, Object, navigator: { language: "en-US" }, CustomEvent: class { constructor(type) { this.type = type; } }, btoa: (s) => Buffer.from(s, "binary").toString("base64"),
    localStorage: { getItem: (k) => store[k] ?? null, setItem: (k, v) => { store[k] = v; }, removeItem: (k) => { delete store[k]; } }, document: { dispatchEvent: (e) => D.fire(e.type), addEventListener: (n, f) => D.addEventListener(n, f) }, innerWidth: 1000, innerHeight: 800, addEventListener: (n, f) => W.addEventListener(n, f), ...extra };
  g.window = g; const ctx = vm.createContext(g);
  vm.runInContext(dist("kiko-voice.js"), ctx); vm.runInContext(dist("kiko-window.js"), ctx);
  return { g, store, W };
}
(async () => {
  let { g, store, W } = world();
  const V = g.KikoVoice, T = V._;
  // Off until switched on, and nobody chosen for the person.
  assert.deepEqual({ ...V.conf() }, { on: false, by: "" });
  assert.deepEqual([...(await V.ways(async () => ({ set: false })))], []);
  assert.deepEqual([...(await V.ways(async () => ({ set: true })))], ["arcade"]);
  // A recording as a speech program reads it.
  const w = T.wav(Float32Array.from([0, 1, -1, 2]), 16000), d = new DataView(w.buffer);
  assert(Buffer.from(w.subarray(0, 4)).toString() === "RIFF" && d.getUint32(24, true) === 16000 && d.getUint32(40, true) === 8 && d.getInt16(46, true) === 32767 && d.getInt16(48, true) === -32768 && d.getInt16(50, true) === 32767);
  assert(!T.loud(new Float32Array(16000)) && T.loud(Float32Array.from({ length: 16000 }, (_, i) => Math.sin(i / 9) * 0.2)));
  // "to at kale" is a handle; "is at zero" isn't.
  assert.equal(T.tidy(" send 5 doge to at  kale\n"), "send 5 doge to @kale"); assert.equal(T.tidy("my balance is at zero"), "my balance is at zero");
  assert.equal(T.joined("hello ", "there"), "hello there"); assert.equal(T.joined("", "there"), "there"); assert.equal(T.joined("kept", ""), "kept");

  // --- a recording for the arcade's speech program
  let tracks = 0, live = 0, node = null, sent = [], shows = [], answer = async () => ({ text: "check my balance" });
  const audio = {
    navigator: { language: "en-US", mediaDevices: { getUserMedia: async () => { live++; return { getTracks: () => [{ stop: () => { live--; tracks++; } }] }; } } },
    AudioContext: class { constructor() { this.sampleRate = 16000; } createMediaStreamSource() { return { connect() {}, disconnect() {} }; } createScriptProcessor() { node = { connect() {}, disconnect() {} }; return node; } close() { return Promise.resolve(); } },
  };
  ({ g, store } = world(audio));
  const box = { value: "" }, speak = (v) => node.onaudioprocess({ inputBuffer: { getChannelData: () => Float32Array.from({ length: 4096 }, (_, i) => Math.sin(i / 9) * v) } });
  g.KikoVoice.save({ on: true, by: "arcade" });
  const mic = g.KikoVoice.mic({ box, api: async (m, a) => { sent.push([m, a]); return answer(); }, show: (s, t) => shows.push([s, t]) });
  await mic.start(); assert(mic.on() && live === 1 && !sent.length && /ready/.test(shows[0][1])); speak(0.3); speak(0.3); assert.deepEqual(shows.map((x) => x[0]), ["writing", "on"]); await mic.stop();
  assert(live === 0 && sent.length === 1 && sent[0][0] === "kiko.hear" && sent[0][1].lang === "en-US" && box.value === "check my balance" && !mic.on());
  assert.deepEqual(shows.map((x) => x[0]), ["writing", "on", "writing", "said"]);
  // Silence goes nowhere; a drop (her window closed) throws the recording away and turns the microphone off.
  sent = []; await mic.start(); speak(0); await mic.stop(); assert(!sent.length && shows.at(-1)[0] === "bad" && live === 0);
  await mic.start(); speak(0.3); mic.drop(); assert(!sent.length && live === 0 && shows.at(-1)[0] === "off" && !mic.on());
  // Dropped while it is written down: what comes back isn't put in the box.
  let give; answer = () => new Promise((r) => { give = r; }); box.value = "mine"; await mic.start(); speak(0.3); mic.stop(); await tick(); mic.drop(); give({ text: "late" }); await tick(); assert.equal(box.value, "mine"); assert(!mic.on());
  // Closed while the browser still asks for the microphone: it goes off as soon as it comes.
  let allow; g.navigator.mediaDevices.getUserMedia = () => new Promise((r) => { allow = r; }); const st = mic.start(); mic.drop(); live++; allow({ getTracks: () => [{ stop: () => { live--; } }] }); await st; assert(live === 0 && !mic.on());
  g.navigator.mediaDevices.getUserMedia = async () => { throw Object.assign(new Error("x"), { name: "NotAllowedError" }); }; await mic.start(); assert(/isn't allowed/.test(shows.at(-1)[1]) && !mic.on());

  // --- the browser's own: on this computer is said only to this computer
  let recs = [];
  class SR { constructor() { recs.push(this); this.processLocally = false; } start() { this.started = true; this.onstart(); } stop() { this.onend(); } abort() { this.aborted = true; } static async available() { return "available"; } }
  ({ g } = world({ SpeechRecognition: SR })); assert.deepEqual([...(await g.KikoVoice.ways(async () => { throw new Error("old"); }))], ["device", "online"]);
  const b2 = { value: "Hi." }, m2 = g.KikoVoice.mic({ box: b2, api: null, show: (s) => shows.push([s]) });
  g.KikoVoice.save({ on: true, by: "device" }); await m2.start(); assert(recs[0].started && recs[0].processLocally === true);
  recs[0].onresult({ results: [[{ transcript: "send it to at kale" }]] }); assert.equal(b2.value, "Hi. send it to @kale"); m2.stop(); assert(!m2.on() && shows.at(-1)[0] === "said");
  g.KikoVoice.save({ on: true, by: "online" }); await m2.start(); assert(recs[1].processLocally === false); m2.drop(); assert(recs[1].aborted); recs[1].onresult({ results: [[{ transcript: "late" }]] }); assert(!/late/.test(b2.value));

  // Whether this browser can is asked only when that way is used: where the question ended the page, it isn't offered again.
  let asks = 0, during; class SR2 extends SR { static async available() { asks++; during = store["arcade.kiko.voice.try"]; return "unavailable"; } }
  ({ g, store } = world({ SpeechRecognition: SR2 })); await g.KikoVoice.ways(async () => ({ set: false })); assert.equal(asks, 0);
  const m3 = g.KikoVoice.mic({ box: b2, api: null, show: (s, t) => shows.push([s, t]) }); g.KikoVoice.save({ on: true, by: "device" }); await m3.start();
  assert(asks === 1 && during === "1" && store["arcade.kiko.voice.try"] === undefined && /can't do it on this computer/.test(shows.at(-1)[1]));
  store["arcade.kiko.voice.try"] = "1"; assert.deepEqual([...(await g.KikoVoice.ways(async () => ({ set: false })))], ["online"]);

  // --- her window: dragged, kept on the screen, put away and back
  ({ g, store, W } = world());
  const make = () => { const panel = new El({ left: 564, top: 158, width: 420, height: 560 }), bar = new El(), btn = new El(); let closed = 0; const win = g.KikoWindow.attach({ panel, bar, btn, closed: () => closed++ }); return { panel, bar, btn, win, closed: () => closed }; };
  let k = make();
  assert(!k.panel.style.left);
  k.bar.fire("pointerdown", { clientX: 600, clientY: 170 }); k.bar.fire("pointermove", { clientX: 602, clientY: 171 }); assert(!k.panel.style.left, "a shaky click is no drag");
  k.bar.fire("pointermove", { clientX: 300, clientY: 100 }); assert.deepEqual([k.panel.style.left, k.panel.style.top], ["264px", "88px"]);
  k.bar.fire("pointermove", { clientX: -900, clientY: 5000 }); assert.deepEqual([k.panel.style.left, k.panel.style.top], ["8px", "232px"]); k.bar.fire("pointerup");
  k.bar.fire("pointermove", { clientX: 500, clientY: 300 }); assert.equal(k.panel.style.left, "8px");
  // From a button on the bar nothing is dragged.
  k.bar.fire("pointerdown", { clientX: 20, clientY: 240, target: { closest: () => ({}) } }); k.bar.fire("pointermove", { clientX: 400, clientY: 300 }); assert.equal(k.panel.style.left, "8px");
  k.bar.fire("keydown", { key: "ArrowRight" }); assert.equal(k.panel.style.left, "32px");
  // A smaller screen pulls it in.
  g.innerHeight = 600; W.fire("resize"); assert.equal(k.panel.style.top, "32px"); g.innerHeight = 800;
  k.win.minimize(); assert(k.panel.hidden && k.btn.set.has("tab") && k.btn.style.left === "32px" && k.closed() === 1);
  // Loaded again: still a tab; shown: at its place.
  k = make(); assert(k.btn.set.has("tab")); k.panel.hidden = false; k.win.shown(); assert(!k.btn.set.has("tab") && k.panel.style.left === "32px" && !k.btn.style.left);
  k.win.close(); assert(k.panel.hidden && !k.btn.set.has("tab"));
  k.panel.hidden = false; k.bar.fire("keydown", { key: "Home" }); assert(!k.panel.style.left && JSON.parse(store["arcade.kiko.window"]).x === null);
  store["arcade.kiko.window"] = '{"x":"no","tab":3}'; assert.deepEqual({ ...g.KikoWindow.load() }, { x: null, y: null, tab: false });
  console.log("talking and the window: ok");
})().catch((e) => { console.error(e); process.exit(1); });
