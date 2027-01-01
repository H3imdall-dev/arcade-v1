/* Talking to Kiko: speech to text for her box (kiko.js), off until the person switches it on.

   Who turns the voice into words is the person's choice, and each way says who hears it:
     arcade  a speech program of the arcade's owner (kiko.hear, speechsvc.rs): the recording goes there and nowhere else
     device  the browser's own, on this computer (SpeechRecognition with processLocally)
     online  the browser's own, through its maker's servers
   What was heard is only put in her box. It is never sent by itself: a name or an amount can be misheard, so the person
   reads it and presses Ask. The microphone is on only between two presses (a minute at most), and goes off when her
   window is closed or minimized or the page is left. */
window.KikoVoice = (() => {
  const KEY = "arcade.kiko.voice", MOST = 60;
  const conf = () => { try { return { on: false, by: "", ...JSON.parse(localStorage.getItem(KEY) || "{}") }; } catch { return { on: false, by: "" }; } };
  const save = (c) => { try { localStorage.setItem(KEY, JSON.stringify(c)); } catch { /* private window: for now only */ } document.dispatchEvent(new CustomEvent("kiko-voice")); };
  const lang = () => navigator.language || "en-US";
  // (The desktop app's own window has the browser's object on some systems, but nothing behind it.)
  const SR = () => (window.__TAURI__ ? null : window.SpeechRecognition || window.webkitSpeechRecognition || null);

  const TRY = KEY + ".try";
  const tried = () => { try { return localStorage.getItem(TRY) === "1"; } catch { return false; } };
  const trying = (on) => { try { on ? localStorage.setItem(TRY, "1") : localStorage.removeItem(TRY); } catch { /* private window */ } };

  const NAME = {
    arcade: "This arcade's speech program",
    device: "This browser, on this computer",
    online: "This browser's online service",
  };
  const ABOUT = {
    arcade: "Your voice goes to the speech program set for this arcade, and nowhere else.",
    device: "Your voice stays on this computer. The browser may download a language first.",
    online: "The company that makes your browser (Google for Chrome) hears what you say.",
  };
  const NONE = "This window has nothing that turns speech into text yet. Set a speech program's address in Options → Kiko. On Windows you can also press the Windows key + H in my box and talk; on a Mac, use Dictation.";

  /** The ways there are here: [way]. */
  async function ways(api) {
    const out = [], sr = SR();
    try { if ((await api("kiko.speech")).set) out.push("arcade"); } catch { /* an older arcade */ }
    // (Not asked here whether it can: a Chromium without that part crashes at the question, tests 2026-12-29. It is asked
    // when the person picks it, and never offered again where that ended the page.)
    if (sr && typeof sr.available === "function" && !tried()) out.push("device");
    if (sr) out.push("online");
    return out;
  }

  // --- a recording as the WAV a speech program takes: one channel, 16 kHz, 16 bits -----------------------------------
  function wav(samples, rate) {
    const b = new DataView(new ArrayBuffer(44 + samples.length * 2)), put = (at, s) => { for (let i = 0; i < s.length; i++) b.setUint8(at + i, s.charCodeAt(i)); };
    put(0, "RIFF"); b.setUint32(4, 36 + samples.length * 2, true); put(8, "WAVEfmt "); b.setUint32(16, 16, true); b.setUint16(20, 1, true); b.setUint16(22, 1, true);
    b.setUint32(24, rate, true); b.setUint32(28, rate * 2, true); b.setUint16(32, 2, true); b.setUint16(34, 16, true); put(36, "data"); b.setUint32(40, samples.length * 2, true);
    for (let i = 0; i < samples.length; i++) { const s = Math.max(-1, Math.min(1, samples[i])); b.setInt16(44 + i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true); }
    return new Uint8Array(b.buffer);
  }
  function base64(bytes) {
    let s = "";
    for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    return btoa(s);
  }
  /** Whether anything was said: a program given silence makes words up. */
  const loud = (samples) => { let n = 0; for (const s of samples) if (Math.abs(s) > 0.012) n++; return n > samples.length * 0.002; };
  async function to16k(parts, rate) {
    const all = new Float32Array(parts.reduce((n, p) => n + p.length, 0));
    let at = 0; for (const p of parts) { all.set(p, at); at += p.length; }
    if (!all.length || rate === 16000) return all;
    const off = new OfflineAudioContext(1, Math.max(1, Math.round(all.length * 16000 / rate)), 16000);
    const buf = off.createBuffer(1, all.length, rate); buf.copyToChannel(all, 0);
    const src = off.createBufferSource(); src.buffer = buf; src.connect(off.destination); src.start();
    return (await off.startRendering()).getChannelData(0);
  }

  /** What was said, for her box: a handle is said "at kale". */
  const tidy = (t) => String(t || "").replace(/\s+/g, " ").trim().replace(/\bto at ([a-z0-9_]{2,})\b/gi, "to @$1");
  /** `said` after what is in the box already. */
  const joined = (before, said) => (before.trim() && said ? before.replace(/\s+$/, "") + " " + said : before.trim() ? before : said);

  const READY = "Getting the microphone ready…";
  const WHY = (e) => {
    const n = (e && (e.name || e.error)) || "";
    if (/NotAllowed|not-allowed|Permission/.test(n)) return "The microphone isn't allowed for this window. Allow it (in a browser: the icon beside the address), then press the microphone again.";
    if (/NotFound|audio-capture|DevicesNotFound/.test(n)) return "No microphone was found on this computer.";
    if (/NotReadable|TrackStart/.test(n)) return "Another program is using the microphone.";
    if (n === "network" || n === "service-not-allowed") return "This browser's speech service didn't answer. Choose another way in Options → Kiko.";
    if (n === "language-not-supported") return "This browser can't write down your language. Choose another way in Options → Kiko.";
    return "That didn't work: " + ((e && e.message) || n || e);
  };

  /** The microphone for one box. h: { api, box, show(state, text) } with state "off", "on", "writing" or "said"/"bad". */
  function mic(h) {
    let now = null;      // the listening in progress: { way, stop(), drop() }
    let turn = 0;        // a start overtaken by a stop is let go
    const end = (state, text) => { now = null; h.show(state, text); };

    async function record(mine) {
      if (!navigator.mediaDevices?.getUserMedia) throw new Error(window.isSecureContext === false ? "a browser gives the microphone only to a page opened over https (or on this computer)" : "this window has no microphone access");
      const stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true } });
      const off = () => stream.getTracks().forEach((t) => t.stop());
      if (mine !== turn) { off(); return; }
      let ctx, node, src, clock;
      const parts = [];
      const close = () => { clearTimeout(clock); try { node && (node.onaudioprocess = null, node.disconnect()); src?.disconnect(); } catch { /* gone already */ } off(); ctx?.close?.().catch?.(() => {}); };
      try {
        ctx = new (window.AudioContext || window.webkitAudioContext)();
        src = ctx.createMediaStreamSource(stream); node = ctx.createScriptProcessor(4096, 1, 1);
        // (It takes a moment to start, two seconds the first time: "listening" is said when sound comes, so no word is lost.)
        node.onaudioprocess = (e) => {
          if (!parts.length && mine === turn) { clock = setTimeout(stop, MOST * 1000); h.show("on"); }
          parts.push(new Float32Array(e.inputBuffer.getChannelData(0)));
        };
        src.connect(node); node.connect(ctx.destination);
      } catch (e) { close(); throw e; }
      async function stop() {
        if (mine !== turn) return;
        const rate = ctx.sampleRate; close(); now = { way: "arcade", stop() {}, drop() { turn++; end("off"); } };
        h.show("writing");
        try {
          const s = (await to16k(parts, rate)).subarray(0, MOST * 16000);
          if (!loud(s)) return mine === turn && end("bad", "I didn't hear anything. Is the right microphone on?");
          const r = await h.api("kiko.hear", { audio: base64(wav(s, 16000)), lang: lang() });
          if (mine !== turn) return;
          const t = tidy(r.text);
          if (!t) return end("bad", "I didn't catch any words.");
          h.box.value = joined(h.box.value, t).slice(0, 2000);
          end("said");
        } catch (e) { if (mine === turn) end("bad", WHY(e)); }
      }
      now = { way: "arcade", stop, drop: () => { turn++; close(); end("off"); } };
      if (!parts.length) h.show("writing", READY);
      ctx.resume?.()?.catch?.(() => {});
    }

    async function listen(way, mine) {
      const sr = SR();
      if (!sr) throw new Error("this window has no speech service");
      const rec = new sr();
      rec.lang = lang(); rec.continuous = true; rec.interimResults = true;
      if (way === "device") {
        // Said only to this computer, or not at all.
        if (!("processLocally" in rec)) throw new Error("this browser has no speech recognition of its own on this computer");
        const ask = { langs: [rec.lang], processLocally: true };
        trying(true);
        const have = await sr.available(ask).finally(() => trying(false));
        if (have === "unavailable") throw new Error("this browser can't do it on this computer for your language. Choose another way in Options → Kiko");
        if (have !== "available") { h.show("writing", "Getting your language for this browser. It is kept for next time…"); if (!(await sr.install(ask))) throw new Error("this browser couldn't get your language"); }
        if (mine !== turn) return;
        rec.processLocally = true;
      }
      const before = h.box.value;
      let bad = "", heard = false, clock = 0;
      rec.onresult = (e) => { if (mine !== turn) return; const t = tidy([...e.results].map((r) => r[0].transcript).join(" ")); heard = heard || !!t; h.box.value = joined(before, t).slice(0, 2000); };
      rec.onerror = (e) => { if (e.error !== "no-speech" && e.error !== "aborted") bad = WHY(e); };
      rec.onend = () => { clearTimeout(clock); if (mine !== turn) return; bad ? end("bad", bad) : heard ? end("said") : end("bad", "I didn't hear anything. Is the right microphone on?"); };
      now = { way, stop: () => rec.stop(), drop: () => { turn++; clearTimeout(clock); try { rec.abort(); } catch { /* ended */ } end("off"); } };
      rec.onstart = () => { if (mine === turn) h.show("on"); };
      h.show("writing", READY);
      rec.start();
      clock = setTimeout(() => rec.stop(), MOST * 1000);
    }

    return {
      on: () => !!now,
      way: () => now && now.way,
      async start() {
        if (now) return;
        const mine = ++turn, way = conf().by;
        now = { way, stop() { turn++; end("off"); }, drop() { turn++; end("off"); } };
        try { await (way === "arcade" ? record(mine) : listen(way, mine)); } catch (e) { if (mine === turn) { turn++; end("bad", WHY(e)); } }
      },
      /** Stop and write down what was said. */
      stop() { return now && now.stop(); },
      /** Stop; what isn't in the box yet is thrown away. */
      drop() { if (now) now.drop(); },
    };
  }

  return { conf, save, ways, mic, NAME, ABOUT, NONE, MOST, _: { wav, base64, loud, tidy, joined, WHY } };
})();
