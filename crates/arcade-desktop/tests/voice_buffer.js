// The voice buffer of calls (dist/media-worklet.js, arcade-play) on made-up connections: pieces late, lost, out of
// order and in bursts. Runs the real worklet in a vm with a stub audio clock.
//   node crates/arcade-desktop/tests/voice_buffer.js [another media-worklet.js to compare with]
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const RATE = 48000, FRAME = 960, SECS = 40;
function load(file) {
  const made = {}, ctx = { sampleRate: RATE, currentFrame: 0, console, Math, Float32Array, Infinity, registerProcessor: (n, c) => { made[n] = c; },
    AudioWorkletProcessor: class { constructor() { this.port = {}; } } };
  vm.createContext(ctx); vm.runInContext(fs.readFileSync(file, "utf8"), ctx); vm.runInContext("this.setNow = (n) => { currentFrame = n; }; this.F32 = Float32Array;", ctx);
  return { ctx, node: new made["arcade-play"]() };
}
// A voice: a 140 Hz buzz with a slow swell, never silent, so a hole is a hole. Its samples also say when they were spoken.
const voice = (n) => { const t = n / RATE; let v = 0; for (let k = 1; k < 6; k++) v += Math.sin(2 * Math.PI * 140 * k * t + k) / k; return 0.2 * v * (0.8 + 0.2 * Math.sin(2 * Math.PI * 3 * t)); };
function rng(seed) { return () => { seed = (seed * 1664525 + 1013904223) >>> 0; return seed / 4294967296; }; }
const NETS = {
  "steady": () => 20,
  "home wifi (0-40 ms)": (i, r) => 20 + r() * 40,
  "busy wifi (0-80 ms, 3% lost)": (i, r) => (r() < 0.03 ? null : 20 + r() * 80),
  "mobile (0-120 ms, 5% lost)": (i, r) => (r() < 0.05 ? null : 40 + r() * r() * 120),
  "bursts (100 ms stall every 2 s)": (i, r) => { const at = (i * 20) % 2000; return 20 + r() * 10 + (at < 100 ? 100 - at : 0); },
};
function play(file, net, newWire) {
  const { ctx, node } = load(file), r = rng(7), q = [];
  for (let i = 0; i < SECS * 50; i++) {
    const d = net(i, r); if (d === null) continue;
    const pcm = new ctx.F32(FRAME); for (let j = 0; j < FRAME; j++) pcm[j] = voice(i * FRAME + j);
    q.push({ at: (i * 20 + 20 + d) * RATE / 1000, i, pcm });
  }
  q.sort((a, b) => a.at - b.at);
  const out = new Float32Array(SECS * RATE + RATE); let k = 0;
  for (let n = 0; n + 128 <= out.length; n += 128) {
    ctx.setNow(n);
    while (k < q.length && q[k].at <= n) { const x = q[k++]; node.port.onmessage({ data: newWire ? { t: x.i * 20, pcm: x.pcm } : x.pcm }); }
    const o = new ctx.F32(128); node.process([], [[o]]); out.set(o, n);
  }
  // Measured on what comes out: silence inside the speech, clicks (a step no voice makes), and how far behind it is.
  let hole = 0, run = 0, holes = 0, clicks = 0; const from = 2 * RATE, to = (SECS - 1) * RATE;
  for (let n = from; n < to; n++) {
    if (Math.abs(out[n]) < 1e-6) run++; else { if (run > 96) { hole += run; holes++; } run = 0; }
    if (Math.abs(out[n] - out[n - 1]) > 0.12) clicks++;
  }
  let late = [];
  for (let n = from; n < to; n += RATE) { let best = 0, top = -1; for (let d = 0; d < RATE * 0.45; d += 24) { let xy = 0; for (let j = 0; j < 1440; j += 6) xy += out[n + j] * swell(n + j - d); if (xy > top) { top = xy; best = d; } } late.push(best); }
  return { hole: Math.round(1000 * hole / RATE), holes, clicks, stats: node.stats };
}
const swell = voice;
const mine = path.join(__dirname, "..", "dist", "media-worklet.js"), other = process.argv[2];
let bad = 0;
for (const name in NETS) {
  const b = play(mine, NETS[name], true), a = other && play(other, NETS[name], false);
  const say = (x) => `silence ${String(x.hole).padStart(5)} ms in ${String(x.holes).padStart(4)} holes, ${String(x.clicks).padStart(4)} clicks`;
  if (a) console.log(name.padEnd(34), "before:", say(a));
  console.log(name.padEnd(34), " now:  ", say(b), `, plays ${Math.round(b.stats.delay / 48)} ms behind the quickest piece, ${b.stats.late} too late, ${Math.round(100 * b.stats.lost / (SECS * RATE) * 10) / 10}% covered`);
  const most = name === "steady" ? 0 : 400;                       // ms of silence in 37 s of speech
  try { assert(b.hole <= most, `${name}: ${b.hole} ms silent`); assert(b.clicks <= (name === "steady" ? 0 : 60), `${name}: ${b.clicks} clicks`); assert(b.stats.delay <= 0.26 * RATE, name + ": too far behind"); } catch (e) { bad++; console.log("FAIL", e.message); }
}
// A pause (the microphone's owner shared with nobody), then speech again: it starts anew, no stale sound.
{
  const { ctx, node } = load(mine); let n = 0; const run = (blocks) => { let top = 0; for (let i = 0; i < blocks; i++, n += 128) { ctx.setNow(n); const o = new ctx.F32(128); node.process([], [[o]]); for (const v of o) top = Math.max(top, Math.abs(v)); } return top; };
  const say = (t) => { const p = new ctx.F32(FRAME); p.fill(0.5); node.port.onmessage({ data: { t, pcm: p } }); };
  for (let i = 0; i < 50; i++) { say(4294967296 - 500 + i * 20 >>> 0); run(7.5); }                  // the ms clock goes over its end on the way
  assert(run(4) > 0.4, "it plays over the clock's end"); run(400); assert.strictEqual(run(20), 0, "quiet after the speaker stops");
  for (let i = 0; i < 30; i++) { say(90000 + i * 20); run(7.5); } assert(run(4) > 0.4, "it plays again after a pause");
}
if (bad) process.exit(1);
console.log("ok");
