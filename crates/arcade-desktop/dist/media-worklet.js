/* Audio worklets for app windows' calls (media.js). A file of its own: the window's policy runs
   scripts from this app only, so a worklet cannot come from a blob.

   arcade-cap: the microphone's samples, in blocks, to the window (it encodes them).
   arcade-play: one player's decoded sound, played on that player's own clock. Each piece says when it was
   spoken (t, ms), so pieces go back in order whatever order they came in. How far behind it plays follows the
   connection: the time that 95 of the last 200 pieces' lateness fits in, 30 to 200 ms, growing at once and
   shrinking slowly. A piece that never came is covered by repeating the last pitch, fading out over 60 ms,
   and the join back is faded too. When nothing at all is left to play it holds its place, so what comes late
   is still heard. It then catches up by playing up to 3% faster, or in a silence at once.
   (The idea of the target and of hiding losses this way: Dissent's jitter buffer, github.com/Kaakati/dissent,
   MIT, (c) 2026 Dissent contributors; the code here is ours.) */
class Cap extends AudioWorkletProcessor {
  process(inputs, outputs) {
    const ch = inputs[0] && inputs[0][0];
    if (ch && ch.length) this.port.postMessage(ch.slice(0));
    const out = outputs[0] && outputs[0][0];
    if (out) out.fill(0);
    return true;
  }
}
registerProcessor("arcade-cap", Cap);

class Play extends AudioWorkletProcessor {
  constructor() {
    super();
    const ms = (n) => Math.round(sampleRate * n / 1000);
    this.ms = ms;
    this.LEAST = ms(30); this.MOST = ms(200); this.IDLE = ms(500); this.FADE = ms(60); this.JOIN = ms(5);
    this.frames = [];             // {pos, data}, by pos: samples of the speaker's clock
    this.stats = { got: 0, late: 0, twice: 0, lost: 0, dry: 0, skipped: 0, target: 0, delay: 0 };
    this.hist = new Float32Array(ms(40));       // what was played last, the newest at the end
    this.reset();
    this.lastT = null; this.wrap = 0;
    this.port.onmessage = (e) => {
      const m = e.data;
      if (m && m.pcm instanceof Float32Array && m.pcm.length) this.push(m.t, m.pcm);
    };
  }
  reset() { this.frames.length = 0; this.P = null; this.transit = []; this.base = 0; this.target = this.ms(60); this.gap = 0; this.join = 0; this.cover = null; this.dryFor = 0; }
  push(t, data) {
    // t is a u32 of ms: follow it over its end.
    if (this.lastT !== null) { const d = t - this.lastT; if (d < -2147483648) this.wrap += 4294967296; else if (d > 2147483648) this.wrap -= 4294967296; }
    this.lastT = t;
    const pos = Math.round((t + this.wrap) * sampleRate / 1000), now = currentFrame, transit = now - pos;
    // After a pause, or when the speaker's clock jumped, what was learned no longer holds.
    if (this.lastAt === undefined || now - this.lastAt > this.IDLE || Math.abs(transit - this.base) > sampleRate) this.reset();
    this.lastAt = now;
    this.stats.got++;
    this.transit.push(transit); if (this.transit.length > 200) this.transit.shift();
    this.base = Math.min(...this.transit);
    if (this.transit.length > 4) {
      const by = this.transit.map((x) => x - this.base).sort((a, b) => a - b);
      const want = Math.min(this.MOST, Math.max(this.LEAST, by[Math.min(by.length - 1, Math.floor(by.length * 0.95))] + this.ms(10)));
      this.target = want > this.target ? want : Math.max(want, this.target * 0.98);
    }
    if (this.P !== null && pos + data.length <= this.P) { this.stats.late++; return; }
    let i = this.frames.length;
    while (i > 0 && this.frames[i - 1].pos > pos) i--;
    if (i > 0 && this.frames[i - 1].pos === pos) { this.stats.twice++; return; }
    this.frames.splice(i, 0, { pos, data });
    while (this.frames.length > 60) this.frames.shift();
  }
  // The pitch of what was played last: the lag it repeats at best (60 to 400 Hz).
  pitch() {
    const h = this.hist, n = h.length, win = this.ms(10), lo = Math.round(sampleRate / 400), hi = Math.min(n - win, Math.round(sampleRate / 60));
    let best = lo, top = -Infinity;
    for (let lag = lo; lag <= hi; lag += 2) {
      let xy = 0, yy = 1e-9;
      for (let i = n - win; i < n; i += 2) { xy += h[i] * h[i - lag]; yy += h[i - lag] * h[i - lag]; }
      const r = xy > 0 ? xy * xy / yy : -1;
      if (r > top) { top = r; best = lag; }
    }
    return best;
  }
  // The next sample that covers a gap.
  covered() {
    if (!this.cover) this.cover = { wave: this.hist.slice(this.hist.length - this.pitch()), i: 0, n: 0 };
    const c = this.cover, v = c.wave[c.i] * Math.max(0, 1 - Math.max(0, c.n - this.ms(10)) / this.FADE);
    c.i = (c.i + 1) % c.wave.length; c.n++;
    return v;
  }
  quiet(f) { let top = 0; for (let i = 0; i < f.data.length; i += 4) top = Math.max(top, Math.abs(f.data[i])); return top < 0.01; }
  process(inputs, outputs) {
    const out = outputs[0][0], F = this.frames, now = currentFrame;
    if (this.P === null) {
      if (!F.length || now < F[0].pos + this.base + this.target) { out.fill(0); for (let c = 1; c < outputs[0].length; c++) outputs[0][c].fill(0); return true; }
      this.P = F[0].pos; this.join = this.JOIN; this.cover = null;
    }
    // Behind where it should be: a little faster, or past a silence at once. Ahead of it: a little slower.
    const off = now - this.base - this.target - this.P;
    let speed = Math.abs(off) < this.ms(10) ? 1 : 1 + Math.max(-0.03, Math.min(0.03, off / sampleRate));
    if (F.length && (off > this.ms(400) || (off > this.ms(60) && this.quiet(F[0])))) {
      const to = off > this.ms(400) ? this.P + off : Math.min(this.P + off, F[0].pos + F[0].data.length);
      if (to > this.P) { this.stats.skipped += to - this.P; this.P = to; this.join = this.JOIN; }
    }
    let k = 0;
    for (let i = 0; i < out.length; i++) {
      const at = Math.floor(this.P), fr = this.P - at;
      while (k < F.length && F[k].pos + F[k].data.length <= at) k++;
      const f = F[k];
      let v;
      if (f && f.pos <= at) {
        const x = f.data[at - f.pos], g = at + 1 - f.pos < f.data.length ? f.data[at + 1 - f.pos] : F[k + 1] && F[k + 1].pos === at + 1 ? F[k + 1].data[0] : x;
        v = x + (g - x) * fr;
        this.dryFor = 0;
        if (this.cover && !this.cover.ending) { this.cover.ending = true; this.join = this.JOIN; }
        if (this.join > 0) { const w = this.join-- / this.JOIN; v = v * (1 - w) + (this.cover ? this.covered() : 0) * w; if (!this.join) this.cover = null; }
        this.P += speed;
      } else {
        // Missing. Later pieces are here: it is lost, go on past it. Nothing is: wait here for it.
        if (this.cover) this.cover.ending = false;
        v = this.covered();
        if (f) { this.stats.lost++; this.P += speed; } else { this.stats.dry++; if (++this.dryFor > this.IDLE) { this.P = null; this.cover = null; this.dryFor = 0; F.length = 0; out.fill(0, i); break; } }
      }
      out[i] = v;
    }
    while (F.length && this.P !== null && F[0].pos + F[0].data.length <= this.P) F.shift();
    const h = this.hist, n = out.length; h.copyWithin(0, n); h.set(out, h.length - n);
    this.stats.target = this.target; this.stats.delay = this.P === null ? 0 : now - this.base - this.P;
    for (let c = 1; c < outputs[0].length; c++) outputs[0][c].set(out);
    return true;
  }
}
registerProcessor("arcade-play", Play);
