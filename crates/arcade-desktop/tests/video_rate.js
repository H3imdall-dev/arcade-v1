// How a call's pictures follow a slow connection (dist/media.js, nextRate), on made-up links with a queue that drops.
//   node crates/arcade-desktop/tests/video_rate.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const window = {}; vm.runInNewContext(fs.readFileSync(path.join(__dirname, "..", "dist", "media.js"), "utf8"), { window, Math, Date, performance });
const next = window.ArcadeMedia.nextRate, FULL = 600;
// link(t): kbps it carries. A queue of half a second, then it drops. What goes in is the camera's rate; -> per second {rate, loss, lag}.
function run(link, secs, adapt) {
  let st = { rate: 1 }, queue = 0; const out = [];
  for (let t = 0; t < secs; t++) {
    const cap = link(t), kbps = FULL * st.rate; let lost = 0; queue += kbps - cap;
    if (queue < 0) queue = 0; if (queue > cap / 2) { lost = queue - cap / 2; queue = cap / 2; }
    const seen = { loss: 100 * lost / kbps, lag: 1000 * queue / cap }; out.push({ rate: st.rate, ...seen });
    if (adapt) st = next(st, seen, t * 1000, 0.2);
  }
  return out;
}
const mean = (a, k) => a.reduce((x, y) => x + y[k], 0) / a.length;
const slow = () => 250, before = run(slow, 60, false).slice(20), after = run(slow, 60, true).slice(20);
console.log(`a 250 kbps link, camera at 600: before ${mean(before, "loss").toFixed(0)}% lost, ${mean(before, "lag").toFixed(0)} ms late; now ${mean(after, "loss").toFixed(1)}% lost, ${mean(after, "lag").toFixed(0)} ms late at ${(FULL * mean(after, "rate")).toFixed(0)} kbps`);
assert(mean(before, "loss") > 50); assert(mean(after, "loss") < 4); assert(mean(after, "rate") * FULL > 150);
assert(run(() => 5000, 60, true).every((x) => x.rate === 1), "a good link stays at the full rate");
const dip = run((t) => (t >= 10 && t < 20 ? 200 : 5000), 120, true); assert(dip[25].rate < 0.5); assert.strictEqual(dip[119].rate, 1, "it comes back after a dip"); console.log(`a 10 s dip: back at the full rate ${dip.findIndex((x, i) => i > 20 && x.rate === 1) - 20} s after it`);
let st = { rate: 1 }, least = 1, seed = 5; for (let t = 0; t < 300; t++) { let lost = 0; for (let i = 0; i < 20; i++) { seed = (seed * 1664525 + 1013904223) >>> 0; if (seed / 4294967296 < 0.05) lost++; } st = next(st, { loss: lost * 5, lag: 20 }, t * 1000, 0.2); least = Math.min(least, st.rate); }
console.log("one in twenty lost at random for 5 minutes: never under " + Math.round(100 * least) + "% of the rate"); assert(least >= 0.7);
assert(run(() => 20, 60, true)[59].rate >= 0.2); assert.strictEqual(next({ rate: 0.5 }, null, 1000, 0.2).rate, 0.5, "nobody says: it stays");
console.log("ok");
