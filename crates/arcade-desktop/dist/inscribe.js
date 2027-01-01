// Inscribe tab: ord inscriptions of any size (up to 400 kB a file; 5 MB on Dogecoin and its testnet, as the arcade's
// ord.inscribe_estimate answers each chain's max_file_bytes) from this arcade's wallet: the Doginals way on a
// chain the ord index reads by scriptSig, the Taproot way on Litecoin (docs/DOGINALS.md). The views:
//   Start here        what to put on chain: each kind opens its page in the Inscribe view;
//   Inscribe          its pages: Files (looked up by their bytes, then the cost and a yes), DNS names (several at once,
//                     each checked), DRC-20 (deploy, mint, transfer) and Dunes (etch, mint) on Dogecoin, Token on the
//                     other chains, Collection, Website or app, Library, Post;
//   Jobs              inscriptions still going out (or retrying, or refused) or not all in blocks yet, with Stop;
//   My inscriptions   everything inscribed from here, in the Wallet's tabs: NFTs (with a picture once a block holds it),
//                     Tokens (totals, a row a ticker), Names, Other inscriptions;
//   Feed              D:// posts on the coin's feed: DogeFeed, DigiFeed, PepeFeed, FlopFeed, WojakFeed, ShibaFeed (write,
//                     like, reply, tip; each costed first).
// All four follow the coin picked at the top of the window (as the Wallet and Explorer do): the chain inscribed on, and
// the jobs and inscriptions shown, are that coin's. The Chain menu here picks the window's coin.
// Several files go one after another: the next starts once a block holds the one before's first transaction (its
// commit), so no row of waiting transactions grows past what the network takes (25). Each file, once started,
// finishes on its own in the arcade (after a restart too); the ones not started yet wait for this window.
"use strict";
const INSC = (() => {
  // Litecoin (and its testnet) is the Taproot ord kind: one commit, one reveal (docs/DOGINALS.md).
  const CHAINS = { doge: "Dogecoin", pep: "Pepecoin", peptest: "Pepecoin testnet", dgb: "DigiByte", dgbtest: "DigiByte testnet", flop: "Flopcoin", wjk: "Wojakcoin", shic: "Shibacoin", ltc: "Litecoin", ltctest: "Litecoin testnet",
    dogetest: "Dogecoin testnet", btc: "Bitcoin", btctest: "Bitcoin testnet4", bel: "Bellscoin", lky: "Luckycoin", jkc: "Junkcoin" };
  // The most one file inscribes at on each coin, as the arcade answers it (ord.inscribe_estimate with no data:
  // max_file_bytes): 5,000,000 bytes on Dogecoin and its testnet, 400,000 on the others. 400,000 until it has said.
  const MAX_DEFAULT = 400000;
  const maxes = {}, maxAsk = {};
  const maxFor = (k) => maxes[k] || MAX_DEFAULT;
  function loadMax(k) {
    if (!k || maxes[k]) return Promise.resolve(maxFor(k));
    // One ask at a time per coin (a file dropped while it is out waits for it); after a failed one (a coin not inscribed
    // here, the arcade starting) not again within a minute.
    const a = maxAsk[k];
    if (a && (a.p || Date.now() - a.at < 60000)) return a.p || Promise.resolve(maxFor(k));
    const entry = { at: Date.now(), p: null };
    entry.p = api("ord.inscribe_estimate", { chain: k })
      .then((r) => { if (r && Number(r.max_file_bytes) > 0) maxes[k] = Number(r.max_file_bytes); }, () => {})
      .then(() => { entry.p = null; return maxFor(k); });
    maxAsk[k] = entry;
    return entry.p;
  }
  // D:// feeds, composed and read here on the coin picked at the top: DogeFeed on Dogecoin, DigiFeed (the same records,
  // written by arcades) on DigiByte and its testnet. arcaded's dogefeed.post / dogefeed.act / explorer.dogefeed take
  // the chain. On another coin the Feed view offers the ones here.
  const FEEDS = FEED_INFO;
  const feedHere = () => FEEDS[st.chain];
  // mode: the Inscribe view's page (Files, DNS names, DRC-20 and Dunes on Dogecoin, Token on the other chains, Collection,
  // Website or app, Library, Post); Start here opens the one picked. drcSub / duneSub: the DRC-20 and Dunes sub-pages.
  const st = { mesh: false, view: "helper", mode: "files", drcSub: "deploy", duneSub: "etch", tokSub: "deploy", files: [], chain: "", quotes: null, queue: [], running: false, confirm: false, list: [], pics: new Map(), feedNext: null, feedBusy: false, feedDrawn: null, toAddr: "" };
  // Pictures inscribed from this window, kept here (small ones in this browser too): a borrowed chain's index may
  // not be readable here, and the picture is the file that was sent.
  const OWN = "arcade.insc.pics";
  const own = (() => { try { return JSON.parse(localStorage.getItem(OWN) || "{}"); } catch { return {}; } })();
  const keepPic = (id, pic) => {
    if (!pic || pic.length > 60000) return;
    own[id] = pic;
    const ids = Object.keys(own); while (ids.length > 40) delete own[ids.shift()];
    try { localStorage.setItem(OWN, JSON.stringify(own)); } catch { /* full or private */ }
  };
  let built = false;

  const unit = (k) => (typeof TICKERS !== "undefined" && TICKERS[k]) || k.toUpperCase();
  // A mainnet: real coins spent and a permanent inscription (2026-12-07: a picture meant for DigiByte testnet went to
  // DigiByte mainnet). Every test chain's key ends in "test" (dgbtest, peptest, ltctest, arctest, ltcregtest).
  const realCoins = (k) => !!k && !/test$/.test(k);
  const coins = (v, k) => `${(Number(v || 0) / 1e8).toLocaleString(undefined, { maximumFractionDigits: 8 })} ${unit(k)}`;
  // What the wallet has free on a chain (wallet.keys `free`), never an unknown summed in as 0 (common.js balSum):
  // {sum, known, unknown, keys}; null with no wallet. `all`: every address known.
  async function freeOf(k) {
    try {
      const keys = (await api("wallet.keys", { chain: k })) || [];
      const s = balSum(keys, "free");
      return { ...s, keys, all: !s.unknown.length };
    } catch { return null; }
  }
  // Its figure: the amount, "… + not known", or "not known" (grey, why on hover).
  const freeText = (f, k) => {
    if (f.all) return coins(f.sum, k);
    const u = balNotKnown(f.unknown[0], CHAINS[k] || k);
    if (!f.known) return u;
    u.textContent = "+ not known";
    return h("span", {}, coins(f.sum, k), " ", u);
  };
  // A spend check: short only when every address is known; otherwise it can't tell (said, grey, never "not enough").
  const cantTell = (f, k) => h("p", { class: "caution grey" }, `Can't tell whether the wallet has enough ${unit(k)}: ${balWhy(f.unknown[0], CHAINS[k] || k)}`);
  const b64 = (bytes) => { let s = ""; for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000)); return btoa(s); };
  // The content type by the file's ending, as ord names them; the browser's own word only for other endings (it
  // varies by system: .js as application/x-javascript, .ogg as video/ogg, .md and .glb often none).
  const TYPES = { png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp", avif: "image/avif",
    svg: "image/svg+xml", html: "text/html;charset=utf-8", htm: "text/html;charset=utf-8", js: "text/javascript", mjs: "text/javascript",
    css: "text/css", json: "application/json", txt: "text/plain;charset=utf-8", md: "text/markdown;charset=utf-8",
    mp3: "audio/mpeg", ogg: "audio/ogg", oga: "audio/ogg", wav: "audio/wav", mp4: "video/mp4", webm: "video/webm",
    glb: "model/gltf-binary", gltf: "model/gltf+json", pdf: "application/pdf" };
  const typeOf = (name, browser) => TYPES[(name.includes(".") ? name.split(".").pop() : "").toLowerCase()] || browser || "application/octet-stream";
  const num = (name) => { const m = name.match(/\d+/); return m ? Number(m[0]) : null; };
  // A five-digit number at the start or the end of a name (its ending aside): 00001-box.png, character-crate-00040.html.
  const five = (name) => {
    const b = String(name).replace(/\.[^.]*$/, "");
    const m = b.match(/^(\d{5})(?!\d)/) || b.match(/(?<!\d)(\d{5})$/);
    return m ? Number(m[1]) : null;
  };

  // Files with a five-digit number always go first, lowest number first; the others after them, in the list's order
  // (moved with ↑ ↓; a batch whose names all have a number comes in in number order).
  function ordered() { return byFive(st.files); }
  // `list` with its five-digit-numbered files first, lowest first (in list order for the same number), then the rest.
  function byFive(list) {
    const n = list.map((x, i) => [x, i]).filter(([x]) => five(x.name) !== null).sort((a, b) => five(a[0].name) - five(b[0].name) || a[1] - b[1]).map(([x]) => x);
    return n.concat(list.filter((x) => five(x.name) === null));
  }

  // What stops numbered files going out: a number missing between the lowest and the highest, or one used twice.
  function numberGaps(list = st.files) {
    const ns = list.map((x) => five(x.name)).filter((x) => x !== null).sort((a, b) => a - b);
    if (!ns.length) return null;
    const pad = (x) => String(x).padStart(5, "0");
    const twice = [...new Set(ns.filter((x, i) => i && ns[i - 1] === x))];
    const missing = [];
    for (let i = 1; i < ns.length && missing.length < 21; i++) for (let x = ns[i - 1] + 1; x < ns[i] && missing.length < 21; x++) missing.push(x);
    const range = `${pad(ns[0])} to ${pad(ns[ns.length - 1])}`;
    if (!twice.length && !missing.length) return { ok: true, range };
    const parts = [];
    if (missing.length) parts.push(`missing ${missing.slice(0, 20).map(pad).join(", ")}${missing.length > 20 ? "…" : ""}`);
    if (twice.length) parts.push(`more than one file numbered ${twice.slice(0, 20).map(pad).join(", ")}`);
    return { ok: false, range, why: `The numbered files go out in order, ${range}, with none skipped: ${parts.join("; ")}. Add or remove files so every number is there once.` };
  }

  // ↑ ↓ for a file without a five-digit number: it changes places with the next such file up or down.
  function moveFile(f, d) {
    const moved = movedIn(st.files, f, d);
    if (!moved) return;
    st.files = moved;
    st.confirm = false;
    drawFiles();
    price();
  }
  // `list` with `f` (a file without a five-digit number) changed places with the next such file up (-1) or down (1).
  function movedIn(list, f, d) {
    const free = list.filter((x) => five(x.name) === null);
    const i = free.indexOf(f), j = i + d;
    if (i < 0 || j < 0 || j >= free.length) return null;
    [free[i], free[j]] = [free[j], free[i]];
    return list.filter((x) => five(x.name) !== null).concat(free);
  }

  function build() {
    if (built) return;
    built = true;
    const root = $("inscribe");
    root.replaceChildren(
      // The box at the top, in the picked chain's colours (paint()): what this is, the chain menu, the wallet's coins.
      h("div", { class: "card insc-hero" },
        h("div", { class: "insc-hero-l" },
          h("span", { class: "insc-pill", id: "insc-pill" }, "Inscriptions"),
          h("h1", {}, "Inscribe"),
          h("p", {}, "Put files on chain for good as ordinals from this arcade's wallet: the Doginals way, or the Taproot way on Litecoin, Bitcoin and Junkcoin. You see the full cost before anything is signed."),
          h("div", { class: "chainsel insc-cs", id: "insc-cs" })),
        h("div", { class: "insc-hero-r", id: "insc-hero-r" })),
      h("div", { class: "insc-views" },
        ...[["helper", "Start here"], ["inscribe", "Inscribe"], ["jobs", "Jobs"], ["mine", "My inscriptions"], ["feed", "Feed"]].map(([v, t]) =>
          h("button", { class: "insc-view" + (st.view === v ? " on" : ""), "data-v": v, onclick: () => show(v) }, t))),
      h("div", { id: "insc-v-helper", hidden: st.view !== "helper" }),
      h("div", { id: "insc-v-inscribe", hidden: st.view !== "inscribe" }),
      h("div", { id: "insc-v-jobs", hidden: true }),
      h("div", { id: "insc-v-mine", hidden: true }),
      h("div", { id: "insc-v-feed", hidden: true }));
    drawInscribe();
    drawHelper();
  }

  function show(v) {
    st.view = v;
    if (v === "feed") st.feedDrawn = null; // opening Feed loads it fresh
    document.querySelectorAll("#inscribe .insc-view").forEach((b) => b.classList.toggle("on", b.dataset.v === v));
    for (const x of ["helper", "inscribe", "jobs", "mine", "feed"]) $("insc-v-" + x).hidden = x !== v;
    refresh();
  }

  async function chainsHere() {
    try {
      const l = await api("chains.list");
      const list = (l.chains || l || []).filter((c) => CHAINS[c.key] && (c.installed || c.borrowed));
      return list.map((c) => c.key);
    } catch { return []; }
  }

  // The coin picked at the top of the window (window.arcadeChain, explorer.js), and picking another from here.
  const picked = () => { try { return (window.arcadeChain && window.arcadeChain()) || null; } catch { return null; } };
  const pickedName = () => CHAINS[st.chain] || picked()?.name || st.chain || "this coin";
  const switchTo = (k) => { if (window.arcadeExplorer && window.arcadeExplorer.pickKey) window.arcadeExplorer.pickKey(k); };

  // Each chain's colour, a marker only (the stripe down the top box, its pill, the art cards' edge): everything else
  // follows the window's theme (style.css). [accent, the ink written on it].
  const TINTS = { doge: ["#ffcc00", "#111111"], pep: ["#3fbf5a", "#08200e"], peptest: ["#5fcf75", "#08200e"], ltc: ["#4f8fe6", "#ffffff"],
    ltctest: ["#7aa7ec", "#0b1730"], dgb: ["#2f8cff", "#ffffff"], dgbtest: ["#5aa4ff", "#0b1730"], flop: ["#f07a3a", "#1d0d03"],
    wjk: ["#e0b25a", "#1c1405"], shic: ["#f29a3d", "#1d0f02"], dogetest: ["#ffcc00", "#111111"], btc: ["#f7931a", "#1d1102"],
    btctest: ["#f7b25a", "#1d1102"], bel: ["#d4a62a", "#1a1302"], lky: ["#3cb371", "#04170b"], jkc: ["#9b8a6a", "#151109"] };
  const rgb = (hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)).join(", ");
  function paint() {
    const root = $("inscribe");
    const t = TINTS[st.chain];
    // No inscribing chain picked: the theme's accent (style.css), never Dogecoin's yellow.
    if (!t) { for (const v of ["--ic", "--ic-ink", "--ic-rgb"]) root.style.removeProperty(v); }
    else { root.style.setProperty("--ic", t[0]); root.style.setProperty("--ic-ink", t[1]); root.style.setProperty("--ic-rgb", rgb(t[0])); }
    const pill = $("insc-pill");
    // Each chain's own word for its inscriptions where it has one (Doginals on Dogecoin, Pepinals on Pepecoin, Ordinals
    // on Litecoin), else plain "Inscriptions" (2026-12-09: every chain said Doginals).
    const WORD = { doge: "Doginals", dogetest: "Doginals", pep: "Pepinals", peptest: "Pepinals", ltc: "Ordinals", ltctest: "Ordinals",
      btc: "Ordinals", btctest: "Ordinals", bel: "Bellinals", lky: "Luckinals", jkc: "Junkinals" };
    if (pill) pill.textContent = CHAINS[st.chain] ? `${CHAINS[st.chain]} · ${WORD[st.chain] || "Inscriptions"}` : "Inscriptions";
  }

  // An open menu kept whole inside what clips it (a theme's window, or the page): it opens from the button's left
  // edge, moves left if it would run off the right, opens upward if there's more room above, and scrolls if it
  // still doesn't fit.
  function fitMenu(m) {
    Object.assign(m.style, { left: "0", right: "auto", top: "", bottom: "", maxHeight: "", transform: "" });
    let clip = m.parentElement?.parentElement;
    while (clip && clip !== document.body && getComputedStyle(clip).overflow === "visible") clip = clip.parentElement;
    const vw = document.documentElement.clientWidth, vh = document.documentElement.clientHeight;
    const c = clip && clip !== document.body ? clip.getBoundingClientRect() : { left: 0, top: 0, right: vw, bottom: vh };
    const box = { left: Math.max(c.left, 0) + 8, top: Math.max(c.top, 0) + 8, right: Math.min(c.right, vw) - 8, bottom: Math.min(c.bottom, vh) - 8 };
    const b = m.parentElement.getBoundingClientRect();
    let r = m.getBoundingClientRect();
    const over = r.right - box.right;
    if (over > 0) m.style.transform = `translateX(${-Math.max(0, Math.min(over, r.left - box.left))}px)`;
    const below = box.bottom - b.bottom - 6, above = b.top - box.top - 6;
    if (r.height > below && above > below) { m.style.top = "auto"; m.style.bottom = "calc(100% + 6px)"; m.style.maxHeight = `${Math.max(above, 120)}px`; }
    else m.style.maxHeight = `${Math.max(below, 120)}px`;
    m.style.overflowY = "auto";
  }

  // The chain menu in the top box: the coins that take inscriptions here, each with its icon, as the window's own
  // menu shows them; picking one picks it for the whole window.
  // The app's 4-second tick calls this: drawn again only when the coin or the list changes, and never while the menu
  // is open (a rebuild closed it under the pointer).
  let pickerKey = "";
  async function drawPicker() {
    const box = $("insc-cs");
    if (!box) return;
    const have = await chainsHere();
    const cur = st.chain;
    const key = cur + "|" + have.join(",");
    const open = box.querySelector(".menu:not([hidden])");
    if (open || (key === pickerKey && box.firstChild)) return;
    pickerKey = key;
    const name = CHAINS[cur] || pickedName();
    const menu = h("div", { class: "menu", hidden: true });
    const btn = h("button", { "aria-haspopup": "true", "aria-expanded": "false", title: "Choose the chain to inscribe on",
      onclick: (e) => { e.stopPropagation(); menu.hidden = !menu.hidden; btn.setAttribute("aria-expanded", String(!menu.hidden)); if (!menu.hidden) fitMenu(menu); } },
      coinLogo(cur || "doge", name, "span", "coin"), h("span", { class: "nm" }, have.includes(cur) ? name : "Pick a chain"), h("span", { class: "caret" }));
    menu.replaceChildren(...have.map((k) => h("button", { class: k === cur ? "on" : "", onclick: (e) => { e.stopPropagation(); menu.hidden = true; switchTo(k); } },
      coinLogo(k, CHAINS[k], "span", "coin"), h("span", {}, CHAINS[k] + (realCoins(k) ? " · real coins" : "")))));
    box.replaceChildren(btn, menu);
  }
  document.addEventListener("click", (e) => { const m = document.querySelector("#insc-cs .menu"); if (m && !e.target.closest("#insc-cs")) m.hidden = true; });
  document.addEventListener("keydown", (e) => { const m = document.querySelector("#insc-cs .menu"); if (m && e.key === "Escape") m.hidden = true; });

  // The right of the top box: what the wallet has free on this chain, and its address.
  async function drawWallet() {
    const box = $("insc-hero-r");
    if (!box) return;
    const k = st.chain;
    if (!CHAINS[k]) { box.replaceChildren(); return; }
    try {
      const f = await freeOf(k);
      if (st.chain !== k) return;
      if (!f) throw new Error("no wallet");
      const keys = f.keys;
      const main = (keys || []).find((x) => x.index === 0) || (keys || [])[0];
      box.replaceChildren(
        h("div", { class: "insc-stat" }, h("span", {}, "Available"), h("b", {}, keys.length ? freeText(f, k) : "—")),
        // Not known: why and what to do, under it (DGBtestnet26, #122: the balance didn't show while its indexes were built).
        keys.length && !f.all ? h("div", { class: "bal-why" }, balWhy(f.unknown[0], CHAINS[k])) : "",
        main && main.address ? h("code", { class: "insc-addr", title: "This wallet's address on " + CHAINS[k] }, main.address) : "");
    } catch { box.replaceChildren(); }
  }

  // ---- ARCADE testnet's own inscriptions (docs/ARCADENAMES.md "Over Arcade inscriptions"), written here rather than
  // routed to a coin chain. Everything is an Arcade inscription (plain `inscribe`, INSC), as the App Store's pages are:
  // the inline item writers (arcade.inscribe, arcade.name_claim, arcade.site_publish) are retired and refuse.
  // Files: any file. A .arcade name: the text `x.arcade` (text/plain); the first claim in chain order wins. A site:
  // the {"p":"mesh"} record (JSON) from the name's holder. Each one asks inscribe.estimate first (the fee, and the
  // coins kept in the inscription), and sends only on the second click, with a client_ref so a retry never signs twice.
  const arcSt = { mode: "file", file: null, name: "", site: "", pages: "", chains: "arctest", quote: null, done: null, busy: false, err: "" };
  // Said wherever a DNS name is claimed.
  const NAME_NOTE = "These names open in Arcade and other apps that read this chain, and are not internet domains you buy from a registrar.";
  const arcAmt = (u) => `${(Number(u || 0) / 1e8).toFixed(8).replace(/\.?0+$/, "")} ARCADE`;
  // One label of a-z, 0-9 and "-", then .arcade (ASCII only: arcade_ledger::names::normalise("spec")).
  const arcName = (raw) => {
    const n = String(raw || "").trim().toLowerCase();
    const full = n.endsWith(".arcade") ? n : `${n}.arcade`;
    if (!/^[a-z0-9-]+\.arcade$/.test(full)) throw new Error("A name is one label of a-z, 0-9 and -, then .arcade (ASCII only).");
    return full;
  };
  async function arcRequest() {
    const a = arcSt;
    const base = { chain: "arctest" };
    if (a.mode === "file") {
      if (!a.file) throw new Error("Pick a file first.");
      return { ...base, data: b64(a.file.bytes), encoding: "base64", contenttype: a.file.type };
    }
    if (a.mode === "name") {
      if (!a.name.trim()) throw new Error("Type a name first.");
      const n = arcName(a.name);
      const r = await api("explorer.browse", { address: n });
      if (r && r.claim) throw new Error(`${n} is taken (claim ${String(r.claim).slice(0, 12)}…, held by ${r.holder || "nobody"}).`);
      return { ...base, data: n, contenttype: "text/plain" };
    }
    if (!a.site.trim()) throw new Error("Type a name first.");
    const n = arcName(a.site);
    const mine = await api("arcade.names", {});
    if (!(mine.names || []).includes(n)) throw new Error(`${n} isn't held by this wallet (${mine.address || "address not known"}): only its holder's record counts.`);
    let pages;
    try { pages = JSON.parse(a.pages || "{}"); } catch { throw new Error("Pages must be JSON: {\"/\": {\"id\": \"<txid>i0\"}}"); }
    if (!pages || typeof pages !== "object" || Array.isArray(pages) || !Object.keys(pages).length) throw new Error("Pages must name at least \"/\".");
    const rec = { p: "mesh", name: n, pages };
    const chains = a.chains.split(/[\s,]+/).filter(Boolean);
    if (chains.length) rec.chains = chains;
    return { ...base, data: JSON.stringify(rec), contenttype: "application/json" };
  }
  async function arcAsk(send) {
    const a = arcSt;
    a.err = ""; a.busy = true; drawArcade($("insc-v-inscribe"));
    try {
      if (send) {
        a.done = await api("inscribe", { ...a.quote.args, client_ref: a.quote.ref });
        a.quote = null;
      } else {
        const args = await arcRequest();
        const q = await api("inscribe.estimate", args);
        // Names and site records are read from one-piece inscriptions only (inscnames): refuse what would be split.
        if (a.mode !== "file" && Number(q.transactions || 1) > 1) throw new Error("That would be split over several transactions; a name or site record must fit one. Put big pages up as Files first and name them here by id.");
        a.quote = { q, args, ref: `insc-arc-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}` };
      }
    } catch (e) { a.err = String(e?.message || e); }
    a.busy = false; drawArcade($("insc-v-inscribe"));
  }
  function drawArcade(box) {
    const a = arcSt;
    const tab = (k, t) => h("button", { class: "insc-mode" + (a.mode === k ? " on" : ""), onclick: () => { a.mode = k; a.quote = null; a.done = null; a.err = ""; drawArcade(box); } }, t);
    const field = (label, el) => h("label", { class: "insc-field" }, h("span", { class: "k" }, label), el);
    const reset = () => { a.quote = null; a.done = null; };
    let body;
    if (a.mode === "file") {
      const input = h("input", { type: "file", onchange: async (e) => {
        const f = e.target.files && e.target.files[0];
        if (!f) return;
        a.file = { name: f.name, type: f.type || "application/octet-stream", bytes: new Uint8Array(await f.arrayBuffer()) };
        reset(); drawArcade(box);
      } });
      body = [field("File", input),
        a.file ? h("p", {}, `${a.file.name}, ${kb(a.file.bytes.length)}, ${a.file.type}: `,
          "an Arcade inscription (its bytes on the ARCADE chain).") : "",
        h("p", { class: "insc-hint" }, "The id is <txid>i<n>, as on the coin chains: /content/<id> and recursion work the same.")];
    } else if (a.mode === "name") {
      body = [field("DNS name", h("input", { type: "text", placeholder: "frog.arcade", value: a.name, oninput: (e) => { a.name = e.target.value; reset(); } })),
        h("p", { class: "insc-hint" }, "Written like a website's name (frog.arcade), not an @handle: one label, then .arcade, ASCII only. The first claim in chain order wins, for good; the name is held by the coin its claim sits on."),
        h("p", { class: "insc-hint" }, NAME_NOTE)];
    } else {
      body = [field("Name (held by this wallet)", h("input", { type: "text", placeholder: "frog.arcade", value: a.site, oninput: (e) => { a.site = e.target.value; reset(); } })),
        field("Pages (JSON: path → {id} | {html} | text)", h("textarea", { rows: 5, placeholder: '{"/": {"id": "<txid>i0"}}', oninput: (e) => { a.pages = e.target.value; reset(); } }, a.pages)),
        field("Chains its pages load from", h("input", { type: "text", value: a.chains, oninput: (e) => { a.chains = e.target.value; reset(); } })),
        h("p", { class: "insc-hint" }, "Put pages up as Files first, then name them here by id. The newest record made by the name's holder is the site.")];
    }
    const q = a.quote?.q;
    const fee = q ? q.fee || 0 : 0;
    const actions = h("div", { class: "row" },
      h("button", { disabled: a.busy, onclick: () => arcAsk(false) }, a.busy && !q ? "Asking…" : "What it costs"),
      q ? h("button", { class: "primary", disabled: a.busy, onclick: () => arcAsk(true) }, `Send for ${arcAmt(fee)}`) : "");
    box.replaceChildren(h("div", { class: "card insc-pad" },
      h("p", {}, h("strong", {}, "ARCADE testnet's own inscriptions. "), "Written on the ARCADE chain itself (docs: .arcade names), not routed to a coin chain."),
      h("div", { class: "insc-modes" }, tab("file", "Files"), tab("name", "DNS name"), tab("site", "Website or app")),
      ...body, actions,
      q ? h("p", { class: "note" }, `It would send ${q.transactions || 1} transaction${Number(q.transactions || 1) === 1 ? "" : "s"} (${kb(q.bytes || 0)}): fee ${arcAmt(q.fee)}${q.locked ? `, and ${arcAmt(q.locked)} stays in the inscription's coin (still yours)` : ""}. Nothing is sent until you press Send.`) : "",
      // The id inscribe answers with: its first transaction's txid (an Arcade inscription's id; <txid>i0 names it too).
      a.done ? h("p", { class: "note ok" }, a.done.txid ? `Sent. Its id is ${a.done.txid}. It shows once its transaction is in a block.` : (a.done.note || "Sent.")) : "",
      a.err ? h("p", { class: "note warn" }, a.err) : ""));
  }

  // (Two draws under way, such as another coin picked and a page asked for at once: the later one is what stays.)
  let drawing = 0;
  async function drawInscribe() {
    const box = $("insc-v-inscribe"), mine = ++drawing;
    if (st.chain === "arctest") { drawArcade(box); return; }
    const have = await chainsHere();
    if (mine !== drawing) return;
    if (!have.length) {
      box.replaceChildren(h("p", { class: "note warn" }, "No chain that takes ord inscriptions from here is installed or borrowed. Add Dogecoin, Pepecoin, DigiByte, Flopcoin, Wojakcoin, Shibacoin, Bellscoin, Luckycoin, Litecoin, Bitcoin or Junkcoin under Chains & Coins."));
      return;
    }
    // The picked coin takes no inscriptions from here (Bitcoin, ARCADE, a chain not installed or borrowed): say so, and offer the ones that do.
    if (!have.includes(st.chain)) {
      box.replaceChildren(h("div", { class: "card insc-pad" },
        h("p", {}, `${pickedName()} takes no inscriptions from here. Pick a coin that does:`),
        h("div", { class: "row" }, ...have.map((k) => h("button", { onclick: () => switchTo(k) }, CHAINS[k])))));
      return;
    }
    const modes = modesOf(st.chain);
    if (!modes.some(([k]) => k === st.mode)) st.mode = "files";
    const modeRow = h("div", { class: "insc-modes" }, ...modes.map(([k, t]) =>
      h("button", { class: "insc-mode" + (st.mode === k ? " on" : ""), onclick: () => { st.mode = k; drawInscribe(); } }, t)));
    const subRow = (cur, list, set) => h("div", { class: "insc-subs" }, ...list.map(([k, t]) =>
      h("button", { class: "insc-subb" + (cur === k ? " on" : ""), onclick: () => { set(k); drawInscribe(); } }, t)));
    const sub = st.mode === "drc20" ? subRow(st.drcSub, [["deploy", "Deploy"], ["mint", "Mint"], ["transfer", "Transfer"]], (k) => { st.drcSub = k; })
      : st.mode === "token" && TOKP[st.chain] ? subRow(st.tokSub, [["deploy", "Deploy"], ["mint", "Mint"], ["transfer", "Transfer"]], (k) => { st.tokSub = k; })
      : st.mode === "dunes" ? subRow(st.duneSub, [["etch", "Etch"], ["mint", "Mint"]], (k) => { st.duneSub = k; }) : "";
    const parts = [modeRow, sub, h("div", { id: "insc-flow" })];
    // Files: the files looked up by their bytes (above, in the flow), then the ones going out, where to, and the cost.
    if (st.mode === "files") {
      const toOn = h("input", { type: "checkbox", id: "insc-to-on", onchange: (e) => { $("insc-to").hidden = !e.target.checked; price(); } });
      const to = h("input", { type: "text", id: "insc-to", hidden: true, placeholder: "An address or @tag on the same chain", onchange: price });
      const toWrap = h("div", {}, to);
      attachBook(to, () => st.chain);
      parts.push(
        h("div", { class: "card insc-pad", id: "insc-send", hidden: !st.files.length },
          h("div", { class: "k" }, "Ready to inscribe"),
          h("p", { class: "insc-hint" }, "Each file becomes one inscription. Named 1, 2, 3 …, they go in number order."),
          h("div", { id: "insc-files", class: "insc-files" }),
          h("div", { class: "insc-two" }, h("label", { class: "insc-check" }, toOn, " Inscribe to another address")),
          toWrap),
        h("div", { class: "card insc-pad closable", id: "insc-review", hidden: true }));
    }
    parts.push(h("p", { id: "insc-help-msg", class: "msg" }), h("p", { id: "insc-msg", class: "msg" }));
    box.replaceChildren(...parts);
    drawFlow(true);
    if (st.mode === "files") { drawFiles(); price(); }
  }

  // The Inscribe view's pages for a chain. DRC-20 and Dunes are Dogecoin's (2026-12-09); the other chains keep the
  // -20 token page of their own format.
  function modesOf(k) {
    const m = [["files", "Files"], ["names", "DNS names"]];
    if (k === "doge") m.push(["drc20", "DRC-20"], ["dunes", "Dunes"]);
    else m.push(["token", "Token"]);
    m.push(["collection", "Collection"], ["site", "Website or app"], ["library", "Library"], ["post", "Post"]);
    return m;
  }
  // Open a page of the Inscribe view (from Start here).
  function goMode(m, subKey) {
    st.mode = m;
    if (m === "drc20" && subKey) st.drcSub = subKey;
    if (m === "dunes" && subKey) st.duneSub = subKey;
    if (m === "token" && subKey) st.tokSub = subKey;
    drawInscribe();
    show("inscribe");
  }
  // A job in hand (or one a closed window left), on this chain: its steps, on the builders' pages.
  function jobPart() {
    if (!hs.job) { const j = loadJob(); if (j && !j.done) hs.job = j; }
    return hs.job && hs.job.chain === st.chain ? [jobCard(hs.job, hs.job.after)] : [];
  }
  // The page's own part (#insc-flow). The builders keep what was typed in their state and are drawn again whenever it
  // changes (`force` false); DRC-20 deploy and mint, Dunes and Names hold their own inputs and are drawn only when the
  // page is opened (`force`).
  function drawFlow(force) {
    const flow = $("insc-flow");
    if (!flow) return;
    const m = st.mode;
    const again = ["files", "collection", "site", "library"].includes(m) || (m === "drc20" && st.drcSub === "transfer") || (m === "token" && st.tokSub !== "mint");
    if (!force && !again) return;
    const kind = KINDS.find((x) => x.k === m);
    let parts = [];
    if (m === "files") parts = fileFlow();
    else if (m === "collection") parts = [...jobPart(), guide(kind), ...collectionFlow()];
    else if (m === "site" || m === "library") parts = [...jobPart(), guide(kind), ...siteFlow(m)];
    else if (m === "token") parts = st.tokSub === "mint" && TOKP[st.chain] ? drcMint(st.chain) : [...jobPart(), guide(kind), ...tokenFlow(st.tokSub)];
    else if (m === "drc20") parts = st.drcSub === "deploy" ? drcDeploy() : st.drcSub === "mint" ? drcMint() : [...jobPart(), ...tokenFlow("transfer")];
    else if (m === "dunes") parts = st.duneSub === "etch" ? duneEtch() : duneMint();
    else if (m === "names") parts = names();
    else if (m === "post") { flow.replaceChildren(h("p", { class: "insc-hint" }, "Loading…")); drawFeed(); return; }
    flow.replaceChildren(...parts);
  }

  // ---- Start here: the Inscribe helper (2026-12-07) ----------------------------------------------------------------
  // "What do you want to put on chain?" Each kind says what it needs and how it is laid out (the matrix way for
  // anything with parts), and every file is looked up on chain by its bytes first (explorer.find_sha): what is already
  // there is used by its id, never inscribed again. One kind of inscription per chain; names, collections, sites,
  // launches and libraries are indexes that read inscriptions (docs/ARCADENAMES.md).
  const KINDS = [
    { k: "file", icon: "🖼", t: "A picture or file", d: "One inscription per file. Checked against the chain first: a file already there is used, not paid for again." },
    { k: "collection", icon: "▦", t: "A collection", d: "Many items from a few parts: one sheet of pictures per trait, a small manifest and an items table. Each item is drawn from the parts, never inscribed as its own picture." },
    { k: "site", icon: "⌂", t: "A website or app", d: "A name, the files as blocks, and one deploy that maps paths to blocks. Blocks already on chain and shared libraries are reused." },
    { k: "name", icon: "🌐", t: "A DNS name", d: "Claim names written like a website's, such as yourname.doge, several at once if you like. The first claim wins. They open in Arcade and other apps that read this chain, and are not internet domains you buy from a registrar. (Your @handle is something else: it's your name on ARCADE.)" },
    { k: "library", icon: "⧉", t: "A library", d: "Code or art many people reuse: inscribed once as a block set (a deploy), mounted by its id by any site. Never inscribed twice." },
    { k: "token", icon: "◎", t: "A token", d: "Deploy, mint or send a token: on Dogecoin a DRC-20 or a Dune, elsewhere the chain's -20 format (prc-20, dgb-20, ltc-20 …)." },
    { k: "post", icon: "✎", t: "A post", d: "A D:// post on the coin's feed (DogeFeed, DigiFeed, PepeFeed, FlopFeed, WojakFeed, ShibaFeed): write, reply, like, tip." },
  ];
  // What each kind not built here yet needs, and how it is laid out, so nobody inscribes it the heavy way meanwhile.
  const GUIDES = {
    collection: [
      ["What you need", "A name, how many items (supply), and the traits: for each trait (background, body, eyes …) its layer pictures, all the same size, transparent where the layers under show through."],
      ["How it is laid out", "Sheet: each trait's layers packed side by side in one picture. Manifest: the sheet's id and each cell's place on it. Items table: per item, one value index per trait. A viewer draws item 7 by stacking its cells from the sheet."],
      ["The footprint", "48 items as one 24 kB sheet and two small JSON files, instead of 48 pictures of 20 kB each (960 kB). Parts already on chain (yours or anyone's) are used by id."],
      ["Then", "A launch (price, per address, who is paid) lets people mint the items, and a name + website shows them."]],
    site: [
      ["What you need", "A name you hold on this chain (or claim one), and the site's folder: index.html and what it loads, linked by relative paths."],
      ["How it is laid out", "Blocks: each file one inscription. Deploy: {\"p\":\"deploy\",\"v\":2,\"name\",\"entry\",\"map\":{path: block id},\"mount\":{prefix: deploy id}}. Served at /site/<chain>/<name>/ by every arcade."],
      ["The footprint", "Only files whose bytes aren't on chain yet are inscribed; a new version is one new deploy plus the changed blocks. Libraries are mounted, not copied."],
      ["Who counts", "A deploy counts when the name's holder made it (or a deploy key the holder added), not because it was sent to the holder's address; at most 64 KiB on a coin chain. A name that changes hands has no site until its new holder deploys; blocks and mounted libraries keep working by id."]],
    library: [
      ["What it is", "A block set: the files (a script, a stylesheet, a sprite sheet, a font) and one deploy that maps their paths. It needs no owner to be used: any site mounts it by its deploy id, pinned, so an update never breaks anyone."],
      ["A name, if you want one", "Claim a name and deploy the library under it, versions as paths (/1.0.0/lib.js), so people can find it and see its versions."],
      ["Reuse first", "Drop the files under A picture or file: each one is looked up by its bytes, and anything already on chain is used by its id."]],
    token: [
      ["What you need", "Deploy: a ticker, the most there will be, the most one mint gives. Mint: the ticker and an amount up to the limit. Send: an inscribed transfer, then sending that inscription."],
      ["How it is laid out", "A text/plain JSON inscription, e.g. {\"p\":\"drc-20\",\"op\":\"deploy\",\"tick\":\"frog\",\"max\":\"21000000\",\"lim\":\"1000\"}."]],
  };
  const shaHex = async (bytes) => {
    if (window.crypto && crypto.subtle) {
      const d = await crypto.subtle.digest("SHA-256", bytes);
      return Array.from(new Uint8Array(d), (b) => b.toString(16).padStart(2, "0")).join("");
    }
    return sha256Plain(bytes);
  };
  // SHA-256 for windows without crypto.subtle (the browser view /ui/ opened over plain http on the LAN).
  function sha256Plain(msg) {
    const K = [0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2];
    const H = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    const l = msg.length, n = ((l + 9 + 63) >> 6) << 6, m = new Uint8Array(n);
    m.set(msg); m[l] = 0x80;
    const dv = new DataView(m.buffer); dv.setUint32(n - 4, l * 8 >>> 0); dv.setUint32(n - 8, Math.floor(l / 0x20000000));
    const w = new Uint32Array(64), r = (x, s) => (x >>> s) | (x << (32 - s));
    for (let o = 0; o < n; o += 64) {
      for (let i = 0; i < 16; i++) w[i] = dv.getUint32(o + i * 4);
      for (let i = 16; i < 64; i++) w[i] = (w[i - 16] + (r(w[i - 15], 7) ^ r(w[i - 15], 18) ^ (w[i - 15] >>> 3)) + w[i - 7] + (r(w[i - 2], 17) ^ r(w[i - 2], 19) ^ (w[i - 2] >>> 10))) >>> 0;
      let [a, b, c, d, e, f, g, hh] = H;
      for (let i = 0; i < 64; i++) {
        const t1 = (hh + (r(e, 6) ^ r(e, 11) ^ r(e, 25)) + ((e & f) ^ (~e & g)) + K[i] + w[i]) >>> 0;
        const t2 = ((r(a, 2) ^ r(a, 13) ^ r(a, 22)) + ((a & b) ^ (a & c) ^ (b & c))) >>> 0;
        hh = g; g = f; f = e; e = (d + t1) >>> 0; d = c; c = b; b = a; a = (t1 + t2) >>> 0;
      }
      [a, b, c, d, e, f, g, hh].forEach((x, i) => { H[i] = (H[i] + x) >>> 0; });
    }
    return H.map((x) => x.toString(16).padStart(8, "0")).join("");
  }
  // explorer.find_sha may be answered by another arcade on the mesh, and its byte check runs there (review of PR 120,
  // M6): a found id is used only when this arcade's own /content/<id> gives bytes with that sha256, read from a chain
  // here or agreed by arcades (X-Arcade-Trust green), never one arcade's word. A mismatch or a failed fetch: not found.
  let contentHttp = null;
  const contentBase = async () => {
    if (contentHttp === null) {
      try { contentHttp = typeof arcadeUrl === "function" ? arcadeUrl((await api("rpc.info")).url.replace(/\/rpc$/, "")) : ""; } catch { contentHttp = ""; }
    }
    return contentHttp;
  };
  async function holdsBytes(id, sha) {
    try {
      const r = await fetch(`${await contentBase()}/content/${encodeURIComponent(String(id))}`, { cache: "no-store" });
      if (!r.ok) return false;
      const trust = r.headers.get("X-Arcade-Trust");
      if (trust && trust !== "green") return false;
      return (await shaHex(new Uint8Array(await r.arrayBuffer()))) === sha;
    } catch { return false; }
  }
  async function findSha(sha) {
    const r = await api("explorer.find_sha", { chain: st.chain, sha256: sha });
    if (r && r.found && !(await holdsBytes(r.id, sha))) return { ...r, found: false, id: null, unchecked: true };
    return r;
  }
  const kb = (n) => n < 1024 ? `${n} bytes` : `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} kB`;
  const hs = { kind: null, files: [], busy: false, running: false, job: null };

  // A picture's size in pixels (for "these look like a set").
  const dims = (pic) => new Promise((ok) => { const i = new Image(); i.onload = () => ok([i.naturalWidth, i.naturalHeight]); i.onerror = () => ok(null); i.src = pic; });
  // A smaller WebP copy of a PNG or JPEG, when it is smaller.
  async function webpOf(f) {
    const [w, hgt] = f.dims || [];
    if (!w) return null;
    const cv = document.createElement("canvas"); cv.width = w; cv.height = hgt;
    const img = new Image(); img.src = f.pic; await img.decode();
    cv.getContext("2d").drawImage(img, 0, 0);
    const url = cv.toDataURL("image/webp", 0.85);
    if (!url.startsWith("data:image/webp")) return null;
    const bytes = Uint8Array.from(atob(url.split(",")[1]), (c) => c.charCodeAt(0));
    return bytes.length < f.bytes.length * 0.9 ? { bytes, pic: url } : null;
  }

  async function look(f) {
    f.state = "checking";
    f.sha = await shaHex(f.bytes);
    try {
      const r = await findSha(f.sha);
      f.found = r.found ? r : null;
      f.checked = r.checked || {};
      f.state = "done";
    } catch (e) { f.state = "error"; f.err = e.message || String(e); }
    f.use = !f.found; // new files go on; files already on chain are used by id unless asked otherwise
  }

  async function helpAdd(list) {
    // The files taken before waiting on the limit (a drop's list is the event's).
    const files = Array.from(list || []);
    const MAX = await loadMax(st.chain);
    for (const file of files) {
      if (file.size > MAX) { say("insc-help-msg", `${file.name} is ${file.size.toLocaleString()} bytes: at most ${MAX.toLocaleString()} a file.`, true); continue; }
      const bytes = new Uint8Array(await file.arrayBuffer());
      const type = typeOf(file.name, file.type);
      const pic = type.startsWith("image/") ? `data:${type};base64,${b64(bytes)}` : null;
      const f = { name: file.name, type, bytes, pic, state: "checking" };
      if (pic && type !== "image/svg+xml") f.dims = await dims(pic);
      if (hs.files.some((x) => x.name === f.name && x.bytes.length === f.bytes.length)) continue;
      hs.files.push(f);
    }
    hs.files = byFive(hs.files);
    drawHelper();
    await Promise.all(hs.files.filter((f) => f.state === "checking").map(look));
    // The same bytes twice in the list: the second is the first.
    const seen = new Set();
    for (const f of hs.files) { if (f.sha && seen.has(f.sha)) { f.dup = true; f.use = false; } else if (f.sha) seen.add(f.sha); }
    drawHelper();
  }

  function fileRow(f) {
    const tile = f.pic ? h("img", { src: f.pic, alt: "" }) : h("span", { class: "insc-tile" }, (f.type.split("/")[1] || "file").slice(0, 5));
    const what = [];
    if (f.state === "checking") what.push(h("span", { class: "insc-hint" }, "Looking for it on chain…"));
    else if (f.state === "error") what.push(h("span", { class: "red" }, `Couldn't look it up here: ${f.err}`));
    else if (f.dup) what.push(h("span", { class: "insc-hint" }, "The same bytes as a file above: not sent twice."));
    else if (f.found) {
      const id = String(f.found.id);
      what.push(h("span", { class: "green" }, `Already on ${pickedName()}${f.found.number != null ? " as #" + Number(f.found.number).toLocaleString() : ""}: use it by its id, it costs nothing.`), " ",
        h("button", { class: "insc-copy", onclick: () => { navigator.clipboard?.writeText(id); say("insc-help-msg", "Copied " + id); } }, "Copy id"), " ",
        h("button", { class: "insc-copy", onclick: () => openExplorer("inscription", id, st.chain) }, "View"), " ",
        h("label", { class: "insc-check" }, h("input", { type: "checkbox", checked: f.use, onchange: (e) => { f.use = e.target.checked; drawHelper(); } }), " inscribe it again anyway"));
    } else {
      const big = f.bytes.length > 100 * 1024;
      what.push(h("span", {}, `New on ${pickedName()}: ${kb(f.bytes.length)}.`));
      if (f.checked && f.checked.done === false && f.checked.end) {
        what.push(h("span", { class: "insc-hint" }, ` (older inscriptions still being checked here: ${Math.floor(100 * (f.checked.upto || 0) / f.checked.end)}%)`));
      }
      if ((f.type === "image/png" || f.type === "image/jpeg") && f.bytes.length > 40 * 1024 && f.dims) {
        what.push(" ", h("button", { class: "insc-copy", onclick: async (e) => {
          e.target.disabled = true; e.target.textContent = "Making it…";
          const w = await webpOf(f);
          if (!w) { e.target.textContent = "WebP isn't smaller"; return; }
          Object.assign(f, { bytes: w.bytes, pic: w.pic, type: "image/webp", name: f.name.replace(/\.(png|jpe?g)$/i, "") + ".webp", state: "checking" });
          drawHelper(); await look(f); drawHelper();
        } }, "Make a smaller WebP copy"));
      } else if (big) what.push(h("span", { class: "insc-hint" }, " Large: every byte is paid for and kept by every node. A smaller copy costs less."));
    }
    const free = hs.files.filter((x) => five(x.name) === null);
    const n = five(f.name), at = hs.files.indexOf(f) + 1;
    const mv = (d) => () => { const m = movedIn(hs.files, f, d); if (m) { hs.files = m; drawHelper(); } };
    return h("div", { class: "insc-file" + (f.found && !f.use ? " insc-reused" : "") }, h("span", { class: "insc-n" }, String(at)), tile,
      h("div", { class: "insc-fname" }, h("div", {}, f.name, n !== null ? h("span", { class: "insc-hint" }, ` · number ${String(n).padStart(5, "0")}`) : ""), h("div", { class: "insc-hint" }, ...what)),
      n === null && free.length > 1 ? h("span", { class: "insc-move" },
        h("button", { class: "insc-x", title: "Move up", disabled: free[0] === f, onclick: mv(-1) }, "↑"),
        h("button", { class: "insc-x", title: "Move down", disabled: free[free.length - 1] === f, onclick: mv(1) }, "↓")) : "",
      h("button", { class: "insc-x", title: "Remove", onclick: () => { hs.files = hs.files.filter((x) => x !== f); drawHelper(); } }, "×"));
  }

  // WebKitGTK (the Linux window) gives a page's own drop handler no files, but a file input takes them: there the input
  // lies over the drop place, unseen, and takes the drop and the click itself.
  const INPUT_DROPS = /AppleWebKit/.test(navigator.userAgent) && /Linux/.test(navigator.userAgent) && !/Chrome|Android/.test(navigator.userAgent);
  const dropPlace = (input, take) => ({ class: "insc-drop", onclick: (e) => { if (e.target !== input) input.click(); },
    ondragover: (e) => { if (!INPUT_DROPS) e.preventDefault(); e.currentTarget.classList.add("over"); }, ondragleave: (e) => e.currentTarget.classList.remove("over"),
    ondrop: (e) => { e.currentTarget.classList.remove("over"); if (INPUT_DROPS) return; e.preventDefault(); take(e.dataTransfer); } });

  function fileFlow() {
    const fileIn = h("input", { type: "file", multiple: true, hidden: !INPUT_DROPS, tabindex: "-1", onchange: (e) => helpAdd(e.target.files) });
    const drop = h("div", { ...dropPlace(fileIn, (d) => helpAdd(d.files)), tabindex: "0", role: "button",
      onkeydown: (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); fileIn.click(); } } },
      h("strong", {}, "1. Drop your files here"), " or click to choose them", h("br"),
      h("span", { class: "insc-hint" }, `Up to ${maxFor(st.chain).toLocaleString()} bytes a file. Each is looked up on ${pickedName()} by its bytes before anything is paid.`), fileIn);
    hs.files = byFive(hs.files);
    const gaps = numberGaps(hs.files.filter((f) => !f.dup));
    const done = hs.files.filter((f) => f.state === "done" && !f.dup);
    const send = done.filter((f) => f.use), reused = done.filter((f) => f.found && !f.use);
    const saved = reused.reduce((a, f) => a + f.bytes.length, 0);
    const sizes = hs.files.filter((f) => f.dims).map((f) => f.dims.join("x"));
    const sameSize = sizes.length >= 4 && sizes.every((s) => s === sizes[0]);
    const parts = [h("div", { class: "card insc-pad" }, drop,
      gaps ? h("p", { class: gaps.ok ? "insc-hint" : "note warn" }, gaps.ok ? `Numbered files go out in number order, ${gaps.range}; any others after them, in the order shown (↑ ↓ to move them).` : gaps.why) : "",
      h("div", { class: "insc-files" }, ...hs.files.map(fileRow)))];
    if (sameSize) parts.push(h("p", { class: "note" }, h("strong", {}, `These ${sizes.length} pictures are all ${sizes[0]}: `),
      "if they are items of a set, a collection is far smaller (one sheet of parts and a table, each item drawn from them). ",
      h("button", { class: "insc-copy", onclick: () => goMode("collection") }, "How a collection is laid out")));
    if (hs.files.length) parts.push(h("div", { class: "card insc-pad" },
      h("div", { class: "k" }, "2. What goes on chain"),
      h("p", {}, send.length ? `${send.length} new file${send.length === 1 ? "" : "s"}, ${kb(send.reduce((a, f) => a + f.bytes.length, 0))}.` : "Nothing new to inscribe.",
        reused.length ? ` ${reused.length} already on chain and used by id (${kb(saved)} not paid for again).` : ""),
      // ARCADE's own inscriptions aren't sent from this tab (the Inscribe view is ord on coin chains): say where.
      !CHAINS[st.chain] && send.length ? h("p", { class: "note" }, `${pickedName()} takes its own Arcade inscriptions from Apps (publish), not from this tab. The lookup above still tells you what is already there.`) : "",
      h("div", { class: "row" },
        h("button", { class: "primary", disabled: !send.length || !CHAINS[st.chain] || hs.files.some((f) => f.state === "checking") || (gaps && !gaps.ok), onclick: () => {
          for (const f of byFive(send)) st.files.push({ name: f.name, type: f.type, bytes: f.bytes, data: b64(f.bytes), pic: f.pic, added: performance.now() + Math.random() });
          hs.files = []; st.confirm = false; drawFlow(); drawFiles(); price();
        } }, "3. Add them to the list below"),
        h("button", { onclick: () => { hs.files = []; drawHelper(); } }, "Clear"))));
    return parts;
  }

  // What a kind needs and how it is laid out, folded under its builder.
  function guide(kind) {
    const g = GUIDES[kind.k] || [];
    return h("details", { class: "card insc-pad insc-guide" },
      h("summary", {}, h("b", {}, `${kind.t}: what it needs and how it is laid out`)),
      ...g.map(([a, b]) => h("div", { class: "insc-guide-row" }, h("b", {}, a), h("p", {}, b))));
  }

  // ---- Builders (2026-12-07): collections, websites/apps, libraries, tokens -----------------------------------------
  // Each one makes a job: inscriptions in order, a later one naming an earlier one's id (a manifest its sheet, a launch
  // its manifest, a deploy its blocks). A step's body is JSON text made by tplOf: where it takes step N's id is kept as
  // a place in the JSON (s.refs), filled once step N has an id, never found by a pattern in the text (review of PR 120,
  // L1: a title or path holding "@@0@@" was replaced). Steps already on chain (found by their bytes) carry their id from
  // the start and are never sent. The job is kept in this browser, so a closed window picks up where it stopped
  // (Resume, after the cost check again); each inscription, once started, finishes in the arcade on its own. A job stops
  // at a step that was stopped or refused (nothing after it is paid for), and a deploy goes out only once this wallet
  // holds its name (review of PR 120, M1/M2).
  const JOBKEY = "arcade.insc.helperjob";
  // A job as this window builds it now (older ones held a check as a function, lost when kept, and @@N@@ in the text).
  const JOBV = 2;
  const DUMMY = "0".repeat(64) + "i0";
  // A coin-chain deploy is read only up to this many bytes (arcade_ledger::ord::protocol_of, sites::DEPLOY_MAX).
  const DEPLOY_MOST = 65536;
  const enc = (t) => new TextEncoder().encode(t);
  const fromB64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
  // Whether the job could be kept in this browser (full or private storage: it can't be resumed after a reload).
  const saveJob = (j) => {
    try { j ? localStorage.setItem(JOBKEY, JSON.stringify(j)) : localStorage.removeItem(JOBKEY); return true; } catch { return false; }
  };
  const keepJob = (j) => { j.unkept = false; j.unkept = !saveJob(j); return !j.unkept; };
  const loadJob = () => { try { return JSON.parse(localStorage.getItem(JOBKEY) || "null"); } catch { return null; } };
  // Step N's id, at a place in a step's JSON body.
  const REF = "\u0000ref";
  const ref = (n) => ({ [REF]: n });
  // {tpl, refs}: the JSON text of `obj` with DUMMY where a ref(n) is, and the place ([key, …], n) of each.
  function tplOf(obj) {
    const refs = [];
    const walk = (v, path) => {
      if (v && typeof v === "object" && Object.prototype.hasOwnProperty.call(v, REF)) { refs.push([path, v[REF]]); return DUMMY; }
      if (Array.isArray(v)) return v.map((x, i) => walk(x, path.concat([i])));
      if (v && typeof v === "object") { const o = {}; for (const k of Object.keys(v)) o[k] = walk(v[k], path.concat([k])); return o; }
      return v;
    };
    const tpl = JSON.stringify(walk(obj, []));
    return { tpl, refs, size: enc(tpl).length };
  }
  // A step's bytes, with earlier ids filled in (or the dummy id of the same length, for a quote).
  function stepBytes(job, s, quote) {
    if (s.data) return fromB64(s.data);
    if (!s.refs || !s.refs.length) return enc(s.tpl);
    const o = JSON.parse(s.tpl);
    for (const [path, n] of s.refs) {
      const id = (job.steps[Number(n)] || {}).id || (quote ? DUMMY : null);
      if (!id || !path.length) throw new Error(`${s.label} needs an earlier step's id first`);
      let t = o;
      for (const k of path.slice(0, -1)) t = t[k];
      t[path[path.length - 1]] = String(id);
    }
    return enc(JSON.stringify(o));
  }
  async function quoteJob(job) {
    let total = 0, fee = 0, bytes = 0, n = 0;
    for (const s of job.steps) {
      if (s.id) continue;
      const b = stepBytes(job, s, true);
      const q = await api("ord.inscribe_estimate", { chain: job.chain, data: b64(b), encoding: "base64", contenttype: s.type, to: s.to || undefined });
      total += Number(q.total || 0); fee += Number(q.fee || 0); bytes += b.length; n++;
    }
    return { total, fee, bytes, n };
  }
  const pause = (ms) => new Promise((r) => setTimeout(r, ms));
  // Stop the job at step s: its reason shown on it, nothing after it sent.
  function stopAt(job, s, why, draw) { s.err = why; s.busy = false; s.wait = false; keepJob(job); draw(); throw new Error(why); }
  // Wait until a block holds sent step s (`whole`: every transaction of it, as a name claim needs before its name is
  // read). A stopped or refused step stops the job; a status that can't be read is asked again later, never passed.
  async function waitStep(job, s, draw, whole) {
    for (;;) {
      let st2 = null;
      try { st2 = await api("ord.inscribe_status", { id: s.id }); s.note = null; } catch (e) { s.note = `its status couldn't be read (${e.message || e}); asking again`; }
      if (st2 && (st2.state === "stopped" || st2.state === "refused")) {
        // Stopped before anything went out: nothing of it is anywhere, so Resume sends it anew.
        const nothing = st2.state === "stopped" && Number(st2.sent || 0) === 0;
        if (nothing) { s.id = null; s.sent = false; }
        stopAt(job, s, `${st2.state === "stopped" ? "Stopped" : "Refused"}${st2.note ? ": " + st2.note : ""} The job stops here: nothing after it is sent.${nothing ? " Resume sends this step again." : " See Jobs."}`, draw);
      }
      if (st2 && (st2.state === "confirmed" || (!whole && Number(st2.in_blocks || 0) >= 1))) break;
      s.wait = true; draw();
      await pause(20000);
    }
    s.wait = false; s.note = null;
  }
  // Why a step can't go out now (null: it can). A claim: its name is still free (when this wallet holds it already, from
  // before a reload, the claim is that one and isn't sent again); a deploy: this wallet holds its name.
  async function stepBlocked(job, s, draw) {
    if (s.check) {
      if (!s.claimName) return "This step's name check can't run: stopped before paying.";
      const ns = await nameState(job.chain, s.claimName);
      if (ns.error) return `${s.claimName} couldn't be checked (${ns.error}): stopped before paying.`;
      if (ns.taken) {
        if (!ns.addr || !ns.id || !(await myAddresses(job.chain)).includes(ns.addr)) return `${s.claimName} was claimed by someone else first: stopped before paying.`;
        s.id = String(ns.id); s.reused = true; s.sent = false;
        return null;
      }
    }
    if (s.holdName) {
      const claim = job.steps.find((x) => x.claimName === s.holdName);
      if (claim && claim.id && claim.sent) await waitStep(job, claim, draw, true);
      // A claim just in a block may take the names index a moment.
      for (let tries = 0; ; tries++) {
        let r;
        try { r = await api("explorer.site", { chain: job.chain, name: s.holdName }); } catch (e) { return `${s.holdName}'s holder couldn't be read here (${e.message || e}): stopped before paying for the deploy.`; }
        const mine = await myAddresses(job.chain);
        if (r.holder && mine.includes(r.holder)) return null;
        if (r.holder || !claim || tries >= 15) return `${s.holdName} is ${r.holder ? "held by " + r.holder : "not held by anyone yet"}, not by this wallet: stopped before paying for the deploy.`;
        s.wait = true; s.note = `waiting for ${s.holdName}'s claim to be read`; draw();
        await pause(20000);
      }
    }
    return null;
  }
  // One step at a time: the next once a block holds the one before's commit (manifest before launch, and no row of
  // waiting transactions past what the network takes); a step naming `whole` waits for those steps wholly in blocks.
  async function runJob(job, draw) {
    if (hs.running) throw new Error("A job is still sending here: wait for it.");
    if (job.v !== JOBV) throw new Error("This job was kept by an older Inscribe tab and can't be resumed safely: Forget it and build it again (what it already sent goes on in the arcade).");
    hs.running = true;
    try {
      for (let i = 0; i < job.steps.length; i++) {
        const s = job.steps[i];
        if (s.id && s.sent) { await waitStep(job, s, draw, false); continue; }
        if (s.id) continue;
        for (const w of s.whole || []) { const ws = job.steps[w]; if (ws && ws.id && ws.sent) await waitStep(job, ws, draw, true); }
        const why = await stepBlocked(job, s, draw);
        s.wait = false; s.note = null;
        if (why) stopAt(job, s, why, draw);
        if (s.id) { keepJob(job); draw(); continue; } // a claim this wallet holds already
        s.err = null; s.busy = true; draw();
        try {
          const b = stepBytes(job, s, false);
          const r = await api("ord.inscribe", { chain: job.chain, data: b64(b), encoding: "base64", contenttype: s.type, to: s.to || undefined, name: s.label });
          s.id = r.id; s.sent = true; s.busy = false;
          keepJob(job); draw();
          i--; // wait for its commit before the next
        } catch (e) { s.busy = false; s.err = e.message || String(e); keepJob(job); draw(); throw e; }
      }
      job.done = true; keepJob(job); draw();
    } finally { hs.running = false; }
  }
  function jobCard(job, after) {
    const box = h("div", { class: "card insc-pad", id: "insc-job" });
    const rv = h("div", {});
    rv.hidden = true;
    const draw = () => {
      const left = job.steps.filter((s) => !s.id).length;
      box.replaceChildren(
        h("div", { class: "k" }, job.title),
        job.unkept ? h("p", { class: "note warn" }, "This browser couldn't keep this job (its storage is full or private): keep this window open until every step has gone out, it can't be resumed after a reload.") : "",
        h("ol", { class: "insc-steps" }, ...job.steps.map((s) => h("li", { class: s.err ? "bad" : s.id ? "ok" : s.busy ? "busy" : "" },
          h("b", {}, s.label), " ",
          s.reused ? h("span", { class: "green" }, "already on chain, used by id") :
          s.again && !s.id && !s.busy && !s.err && !s.wait ? h("span", { class: "insc-hint" }, `on chain already; a new copy · ${kb(s.size || 0)} · waiting its turn`) :
          s.err ? h("span", { class: "red" }, s.err) :
          s.id ? h("span", {}, s.wait ? "sent; waiting for a block before the next…" : "sent", " ", h("code", {}, String(s.id).slice(0, 12) + "…"), s.note ? h("span", { class: "insc-hint" }, ` (${s.note})`) : "") :
          s.busy ? h("span", { class: "insc-hint" }, "sending…") :
          s.wait ? h("span", { class: "insc-hint" }, s.note || "waiting…") :
          h("span", { class: "insc-hint" }, `${s.size ? kb(s.size) + " · " : ""}waiting its turn`)))),
        job.done ? h("div", {}, h("p", { class: "green" }, "Every step has gone out. Each one finishes on its own in the arcade (Jobs shows them)."), after ? after(job) : "",
          h("button", { onclick: () => { saveJob(null); hs.job = null; drawHelper(); } }, "Close"))
          : h("div", { class: "row" },
              // Start or Resume: the cost and the mainnet warning first, every time (a kept job is checked again).
              h("button", { class: "primary", disabled: hs.running, onclick: () => { rv.hidden = false; reviewJob(job, rv, draw); } }, hs.running ? "Sending…" : left === job.steps.length ? "Start" : "Resume"),
              hs.running ? "" : h("button", { onclick: () => { if (confirm("Forget this job here? Inscriptions already sent go on in the arcade.")) { saveJob(null); hs.job = null; drawHelper(); } } }, "Forget it")),
        rv);
    };
    draw();
    return box;
  }
  // A step already on chain by its bytes: used by its id, or (again) inscribed as a new copy. Only before the job has
  // sent anything: a later step may already name the id on chain.
  const canAgain = (s) => !!(s.found && s.data);
  const jobStarted = (job) => job.steps.some((s) => s.sent);
  function setAgain(s, on) {
    if (!canAgain(s) || s.sent) return;
    s.again = !!on; s.id = on ? null : s.found; s.reused = !on;
  }
  // The check's list of steps already on chain, each with its "inscribe again" box (and one for all of them).
  function againPart(job, redo) {
    const found = job.steps.filter(canAgain);
    if (!found.length) return "";
    const locked = jobStarted(job) || hs.running;
    const all = found.every((s) => s.again);
    const flip = (on, list) => { for (const s of list) setAgain(s, on); redo(); };
    const row = (s) => h("li", {}, h("b", {}, s.label), " ",
      s.again ? h("span", {}, "a new copy is inscribed; the one on chain is ") : h("span", { class: "green" }, `on chain${s.number != null ? " as #" + Number(s.number).toLocaleString() : ""}, used by id `),
      h("code", {}, String(s.found).slice(0, 12) + "…"), " ",
      h("label", { class: "insc-check" }, h("input", { type: "checkbox", checked: !!s.again, disabled: locked, onchange: (e) => flip(e.target.checked, [s]) }), " inscribe again"));
    return h("div", { class: "insc-again" },
      h("div", { class: "k" }, "Already on chain"),
      h("p", { class: "insc-hint" }, "These are on chain already, byte for byte. Using one by its id costs nothing, but it stays where it is (whoever holds it). Inscribing it again makes a new copy of your own, at your address, and costs its fee."),
      found.length > 1 ? h("label", { class: "insc-check" }, h("input", { type: "checkbox", checked: all, disabled: locked, onchange: (e) => flip(e.target.checked, found) }), ` inscribe all ${found.length} again`) : "",
      h("ul", { class: "insc-steps" }, ...found.map(row)),
      locked ? h("p", { class: "insc-hint" }, "This job has started: what it uses can't change now.") : "");
  }
  // Review a job (cost, what's reused, the mainnet warning), then save it and show its steps. `changed` redraws a
  // job card around the check when the steps it uses change.
  async function reviewJob(job, mount, changed) {
    mount.replaceChildren(h("p", { class: "insc-hint" }, "Working out the cost…"));
    try {
      job.v = job.v || JOBV;
      // The page it was built on, so Start here can open it again.
      if (!job.kind) { job.kind = st.mode; job.sub = st.mode === "drc20" ? st.drcSub : st.mode === "token" ? st.tokSub : undefined; }
      if (job.v !== JOBV) throw new Error("This job was kept by an older Inscribe tab and can't be resumed safely: Forget it and build it again (what it already sent goes on in the arcade).");
      const q = await quoteJob(job);
      const f = await freeOf(job.chain);
      const reused = job.steps.filter((s) => s.reused);
      const again = job.steps.filter((s) => s.again && !s.sent);
      const redo = () => { if (changed) changed(); reviewJob(job, mount, changed); };
      // Short only when the whole wallet is known; a part known and too small can't tell (more may be there).
      const short = !!f && f.all && f.sum < q.total;
      const unsure = !!f && !f.all && f.sum < q.total;
      const real = realCoins(job.chain);
      mount.replaceChildren(
        h("div", { class: "k" }, "Check"),
        real ? h("p", { class: "note warn" }, h("strong", {}, `${CHAINS[job.chain]} is a mainnet: this spends real ${unit(job.chain)}, and every inscription is permanent.`)) : "",
        h("table", { class: "insc-cost" },
          h("tr", {}, h("td", {}, "Inscriptions to send"), h("td", {}, String(q.n))),
          h("tr", {}, h("td", {}, "New bytes"), h("td", {}, kb(q.bytes))),
          reused.length ? h("tr", {}, h("td", {}, "Already on chain (used by id)"), h("td", {}, `${reused.length} · ${kb(reused.reduce((a, s) => a + (s.size || 0), 0))} not paid again`)) : "",
          again.length ? h("tr", {}, h("td", {}, "On chain, inscribed again"), h("td", {}, `${again.length} · ${kb(again.reduce((a, s) => a + (s.size || 0), 0))}`)) : "",
          h("tr", {}, h("td", {}, "Network fees"), h("td", {}, coins(q.fee, job.chain))),
          h("tr", {}, h("td", {}, "Total"), h("td", {}, coins(q.total, job.chain))),
          f ? h("tr", {}, h("td", {}, "In your wallet"), h("td", {}, freeText(f, job.chain))) : ""),
        againPart(job, redo),
        job.extra ? h("p", { class: "insc-hint" }, job.extra) : "",
        short ? h("p", { class: "note warn" }, `Not enough ${unit(job.chain)}: ${coins(q.total - f.sum, job.chain)} more is needed.`) : "",
        unsure ? cantTell(f, job.chain) : "",
        h("div", { class: "row" }, h("button", { class: "primary", disabled: short, onclick: () => {
          // One job at a time: one still sending would keep saving itself over this one.
          if (hs.running) { say("insc-help-msg", "A job is still sending here: wait for it to finish (or for its step to stop) first.", true); return; }
          hs.job = job; keepJob(job); drawHelper();
          runJob(job, () => { const b = $("insc-job"); if (b) b.replaceWith(jobCard(job, job.after)); }).catch((e) => say("insc-help-msg", e.message, true));
        } }, `Yes, inscribe ${q.n} on ${CHAINS[job.chain]} for ${coins(q.total, job.chain)}${real ? " (real coins)" : ""}`)));
    } catch (e) { mount.replaceChildren(h("p", { class: "msg bad" }, e.message || String(e))); }
  }
  // A file as a step: looked up by its bytes first (used by id when it is on chain). Its bytes are kept either way, so
  // the check can have it inscribed again instead (s.found: the id on chain; s.again: a new copy is sent).
  async function fileStep(label, type, bytes, to) {
    const sha = await shaHex(bytes);
    let found = null;
    try { const r = await findSha(sha); if (r.found) found = r; } catch { /* lookup not here */ }
    return found ? { label, type, data: b64(bytes), id: String(found.id), found: String(found.id), number: found.number, reused: true, size: bytes.length, sha, to }
      : { label, type, data: b64(bytes), size: bytes.length, sha, to };
  }
  const myAddresses = async (k) => { try { return (await api("wallet.keys", { chain: k })).map((x) => x.address).filter(Boolean); } catch { return []; } };
  const notHere = () => h("p", { class: "note" }, `${pickedName()} takes its Arcade inscriptions from Apps (publish). Pick a coin chain (Dogecoin, Pepecoin, DigiByte, Litecoin …) at the top to build here.`);
  const field = (label, input, hint) => h("label", { class: "insc-field" }, h("span", { class: "k" }, label), input, hint ? h("span", { class: "insc-hint" }, hint) : "");

  // ---- A collection, the matrix way (sitekit/matrix.py, docs/MATRIX.md) ----
  // One SVG sheet: row r is layer r, column c its trait c, each cell the pictures' size; rasters inside as data: URIs.
  // Manifest {"p":"matrix","v":1,title,cell,sheet,cols,sha256,supply,layers:[{name,traits}]}; items table
  // {"p":"matrix-items","v":1,"c":manifest,"t":[[trait per layer, -1 for none], …]}; a launch lets people mint them.
  const col = { title: "", supply: 24, seed: "", layers: [], launch: false, price: "", per: "3", pay: "" };
  const esc2 = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
  function prefixIds(svg, pre) {
    const ids = [...new Set([...svg.matchAll(/\bid="([^"]+)"/g)].map((m) => m[1]))].sort((a, b) => b.length - a.length);
    for (const i of ids) {
      const q = i.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      svg = svg.replace(new RegExp(`\\bid="${q}"`, "g"), `id="${pre}${i}"`).replace(new RegExp(`url\\(#${q}\\)`, "g"), `url(#${pre}${i})`).replace(new RegExp(`href="#${q}"`, "g"), `href="#${pre}${i}"`);
    }
    return svg;
  }
  function svgCell(text, x, y, w, hh, pre, name) {
    const m = text.match(/<svg\b([^>]*)>([\s\S]*)<\/svg>/);
    if (!m) throw new Error(`${name}: not an SVG`);
    const vb = m[1].match(/viewBox="([^"]+)"/);
    let box = vb && vb[1];
    if (!box) {
      const sw = m[1].match(/width="([\d.]+)/), sh = m[1].match(/height="([\d.]+)/);
      if (!sw || !sh) throw new Error(`${name}: give the SVG a viewBox (or width and height)`);
      box = `0 0 ${sw[1]} ${sh[1]}`;
    }
    return `<svg x="${x}" y="${y}" width="${w}" height="${hh}" viewBox="${box}">${prefixIds(m[2].replace(/<!--[\s\S]*?-->/g, "").trim(), pre)}</svg>`;
  }
  function buildSheet() {
    const L = col.layers;
    const [w, hh] = col.cell;
    const cols = Math.max(...L.map((l) => l.traits.length));
    const out = [`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${cols * w} ${L.length * hh}" width="${cols * w}" height="${L.length * hh}">`];
    L.forEach((l, r) => l.traits.forEach((t, c) => {
      const x = c * w, y = r * hh;
      out.push(`<view id="${esc2(l.name)}.${esc2(t.name)}" viewBox="${x} ${y} ${w} ${hh}"/>`);
      if (t.type === "image/svg+xml") out.push(svgCell(new TextDecoder().decode(t.bytes), x, y, w, hh, `r${r}c${c}-`, t.name));
      else out.push(`<image x="${x}" y="${y}" width="${w}" height="${hh}" href="data:${t.type};base64,${b64(t.bytes)}"/>`);
    }));
    out.push("</svg>");
    return { bytes: enc(out.join("\n")), cols };
  }
  // A small seeded generator (the same items for the same seed), and the items: distinct, none all-empty.
  function rng(seed) {
    let h0 = 1779033703 ^ seed.length;
    for (let i = 0; i < seed.length; i++) { h0 = Math.imul(h0 ^ seed.charCodeAt(i), 3432918353); h0 = (h0 << 13) | (h0 >>> 19); }
    let a = h0 >>> 0;
    return () => { a |= 0; a = (a + 0x6D2B79F5) | 0; let t = Math.imul(a ^ (a >>> 15), 1 | a); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
  }
  function makeItems() {
    const r = rng(col.seed || col.title || "1"), seen = new Set(), out = [];
    const max = col.layers.reduce((a, l) => a * (l.traits.length + (l.optional ? 1 : 0)), 1);
    if (col.supply > max - (col.layers.every((l) => l.optional) ? 1 : 0)) throw new Error(`Only ${max} different items can be made from these traits: add traits or lower the supply.`);
    let tries = 0;
    while (out.length < col.supply) {
      if (++tries > col.supply * 500) throw new Error(`Only ${out.length} different items came out of ${col.supply}: add traits or lower the supply.`);
      const t = col.layers.map((l) => (l.optional && r() < l.optional ? -1 : Math.floor(r() * l.traits.length)));
      const k = t.join(",");
      if (t.every((i) => i < 0) || seen.has(k)) continue;
      seen.add(k); out.push(t);
    }
    return out;
  }
  // An item drawn as it will be: the sheet once, cropped per layer (sheet as a data: URL here; on chain, /content/<id>).
  function itemPic(sheetUrl, t, cols) {
    const [w, hh] = col.cell;
    const parts = t.map((c, r) => (c < 0 ? "" : `<svg viewBox="${c * w} ${r * hh} ${w} ${hh}"><use href="#s"/></svg>`)).join("");
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${w} ${hh}"><defs><image id="s" href="${sheetUrl}" width="${cols * w}" height="${col.layers.length * hh}"/></defs>${parts}</svg>`;
    return "data:image/svg+xml;base64," + b64(enc(svg));
  }
  async function addTraits(layer, files) {
    for (const f of Array.from(files || [])) {
      const type = typeOf(f.name, f.type);
      if (!type.startsWith("image/")) continue;
      const bytes = new Uint8Array(await f.arrayBuffer());
      const pic = `data:${type};base64,${b64(bytes)}`;
      const d = type === "image/svg+xml" ? null : await dims(pic);
      if (!col.cell && d) col.cell = d;
      if (!col.cell && type === "image/svg+xml") {
        const vb = new TextDecoder().decode(bytes.slice(0, 2000)).match(/viewBox="\s*[\d.-]+[\s,]+[\d.-]+[\s,]+([\d.]+)[\s,]+([\d.]+)/);
        if (vb) col.cell = [Math.round(Number(vb[1])), Math.round(Number(vb[2]))];
      }
      layer.traits.push({ name: f.name.replace(/\.[^.]+$/, ""), type, bytes, pic, dims: d });
    }
    drawHelper();
  }
  function collectionFlow() {
    if (!CHAINS[st.chain]) return [notHere()];
    const parts = [];
    const title = h("input", { type: "text", value: col.title, placeholder: "Pond Frogs", oninput: (e) => { col.title = e.target.value; } });
    const supply = h("input", { type: "number", min: "1", max: "10000", value: String(col.supply), onchange: (e) => { col.supply = Math.max(1, Number(e.target.value) || 1); drawHelper(); } });
    const seed = h("input", { type: "text", value: col.seed, placeholder: "any word: the same word, the same items", onchange: (e) => { col.seed = e.target.value; drawHelper(); } });
    parts.push(h("div", { class: "card insc-pad" }, h("div", { class: "k" }, "1. The collection"),
      h("div", { class: "insc-grid2" }, field("Title", title), field("Supply (items)", supply), field("Seed", seed, "Picks each item's traits; change it for another mix."))));
    const layerCards = col.layers.map((l, i) => {
      const fin = h("input", { type: "file", multiple: true, accept: "image/*", hidden: true, onchange: (e) => addTraits(l, e.target.files) });
      const sizes = new Set(l.traits.filter((t) => t.dims).map((t) => t.dims.join("x")));
      return h("div", { class: "insc-layer" },
        h("div", { class: "row" },
          h("b", {}, `${i + 1}. `), h("input", { type: "text", value: l.name, oninput: (e) => { l.name = e.target.value.trim() || l.name; } }),
          h("label", { class: "insc-check" }, "sometimes empty ", h("input", { type: "number", min: "0", max: "90", value: String(Math.round((l.optional || 0) * 100)), style: "width:4em", onchange: (e) => { l.optional = Math.min(0.9, Math.max(0, Number(e.target.value) / 100)); } }), "%"),
          h("button", { class: "insc-copy", disabled: i === 0, onclick: () => { [col.layers[i - 1], col.layers[i]] = [col.layers[i], col.layers[i - 1]]; drawHelper(); } }, "↑"),
          h("button", { class: "insc-copy", disabled: i === col.layers.length - 1, onclick: () => { [col.layers[i + 1], col.layers[i]] = [col.layers[i], col.layers[i + 1]]; drawHelper(); } }, "↓"),
          h("button", { class: "insc-x", title: "Remove the layer", onclick: () => { col.layers.splice(i, 1); drawHelper(); } }, "×")),
        h("div", { class: "insc-traits" }, ...l.traits.map((t, k) => h("span", { class: "insc-trait", title: t.name },
          h("img", { src: t.pic, alt: t.name }), h("span", {}, t.name),
          h("button", { class: "insc-x", onclick: () => { l.traits.splice(k, 1); drawHelper(); } }, "×"))),
          h("button", { class: "insc-copy", onclick: () => fin.click() }, "+ pictures"), fin),
        sizes.size > 1 ? h("p", { class: "red" }, "These pictures aren't all one size: every trait must be drawn on the same cell.") : "");
    });
    parts.push(h("div", { class: "card insc-pad" }, h("div", { class: "k" }, "2. Layers, bottom first"),
      h("p", { class: "insc-hint" }, "Each layer is one trait kind (background, body, eyes, hat …); its pictures are its traits, named by their file names, all the same size, transparent where the layers under show through."),
      ...layerCards,
      h("button", { onclick: () => { col.layers.push({ name: ["background", "body", "eyes", "mouth", "hat"][col.layers.length] || `layer${col.layers.length + 1}`, traits: [], optional: 0 }); drawHelper(); } }, "+ Add a layer")));
    const ready = col.layers.length && col.layers.every((l) => l.traits.length) && col.title.trim() && col.cell;
    if (!ready) { parts.push(h("p", { class: "insc-hint" }, "Add a title and at least one layer with pictures to see the items.")); return parts; }
    let sheet, items;
    try { sheet = buildSheet(); items = makeItems(); } catch (e) { parts.push(h("p", { class: "note warn" }, e.message)); return parts; }
    const sheetUrl = "data:image/svg+xml;base64," + b64(sheet.bytes);
    // The sha256 is the sheet's (64 hex digits, as long as the "0" × 64 the size is worked out with).
    const manifestObj = (sheetId, sha) => ({ p: "matrix", v: 1, title: col.title.trim(), cell: col.cell, sheet: sheetId, cols: sheet.cols, sha256: sha, supply: items.length, layers: col.layers.map((l) => ({ name: l.name, traits: l.traits.map((t) => t.name) })) });
    const tableObj = (mId) => ({ p: "matrix-items", v: 1, c: mId, t: items });
    const manifestTxt = (sheetId) => JSON.stringify(manifestObj(sheetId, "0".repeat(64)));
    const tableTxt = (mId) => JSON.stringify(tableObj(mId));
    const one = col.layers.reduce((a, l) => a + l.traits.reduce((x, t) => x + t.bytes.length, 0) / l.traits.length, 0);
    const total = sheet.bytes.length + manifestTxt(DUMMY).length + tableTxt(DUMMY).length;
    parts.push(h("div", { class: "card insc-pad" }, h("div", { class: "k" }, `3. ${items.length} items, drawn from the parts`),
      h("div", { class: "insc-items" }, ...items.slice(0, 24).map((t, n) => h("figure", {}, h("img", { src: itemPic(sheetUrl, t, sheet.cols), alt: "" }), h("figcaption", {}, `#${n + 1}`)))),
      h("p", {}, h("strong", {}, `On chain: ${kb(total)}`), ` (one ${kb(sheet.bytes.length)} sheet, the manifest and the items table) instead of about ${kb(Math.round(one * items.length))} as ${items.length} separate pictures.`)));
    // The launch.
    const unitK = unit(st.chain);
    parts.push(h("div", { class: "card insc-pad" }, h("div", { class: "k" }, "4. A launch (optional)"),
      h("label", { class: "insc-check" }, h("input", { type: "checkbox", checked: col.launch, onchange: (e) => { col.launch = e.target.checked; drawHelper(); } }), " Let people mint these items"),
      col.launch ? h("div", { class: "insc-grid2" },
        field(`Price (${unitK})`, h("input", { type: "text", value: col.price, placeholder: "0.5", oninput: (e) => { col.price = e.target.value; } })),
        field("Most per address", h("input", { type: "number", min: "1", value: col.per, oninput: (e) => { col.per = e.target.value; } })),
        field("Paid to", h("input", { type: "text", value: col.pay, placeholder: "this wallet's address", oninput: (e) => { col.pay = e.target.value; } }), "Leave empty to be paid at this wallet.")) : ""));
    const rev = h("div", { class: "card insc-pad closable" });
    parts.push(h("div", { class: "row" }, h("button", { class: "primary", onclick: async () => {
      const chain = st.chain;
      const price = col.launch ? Math.round(Number(col.price) * 1e8) : 0;
      if (col.launch && !(price > 0)) { say("insc-help-msg", "Give the launch a price.", true); return; }
      let pay = col.pay.trim();
      if (col.launch && !pay) pay = (await myAddresses(chain))[0] || "";
      if (col.launch && !pay) { say("insc-help-msg", "No address in this wallet to be paid at.", true); return; }
      const sheetSha = await shaHex(sheet.bytes);
      const s0 = await fileStep("Sheet (every trait once)", "image/svg+xml", sheet.bytes);
      const steps = [s0,
        { label: "Manifest", type: "application/json", ...tplOf(manifestObj(ref(0), sheetSha)) },
        { label: `Items table (${items.length})`, type: "application/json", ...tplOf(tableObj(ref(1))) }];
      if (col.launch) {
        const lb = { p: "launch", v: 1, c: ref(1), items: ref(2), supply: items.length, price, pay };
        if (Number(col.per) > 0) lb.per = Number(col.per);
        // A launch counts only after its manifest: the manifest wholly in a block first.
        steps.push({ label: "Launch", type: "application/json", ...tplOf(lb), whole: [1] });
      }
      const job = { v: JOBV, chain, title: `${col.title.trim()} on ${CHAINS[chain]}`, steps,
        extra: col.launch ? "The launch goes out after the manifest is in a block (a launch counts only after its manifest). People mint from the Browser's Mint panel once a name's site shows it." : "",
        after: null };
      rev.hidden = false;
      reviewJob(job, rev);
    } }, "5. Check the cost")), rev);
    rev.hidden = true;
    return parts;
  }

  // ---- A website or app, and a library: blocks + one deploy (docs/ARCADENAMES.md) ----
  const site = { kind: "site", name: "", files: [], entry: "/index.html", mounts: [], title: "", version: "", license: "", about: "", state: null, shelf: null, legacy: false, lid: "", lstate: null };
  // A website already on chain (one self-contained HTML inscription) linked to a name: the deploy maps /index.html to
  // its id; nothing of it is inscribed again. Any inscription may be linked (the site rules ask only that the deploy's
  // maker holds the name), so the check is that it is there and is HTML; who holds it is shown, not required.
  async function checkLegacy() {
    const raw = site.lid.trim().replace(/^#/, "");
    site.lstate = null;
    if (!raw) return drawHelper();
    const id = /^[0-9a-fA-F]{64}$/.test(raw) ? raw.toLowerCase() + "i0" : raw;
    site.lstate = { checking: true };
    drawHelper();
    try {
      const v = await api("explorer.inscription", { chain: st.chain, id });
      // An HTML page: by its content type (text/html, any parameters, any case) or by how the arcade read it.
      const ct = String(v.ct || v.content_type || (v.content && v.content.type) || "");
      const html = /^\s*text\/html\b/i.test(ct) || (v.content && v.content.kind === "html");
      if (!html) { site.lstate = { bad: `${v.id || id} is ${ct ? `"${ct}"` : "of a type this arcade couldn't read"}, not an HTML page.` }; return drawHelper(); }
      // No sha256 for it: the inscription id already pins its content, which can't change on chain.
      const mine = (await myAddresses(st.chain)).includes(v.owner);
      site.lstate = { ok: true, id: String(v.id), n: v.n, size: Number(v.size || 0), owner: v.owner || "", tag: v.owner_tag, mine };
    } catch (e) { site.lstate = { bad: `Couldn't find ${id} on ${pickedName()}: ${e.message || e}` }; }
    drawHelper();
  }
  async function readEntry(entry, path, out) {
    if (entry.isFile) {
      const f = await new Promise((ok, no) => entry.file(ok, no));
      out.push({ f, path: path + f.name });
    } else if (entry.isDirectory) {
      const r = entry.createReader();
      for (;;) {
        const batch = await new Promise((ok, no) => r.readEntries(ok, no));
        if (!batch.length) break;
        for (const e of batch) await readEntry(e, path + entry.name + "/", out);
      }
    }
  }
  async function addSiteFiles(list) {
    // Paths relative to the folder dropped (its own name taken off).
    const strip = (p) => { const parts = p.split("/").filter(Boolean); return "/" + (parts.length > 1 ? parts.slice(1) : parts).join("/"); };
    const MAX = await loadMax(st.chain);
    for (const { f, path } of list) {
      if (f.size > MAX) { say("insc-help-msg", `${path}: ${f.size.toLocaleString()} bytes, more than ${MAX.toLocaleString()} a block.`, true); continue; }
      if (/(^|\/)\.[^/]/.test(path)) continue; // .git, .DS_Store …
      const bytes = new Uint8Array(await f.arrayBuffer());
      const p = strip(path).toLowerCase();
      site.files = site.files.filter((x) => x.path !== p);
      site.files.push({ path: p, type: typeOf(f.name, f.type), bytes, state: "checking" });
    }
    if (site.files.some((x) => x.path === "/index.html")) site.entry = "/index.html";
    drawHelper();
    await lookSite();
  }
  // Each file looked up by its bytes on the chain picked now. (Another one picked meanwhile looks again: siteMoved.)
  async function lookSite() {
    const chain = st.chain;
    await Promise.all(site.files.filter((x) => x.state === "checking").map(async (x) => {
      x.sha = await shaHex(x.bytes);
      let found = null;
      try { const r = await findSha(x.sha); found = r.found ? String(r.id) : null; } catch { /* lookup not here */ }
      if (st.chain === chain) { x.found = found; x.state = "done"; }
    }));
    drawHelper();
  }
  // Another coin picked: an id, a name's holder and a library found on the one before mean nothing here (a deploy naming
  // them would be paid for and show nothing). The files are kept, and looked up again.
  function siteMoved() {
    Object.assign(site, { state: null, prev: null, lstate: null, mounts: [], shelf: null });
    for (const x of site.files) { x.found = null; x.state = "checking"; }
    if (site.files.length) lookSite();
  }
  // Asked for with the Check button (or Enter), not while the name is being typed: half a name was looked up, and the page
  // drawn again under the typing.
  async function checkSiteName() {
    const n = site.name.trim().toLowerCase(), chain = st.chain;
    site.state = null;
    if (!n) return drawHelper();
    if (!nameOk(n)) { site.state = { bad: `${n} isn't a name the DNS names index takes.` }; return drawHelper(); }
    const asked = site.state = { checking: true };
    drawHelper();
    const s = await nameState(chain, n);
    // Typed on, or another chain picked, while this was asked: not the answer for what is there now.
    if (site.state !== asked || st.chain !== chain) return;
    if (s.error) site.state = { bad: `Couldn't check ${n}: ${s.error}` };
    else if (!s.taken) site.state = { free: true };
    else {
      const mine = await myAddresses(chain);
      let holder = null, prev = null;
      try { const r = await api("explorer.site", { chain, name: n }); holder = r.holder || null; prev = r.site?.id || null; } catch { /* sites not read here */ }
      if (site.state !== asked || st.chain !== chain) return;
      site.prev = prev;
      site.state = holder && mine.includes(holder) ? { mine: true, holder } : { bad: `${n} is held by ${s.owner || holder || "someone else"}.` };
    }
    drawHelper();
  }
  function siteFlow(kind) {
    if (!CHAINS[st.chain]) return [notHere()];
    if (site.kind !== kind) Object.assign(site, { kind, files: [], mounts: [], state: null, name: "", legacy: false, lid: "", lstate: null, kiko: false });
    const lib = kind === "library";
    const parts = [];
    // Filled in by Kiko (fill, below): said above everything, for the coin picked now, while her files are here.
    if (site.kiko && site.files.length) parts.push(h("p", { class: "note", id: "insc-kiko-note" }, `Kiko filled this page in. Look at the name and the files, then press 4. Check the cost. ${CHAINS[st.chain]} ${realCoins(st.chain) ? "is real money" : "coins are test coins, with no price"}. Nothing is paid until you press Yes there.`));
    // 1. Name.
    const nm = h("input", { type: "text", value: site.name, placeholder: lib ? "optional, e.g. three.dgb" : `yours.${endingsOf(st.chain)[0]}`,
      onkeydown: (e) => { if (e.key === "Enter") { e.preventDefault(); checkSiteName(); } },
      // An edit after Check clears its answer: nothing is sent for a name that wasn't checked.
      oninput: (e) => { site.name = e.target.value; site.state = null; nsay.replaceChildren(...nameSays()); cost.disabled = !can(); } });
    const ns = site.state;
    const nsay = h("div", {});
    const nameSays = () => {
      const x = site.state, n = site.name.trim().toLowerCase();
      return [x?.checking ? h("p", { class: "insc-hint" }, `Checking ${n}…`) : x?.bad ? h("p", { class: "red" }, x.bad) : x?.free ? h("p", { class: "green" }, `${n} is free: it is claimed as the first step.`)
        : x?.mine ? h("p", { class: "green" }, "You hold it: the deploy goes to the address holding it.") : n ? h("p", { class: "insc-hint" }, "Press Check when the whole name is typed.") : ""];
    };
    nsay.replaceChildren(...nameSays());
    const nrow = h("span", { class: "insc-ask" }, nm, h("button", { type: "button", disabled: !!ns?.checking, onclick: checkSiteName }, "Check"));
    parts.push(h("div", { class: "card insc-pad" }, h("div", { class: "k" }, lib ? "1. What it is" : "1. The name"),
      lib ? h("div", { class: "insc-grid2" },
        field("Title", h("input", { type: "text", value: site.title, placeholder: "three.js", oninput: (e) => { site.title = e.target.value; } })),
        field("Version", h("input", { type: "text", value: site.version, placeholder: "1.0.0", oninput: (e) => { site.version = e.target.value.trim(); } }), "Its files go under /<version>/, so later versions sit beside it."),
        field("License", h("input", { type: "text", value: site.license, placeholder: "MIT", oninput: (e) => { site.license = e.target.value; } })),
        field("Name (optional)", nrow, "Without a name it is used by its deploy id; with one, people find it by name.")) : field("Name", nrow),
      nsay));
    // 2. Files.
    const dirIn = h("input", { type: "file", multiple: true, hidden: !INPUT_DROPS, tabindex: "-1", webkitdirectory: true, onchange: (e) => addSiteFiles(Array.from(e.target.files).map((f) => ({ f, path: f.webkitRelativePath || f.name }))) });
    const drop = h("div", { ...dropPlace(dirIn, async (d) => {
        // (All of them before waiting: a drop's list is the event's.)
        const out = [], all = Array.from(d.items || []).map((it) => it.webkitGetAsEntry && it.webkitGetAsEntry());
        for (const en of all) if (en) await readEntry(en, "", out);
        addSiteFiles(out);
      }), tabindex: "0", role: "button" }, h("strong", {}, "2. Drop the folder here"), " or click to choose it", h("br"),
      h("span", { class: "insc-hint" }, "Pages link to each other by relative paths. Every file is looked up by its bytes: what's already on chain is used, not inscribed again."), dirIn);
    const done = site.files.filter((x) => x.state === "done");
    const fresh = done.filter((x) => !x.found), reused = done.filter((x) => x.found);
    // 2. The files: a folder dropped, or (a website) one already on chain, linked by its id.
    const linked = !lib && site.legacy;
    const head2 = h("div", {}, h("div", { class: "k" }, "2. The files"),
      lib ? "" : h("label", { class: "insc-check" }, h("input", { type: "checkbox", checked: site.legacy, onchange: (e) => { site.legacy = e.target.checked; drawHelper(); } }),
        " Link an on-chain website inscription"));
    const ls = site.lstate;
    const lid = h("input", { type: "text", value: site.lid, placeholder: "the inscription id (…i0) of a self-contained HTML page",
      oninput: (e) => { site.lid = e.target.value; site.lstate = null; }, onkeydown: (e) => { if (e.key === "Enter") checkLegacy(); } });
    if (linked) parts.push(h("div", { class: "card insc-pad" }, head2,
      h("div", { class: "row" }, lid, h("button", { class: "insc-copy", onclick: checkLegacy }, "Check")),
      h("p", { class: "insc-hint" }, "For self-contained pages: inline CSS and JS, and links to other inscriptions as /content/<id>. Relative links won't load."),
      ls?.checking ? h("p", { class: "insc-hint" }, "Looking it up…") : "",
      ls?.bad ? h("p", { class: "red" }, ls.bad) : "",
      ls?.ok ? h("p", { class: "green" }, `Inscription #${ls.n} · HTML · ${kb(ls.size)} · held by ${ls.mine ? "this wallet" : (ls.tag ? "@" + ls.tag : ls.owner)}. The name opens it at /index.html.`) : ""));
    else parts.push(h("div", { class: "card insc-pad" }, head2, drop,
      site.files.length ? h("table", { class: "insc-cost insc-map" }, ...site.files.sort((a, b) => a.path.localeCompare(b.path)).map((x) => h("tr", {},
        h("td", {}, h("code", {}, (lib && site.version ? `/${site.version}` : "") + x.path)),
        h("td", {}, x.state !== "done" ? "looking it up…" : x.found ? h("span", { class: "green" }, "on chain, used by id (the cost check can inscribe it again)") : `new · ${kb(x.bytes.length)}`),
        h("td", {}, h("button", { class: "insc-x", onclick: () => { site.files = site.files.filter((y) => y !== x); drawHelper(); } }, "×"))))) : "",
      site.files.length ? field("Opens at", h("select", { onchange: (e) => { site.entry = e.target.value; } },
        ...site.files.filter((x) => x.type.startsWith("text/html")).map((x) => h("option", { value: x.path, selected: x.path === site.entry }, x.path)))) : ""));
    // 3. Libraries to mount.
    const shelfBox = h("div", {});
    const drawShelf = () => shelfBox.replaceChildren(
      ...(site.shelf || []).slice(0, 12).map((l) => h("div", { class: "insc-lib" },
        h("b", {}, l.title || l.name || "untitled"), l.version ? ` ${l.version}` : "", l.license ? h("span", { class: "insc-hint" }, ` · ${l.license}`) : "",
        h("span", { class: "insc-hint" }, ` · ${l.named && l.name ? "the site of " + l.name : "unnamed: anyone's deploy, check it before mounting"} · ${l.files} files · mounted by ${l.mounted_by} site${l.mounted_by === 1 ? "" : "s"}`),
        site.mounts.some((m) => m.id === l.id) ? h("span", { class: "green" }, " mounted") :
          h("button", { class: "insc-copy", onclick: () => { site.mounts.push({ prefix: `/lib/${String(l.title || l.name || "lib").toLowerCase().replace(/[^a-z0-9.-]+/g, "-")}/`, id: l.id }); drawHelper(); } }, "Mount"))),
      site.shelf && !site.shelf.length ? h("p", { class: "insc-hint" }, `No libraries on ${pickedName()} read here yet.`) : "");
    if (!site.shelf) api("explorer.libraries", { chain: st.chain }).then((r) => { site.shelf = r.libraries || []; drawShelf(); }).catch(() => { site.shelf = []; drawShelf(); });
    else drawShelf();
    const mid = h("input", { type: "text", placeholder: "a deploy id (…i0)" }), mpre = h("input", { type: "text", placeholder: "/lib/name/" });
    parts.push(h("div", { class: "card insc-pad" }, h("div", { class: "k" }, "3. Libraries it uses (mounted, never copied)"),
      shelfBox,
      ...site.mounts.map((m, i) => h("div", { class: "row" }, h("code", {}, m.prefix), " → ", h("code", {}, m.id.slice(0, 16) + "…"), h("button", { class: "insc-x", onclick: () => { site.mounts.splice(i, 1); drawHelper(); } }, "×"))),
      h("div", { class: "row" }, mpre, mid, h("button", { class: "insc-copy", onclick: () => {
        const id = mid.value.trim().toLowerCase(), pre = mpre.value.trim();
        if (!/^[0-9a-f]{64}(i0)?$/.test(id) || !/^\/[a-z0-9._/-]*$/.test(pre)) { say("insc-help-msg", "A mount is a path like /lib/name/ and a deploy id.", true); return; }
        site.mounts.push({ prefix: pre.endsWith("/") ? pre : pre + "/", id: id.endsWith("i0") ? id : id + "i0" }); drawHelper();
      } }, "Mount by id"))));
    // A linked page loads what it needs by /content/<id>: no libraries are mounted for it.
    if (linked) parts.pop();
    // 4. Check + send.
    const rev = h("div", { class: "card insc-pad closable" });
    rev.hidden = true;
    // A name must have been checked (a library may go without one).
    const can = () => (linked ? !!ls?.ok : done.length === site.files.length && site.files.length) && (site.name.trim() ? site.state?.free || site.state?.mine : lib) && (!lib || site.title.trim());
    const cost = h("button", { class: "primary", disabled: !can(), onclick: async () => {
      const chain = st.chain, name = site.name.trim().toLowerCase();
      const to = ns?.mine ? ns.holder : undefined;
      const steps = [];
      // The claim's check is made again just before it is sent (first claim wins), from its name, also after a reload.
      if (name && ns?.free) steps.push({ label: `Claim ${name}`, type: "text/plain;charset=utf-8", data: b64(enc(name)), size: name.length, claimName: name, check: true });
      const pre = lib && site.version ? `/${site.version}` : "";
      const map = {}, sha = {};
      if (linked) {
        // The id checked now (an edit after Check clears it): never one checked before and since changed.
        const now = site.lstate;
        if (!now?.ok) { say("insc-help-msg", "The id changed since Check: press Check again.", true); return; }
        map["/index.html"] = now.id;
        steps.push({ label: "/index.html", type: "text/html", id: now.id, reused: true, size: now.size });
      }
      for (const x of linked ? [] : site.files) {
        const path = pre + x.path;
        // A block already on chain is used by its id unless the check has it inscribed again; the deploy names it by
        // its step either way, so it gets whichever id the step ends with.
        if (x.found) steps.push({ label: path, type: x.type, data: b64(x.bytes), id: x.found, found: x.found, reused: true, size: x.bytes.length });
        else steps.push({ label: path, type: x.type, data: b64(x.bytes), size: x.bytes.length });
        map[path] = ref(steps.length - 1);
        sha[path] = x.sha;
      }
      const d = { p: "deploy", v: 2, name: name || "", entry: linked ? "/index.html" : pre + site.entry, map };
      if (Object.keys(sha).length) d.sha256 = sha;
      if (site.mounts.length && !linked) d.mount = Object.fromEntries(site.mounts.map((m) => [m.prefix, m.id]));
      if (site.prev && ns?.mine) d.prev = site.prev;
      if (lib) d.lib = { title: site.title.trim(), version: site.version || undefined, license: site.license.trim() || undefined };
      // A deploy counts from the name's holder: it goes out once this wallet holds the name (its claim wholly in a block).
      const dep = { label: "Deploy", type: "application/json", ...tplOf(d), to, holdName: name || undefined };
      if (dep.size > DEPLOY_MOST) {
        say("insc-help-msg", `This deploy is ${dep.size.toLocaleString()} bytes: a deploy on ${CHAINS[chain]} is read only up to ${DEPLOY_MOST.toLocaleString()} bytes (64 KiB), so it would be paid for and never count. Put part of the files in a library and mount it by its id, or use fewer files.`, true);
        return;
      }
      steps.push(dep);
      const job = { v: JOBV, chain, title: lib ? `Library ${site.title.trim()}${site.version ? " " + site.version : ""} on ${CHAINS[chain]}` : `${name} on ${CHAINS[chain]}`, steps,
        extra: name ? `Once its blocks are in, every arcade serves it at /site/${chain}/${name}/${lib ? ` and /lib/${chain}/${name}/` : ""}.` : "Once its blocks are in, every arcade serves it at /lib/<chain>/~<deploy id>/.",
        after: (j) => { const dep = j.steps[j.steps.length - 1].id; return h("p", {}, "Served at ", h("code", {}, name ? `/site/${chain}/${name}/` : `/lib/${chain}/~${dep}/`), lib ? [" · mount it by its id ", h("code", {}, dep)] : ""); } };
      rev.hidden = false;
      reviewJob(job, rev);
    } }, "4. Check the cost");
    parts.push(h("div", { class: "row" }, cost), rev);
    return parts;
  }

  // ---- A token, in the chain's -20 format (arcade_ledger::tokens) ----
  const TOKP = { pep: "prc-20", peptest: "prc-20", doge: "drc-20", dgb: "dgb-20", wjk: "wjk-20", shic: "shc-20", ltc: "ltc-20", ltctest: "ltc-20" };
  const tok = { op: "deploy", tick: "", max: "", lim: "", amt: "" };
  // only: one operation, its own page (Dogecoin's DRC-20 Transfer), without the deploy / mint / transfer buttons.
  function tokenFlow(only) {
    if (!CHAINS[st.chain]) return [notHere()];
    if (only) tok.op = only;
    const p = TOKP[st.chain];
    if (!p) return [h("p", { class: "note" }, `${pickedName()} has no -20 token format read here yet.`)];
    const out = h("div", { class: "insc-hint" });
    const body = () => {
      const b = { p, op: tok.op, tick: tok.tick.trim() };
      if (tok.op === "deploy") { b.max = tok.max.trim(); if (tok.lim.trim()) b.lim = tok.lim.trim(); } else b.amt = tok.amt.trim();
      return JSON.stringify(b);
    };
    const num = (s) => /^[0-9]+(\.[0-9]+)?$/.test(s);
    const rev = h("div", { class: "card insc-pad closable" });
    rev.hidden = true;
    // The ticker as typed, checked as the index reads it (arcade_ledger::tokens tick_ok): exactly 4 bytes, but 1 to 16
    // characters on WJK-20, and 1 to 6 bytes without "|" on Dogecoin's DRC-20 from block 6,495,900 (DRC20_EXTENDED_TICK_HEIGHT).
    // Then whether it is deployed, from the token index here or an arcade on the mesh keeping it.
    const wide = p === "wjk-20", ext = p === "drc-20" && st.chain === "doge";
    const tickBad = (v) => {
      if (wide) { const n = [...v].length; return n >= 1 && n <= 16 ? "" : `A ${p} ticker is 1 to 16 characters (${n} now).`; }
      const n = enc(v).length;
      if (ext) {
        if (v.includes("|")) return `A ${p} ticker can't have "|" in it.`;
        return n >= 1 && n <= 6 ? "" : `A ${p} ticker is 1 to 6 characters (${n === v.length ? n : n + " bytes: an emoji or symbol takes 2 to 4"} now).`;
      }
      return n === 4 ? "" : `A ${p} ticker is exactly 4 characters (${n === v.length ? n : n + " bytes"} now).`;
    };
    const tstate = h("div", { class: "insc-hint" });
    const go = h("button", { class: "primary", disabled: true }, "Check the cost");
    let tseq = 0, tt = null, tickOk = false;
    const checkTick = async () => {
      const v = tok.tick.trim();
      tickOk = false; go.disabled = true; rev.hidden = true;
      if (!v) { tstate.replaceChildren(); return; }
      const bad = tickBad(v);
      if (bad) { tstate.replaceChildren(h("span", { class: "red" }, bad)); return; }
      const my = ++tseq;
      tstate.replaceChildren(`Checking ${v}…`);
      let info = null, err = null;
      try { info = await api("explorer.token", { chain: st.chain, tick: v.toLowerCase() }); } catch (e) { if (!/no token/i.test(e.message || "")) err = e.message || String(e); }
      if (my !== tseq) return;
      const exists = info && (info.tick || info.max || info.deploy);
      if (err) { tstate.replaceChildren(h("span", { class: "red" }, `Couldn't check ${v} here or on the mesh: ${err}`)); return; }
      if (tok.op === "deploy") {
        if (exists) { tstate.replaceChildren(h("span", { class: "red" }, `${info.shown || info.tick || v} is taken: the first deploy wins, try another ticker.`)); return; }
        tstate.replaceChildren(h("span", { class: "green" }, `${v} is free on ${pickedName()}.`));
      } else {
        if (!exists) { tstate.replaceChildren(h("span", { class: "red" }, `${v} isn't deployed on ${pickedName()}.`)); return; }
        tstate.replaceChildren(h("span", { class: "green" }, `${info.shown || info.tick || v} is deployed${info.lim ? `: at most ${info.lim} a mint` : ""}.`));
      }
      tickOk = true; go.disabled = false;
    };
    const tickIn = h("input", { type: "text", value: tok.tick, placeholder: wide ? "wojak" : ext ? "1 to 6 characters" : "frog", maxlength: wide ? "16" : ext ? "6" : "4", autocomplete: "off", spellcheck: "false",
      oninput: (e) => { tok.tick = e.target.value; clearTimeout(tt); tt = setTimeout(checkTick, 400); } });
    if (tok.tick.trim()) setTimeout(checkTick, 0);
    const view = [h("div", { class: "card insc-pad" }, h("div", { class: "k" }, `A ${p} token on ${pickedName()}`),
      only ? "" : h("div", { class: "row" }, ...["deploy", "mint", "transfer"].map((o) => h("button", { class: "insc-copy" + (tok.op === o ? " on" : ""), onclick: () => { tok.op = o; drawHelper(); } }, o))),
      h("div", { class: "insc-grid2" },
        field("Ticker", tickIn, wide ? "1 to 16 characters. Checked as you type." : ext ? "1 to 6 characters (an emoji or symbol takes 2 to 4 of the 6 bytes; 1, 2, 3, 5 and 6 byte tickers count from block 6,495,900). Spaces count. Checked as you type." : "Exactly 4 characters. Checked as you type."),
        ...(tok.op === "deploy" ? [field("Most there will be", h("input", { type: "text", value: tok.max, placeholder: "21000000", oninput: (e) => { tok.max = e.target.value; } })),
          field("Most one mint gives", h("input", { type: "text", value: tok.lim, placeholder: "1000", oninput: (e) => { tok.lim = e.target.value; } }))]
          : [field("Amount", h("input", { type: "text", value: tok.amt, placeholder: "1000", oninput: (e) => { tok.amt = e.target.value; } }))])),
      tok.op === "transfer" ? h("p", { class: "insc-hint" }, "A transfer is two steps: this inscribes the transfer note to your own wallet; then send that inscription (Wallet → NFTs) to who gets the tokens.") : "",
      tstate, out,
      h("div", { class: "row" }, go)), rev];
    go.onclick = async () => {
        const t = tok.tick.trim().toLowerCase();
        if (!t) { say("insc-help-msg", "Give a ticker.", true); return; }
        if (!tickOk || tickBad(tok.tick.trim())) { out.replaceChildren(h("span", { class: "red" }, tickBad(tok.tick.trim()) || "Wait for the ticker check.")); return; }
        if (tok.op === "deploy" ? !num(tok.max.trim()) || (tok.lim.trim() && !num(tok.lim.trim())) : !num(tok.amt.trim())) { say("insc-help-msg", "Amounts are plain numbers.", true); return; }
        let info = null;
        try { info = await api("explorer.token", { chain: st.chain, tick: t }); } catch (e) {
          if (!/no token/i.test(e.message || "")) { out.replaceChildren(h("span", { class: "red" }, `Couldn't check ${t} here: ${e.message}`)); return; }
          info = null;
        }
        const exists = info && (info.tick || info.max || info.deploy);
        if (tok.op === "deploy" && exists) { out.replaceChildren(h("span", { class: "red" }, `${t} is deployed already: the first deploy wins, a second would mean nothing.`)); return; }
        if (tok.op !== "deploy" && !exists) { out.replaceChildren(h("span", { class: "red" }, `${t} isn't deployed on ${pickedName()} (as read here).`)); return; }
        if (tok.op === "mint" && info.lim && Number(tok.amt) > Number(info.lim)) { out.replaceChildren(h("span", { class: "red" }, `One mint gives at most ${info.lim}.`)); return; }
        out.replaceChildren(h("code", {}, body()));
        const job = { v: JOBV, chain: st.chain, title: `${p} ${tok.op} ${t}`, steps: [{ label: `${tok.op} ${t}`, type: "text/plain;charset=utf-8", tpl: body(), size: body().length }], extra: "", after: null };
        rev.hidden = false;
        reviewJob(job, rev);
    };
    return view;
  }


  // Start here and the page open in the Inscribe view, drawn again (the builders call this when what they hold changes).
  function drawHelper() { drawStart(); drawFlow(false); }

  // Start here: what to put on chain. Each kind opens its page in the Inscribe view; A token on Dogecoin asks first
  // whether it is a DRC-20 or a Dune.
  const PAGE = { file: "files", name: "names", collection: "collection", site: "site", library: "library", post: "post" };
  function drawStart() {
    const box = $("insc-v-helper");
    if (!box) return;
    const cards = h("div", { class: "insc-kinds" }, ...KINDS.map((x) => h("button", { class: "insc-kind" + (x.k === "token" && hs.askTok ? " on" : ""),
      onclick: () => {
        if (x.k === "token") {
          if (st.chain === "doge") { hs.askTok = !hs.askTok; drawStart(); return; }
          goMode("token"); return;
        }
        hs.askTok = false;
        goMode(PAGE[x.k]);
      } },
      h("span", { class: "insc-kind-i" }, x.icon), h("b", {}, x.t), h("span", { class: "insc-hint" }, x.d),
      "")));
    const ask = st.chain === "doge" && hs.askTok ? h("div", { class: "card insc-pad" },
      h("div", { class: "k" }, "Which kind of token?"),
      h("div", { class: "insc-kinds" },
        h("button", { class: "insc-kind", onclick: () => { hs.askTok = false; goMode("drc20"); } },
          h("span", { class: "insc-kind-i" }, "◎"), h("b", {}, "DRC-20"),
          h("span", { class: "insc-hint" }, "A text inscription: deploy a ticker, mint it (to one wallet or many), or send it with a transfer.")),
        h("button", { class: "insc-kind", onclick: () => { hs.askTok = false; goMode("dunes"); } },
          h("span", { class: "insc-kind-i" }, "◈"), h("b", {}, "Dune"),
          h("span", { class: "insc-hint" }, "Not an inscription: a dunestone in the transaction itself. Etch a dune, or mint one that is open.")))) : "";
    // A job a builder left unfinished, on this chain: open its page.
    if (!hs.job) { const j = loadJob(); if (j && !j.done) hs.job = j; }
    const job = hs.job && hs.job.chain === st.chain && !hs.job.done ? h("p", { class: "note" }, `Not finished: ${hs.job.title}. `,
      h("button", { class: "insc-copy", onclick: () => goMode(hs.job.kind || "collection", hs.job.sub) }, "Open it")) : "";
    box.replaceChildren(
      h("div", { class: "card insc-pad" }, h("div", { class: "k" }, "What do you want to put on chain?"),
        h("p", { class: "insc-hint" }, "Small on chain, used many times: every file is looked up by its bytes first, parts are inscribed once and drawn many times, and anything shared is used by its id."),
        cards),
      ask, job);
  }

  // Names (2026-12-07): claim a name in the chain's own dns format, an ordinary text inscription the names index reads
  // (arcade_ledger::names; the same names dogenames.market shows on Dogecoin). First claim wins, so the name is checked
  // here and again just before it is sent. The usual endings per chain; any "<name>.<ending>" can be typed.
  const ENDINGS = { doge: ["doge", "dogecoin", "elon", "shibe"], pep: ["pepe"], peptest: ["pepe"], dgb: ["dgb", "digibyte"],
    dgbtest: ["dgb"], ltc: ["ltc", "lite"], ltctest: ["ltc"], flop: ["flop"], wjk: ["wojak"], shic: ["shib"], bel: ["bel"] };
  const endingsOf = (k) => ENDINGS[k] || [k.replace(/test$/, "")];
  // A name as the "spec" reading takes it: lowercase letters, digits and inner hyphens, one dot, an ending of letters.
  const nameOk = (n) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.[a-z]{2,24}$/.test(n) && !/map$|maps$|mep$/.test(n.split(".")[1]);
  async function nameState(chain, name) {
    try {
      const r = await api("explorer.name", { chain, name });
      const w = (r.readings || [])[0];
      return w ? { taken: true, owner: w.owner_tag ? "@" + w.owner_tag : w.owner, addr: w.owner, id: w.id } : { taken: false };
    } catch (e) {
      if (/not claimed/i.test(e.message || "")) return { taken: false };
      return { error: e.message || String(e) };
    }
  }
  // Claims of this session, by chain and name: sent already (claimsSent), in the list or in the queue.
  const claimsSent = new Set();
  const claimKey = (chain, name) => `${chain}:${String(name).toLowerCase()}`;
  const claimQueued = (chain, name) => claimsSent.has(claimKey(chain, name))
    || st.files.some((f) => f.claim && claimKey(st.chain, f.claim) === claimKey(chain, name))
    || st.queue.some((f) => f.claim && claimKey(f.chain, f.claim) === claimKey(chain, name));
  // ---------------- Names (every chain), DRC-20 and Dunes (Dogecoin) pages (2026-12-09) ----------------
  // DRC-20 deploys and mints and name claims are small text inscriptions, sent through the queue below (run): each
  // starts as soon as the one before is all out, and waits for a block only when the network's row of 25 waiting
  // transactions holds it back. Dunes etchings and mints are transactions the arcade builds and checks (dunes.etch,
  // dunes.mint) and carries on as jobs (dunes.jobs). DRC-20 and Dunes are Dogecoin only.
  const TEXT = "text/plain;charset=utf-8";
  const isAddr = (a) => /^[DA9][1-9A-HJ-NP-Za-km-z]{25,34}$/.test(a);
  // An address on chain k: Dogecoin's own form; elsewhere any base58 or bech32 address (the arcade checks it again).
  const addrOk = (k, a) => k === "doge" ? isAddr(a) : /^([1-9A-HJ-NP-Za-km-z]{25,35}|[a-z]{1,8}1[02-9ac-hj-np-z]{20,90})$/.test(a);
  // Base units as text with `d` decimals (BigInt: DRC-20 amounts run past what a Number holds).
  const human = (u, d) => {
    const s = BigInt(u || 0).toString().padStart(Number(d) + 1, "0");
    const i = s.slice(0, s.length - d), f = d > 0 ? s.slice(s.length - d).replace(/0+$/, "") : "";
    return f ? `${i}.${f}` : i;
  };

  // Where mints go: this wallet; another wallet; or several (each listed wallet gets the same number of mints).
  function destBox(onchange, k = "doge") {
    const D = k === "doge" ? "D… address" : `${CHAINS[k]} address`;
    const one = h("input", { type: "checkbox" }), many = h("input", { type: "checkbox" });
    const addr = h("input", { type: "text", class: "insc-waddr", placeholder: `${D} of the other wallet` });
    const count = h("input", { type: "number", min: "1", max: "500", value: "2", class: "insc-num" });
    const countRow = h("label", { class: "insc-inline" }, "How many wallets? ", count);
    const list = h("div", { class: "insc-addrs" });
    const mark = (inp) => inp.classList.toggle("bad", !!inp.value.trim() && !addrOk(k, inp.value.trim()));
    const drawList = () => {
      const n = Math.max(1, Math.min(500, Math.floor(Number(count.value) || 1)));
      const old = [...list.querySelectorAll("input")].map((i) => i.value);
      list.replaceChildren(...Array.from({ length: n }, (_, i) => {
        const inp = h("input", { type: "text", class: "insc-waddr", placeholder: `Wallet ${i + 1}: ${D}` });
        inp.value = old[i] || "";
        inp.oninput = () => { mark(inp); onchange(); };
        mark(inp);
        return h("div", {}, inp);
      }));
      list.querySelectorAll("input").forEach((inp) => attachBook(inp, () => k));
      onchange();
    };
    const sync = () => { addr.hidden = !one.checked; countRow.hidden = list.hidden = !many.checked; onchange(); };
    one.onchange = () => { if (one.checked) many.checked = false; sync(); };
    many.onchange = () => { if (many.checked) { one.checked = false; drawList(); } sync(); };
    addr.oninput = () => { mark(addr); onchange(); };
    count.oninput = drawList;
    addr.hidden = true; countRow.hidden = true; list.hidden = true;
    const addrWrap = h("div", {}, addr);
    attachBook(addr, () => k);
    return {
      el: h("div", { class: "card insc-pad" },
        h("label", { class: "insc-check" }, one, " Inscribe to another wallet"), addrWrap,
        h("label", { class: "insc-check" }, many, " Mint to several wallets"), countRow, list,
        h("div", { class: "insc-hint" }, `Without either box ticked, everything goes to this arcade's ${CHAINS[k]} wallet.`)),
      // {list: addresses ([] = this wallet)} or {err}
      get: () => {
        if (one.checked) {
          const a = addr.value.trim();
          return addrOk(k, a) ? { list: [a] } : { err: `Enter a valid ${CHAINS[k]} address for the other wallet.` };
        }
        if (many.checked) {
          const xs = [...list.querySelectorAll("input")].map((i) => i.value.trim());
          return xs.every((x) => addrOk(k, x)) ? { list: xs } : { err: `Every wallet needs a valid ${CHAINS[k]} address.` };
        }
        return { list: [] };
      },
    };
  }

  // The review of a batch of text inscriptions (DRC-20 and Names): one is priced, the batch is that times the count;
  // Inscribe asks once more, then puts them in the queue.
  // job: a token mint batch (same body each time) goes as one node mint job (ord.mint_job): one coin split off for the
  // whole job, the mints 12 at a time from it, the rest of the wallet left free.
  async function textReview(box, items, verb, k = "doge", job = null) {
    box.hidden = false;
    box.replaceChildren(h("p", { class: "insc-hint" }, "Working out the cost…"));
    try {
      const q = await api("ord.inscribe_estimate", { chain: k, data: b64(enc(items[0].text)), encoding: "base64", contenttype: TEXT, to: items[0].to || undefined });
      const each = Number(q.total || 0), total = each * items.length;
      // What the job splits off (crate::mintjob::need_for): every mint, a tenth more, and one mint more.
      const jobNeed = job ? each * items.length + Math.floor(each * items.length / 10) + each : 0;
      const f = await freeOf(k);
      // Short only when the whole wallet is known; a part known and too small can't tell (more may be there).
      // A job needs its whole split free (every mint, the margin and one more), not only what the mints cost.
      const needed = job ? jobNeed : total;
      const short = !!f && f.all && f.sum < needed, unsure = !!f && !f.all && f.sum < needed;
      const real = realCoins(k);
      const go = h("button", { class: "primary", disabled: short }, verb);
      go.onclick = () => {
        if (go.dataset.sure !== "1") { go.dataset.sure = "1"; go.textContent = `Yes, ${verb.toLowerCase()} on ${CHAINS[k]} for ${coins(total, k)}${real ? " (real coins)" : ""}`; return; }
        if (job) {
          go.disabled = true;
          api("ord.mint_job", { chain: k, data: b64(enc(items[0].text)), encoding: "base64", contenttype: TEXT, to: items.map((it) => it.to || ""), count: items.length, name: job.name })
            .then(() => {
              box.replaceChildren(h("p", { class: "msg ok" }, `Started: ${coins(jobNeed, k)} is being split off for these ${items.length} mints. They go out 12 at a time once a block holds it; the rest of your wallet stays free. Follow it under Jobs.`));
              st.jobsTab = "current";
            })
            .catch((e) => { go.disabled = false; box.append(h("p", { class: "msg bad" }, e.message)); });
          return;
        }
        st.queue.push(...items.map((it) => ({ name: it.name, type: TEXT, bytes: enc(it.text), data: b64(enc(it.text)), pic: null, chain: k, to: it.to || "", claim: it.claim, nonce: it.nonce, fast: true, added: performance.now() + Math.random() })));
        box.replaceChildren(h("p", { class: "msg ok" }, `Started: ${items.length} going out. Follow them under Jobs; keep this window open until every one has started.`));
        run();
      };
      const rows = [["Inscriptions", String(items.length)], ["Network fees", coins(Number(q.fee || 0) * items.length, k)],
        [`The coin each one sits on (${items.length} ×)`, coins(Number(q.postage || 0) * items.length, k)], ["Total", coins(total, k)]];
      if (job) rows.push(["Split off for this job (the rest comes back)", coins(jobNeed, k)]);
      if (f) rows.push(["In your wallet", freeText(f, k)]);
      box.replaceChildren(
        h("div", { class: "k" }, "Review"),
        h("pre", { class: "insc-json" }, items[0].text), items.length > 1 ? h("p", { class: "insc-hint" }, `${items.length} inscriptions like this one${items.some((i) => i.to) ? ", each to its wallet" : ""}.`) : "",
        real ? h("p", { class: "note warn" }, h("strong", {}, `${CHAINS[k]} is a mainnet: this spends real ${unit(k)}, and the inscriptions are permanent.`)) : "",
        h("table", { class: "insc-cost" }, ...rows.map(([a, b]) => h("tr", {}, h("td", {}, a), h("td", {}, b)))),
        short ? h("p", { class: "note warn" }, `Not enough ${unit(k)}: ${coins(total - f.sum, k)} more is needed.`) : "",
        unsure ? cantTell(f, k) : "",
        h("div", { class: "row" }, go));
    } catch (e) { box.replaceChildren(h("p", { class: "msg bad" }, e.message)); }
  }

  // ---- DRC-20 ----
  function drcDeploy() {
    const tick = h("input", { type: "text", class: "insc-tick", placeholder: "1 to 6 characters", maxlength: "6", autocomplete: "off", spellcheck: "false" });
    const max = h("input", { type: "text", placeholder: "e.g. 21000000" });
    const lim = h("input", { type: "text", placeholder: "e.g. 1000" });
    const state = h("div", { class: "insc-hint" });
    const rest = h("fieldset", { class: "insc-fields", disabled: true },
      field("Total supply (max)", max), field("Most per mint (lim)", lim, "Empty: one mint can take the whole supply."));
    const review = h("div", { class: "card insc-pad closable", hidden: true });
    const btn = h("button", { class: "primary", disabled: true }, "Deploy");
    let free = false, t = null, seq = 0;
    const check = async () => {
      const v = tick.value, n = enc(v).length;
      free = false; rest.disabled = true; btn.disabled = true; review.hidden = true;
      if (!v) { state.replaceChildren(); return; }
      // 1 to 6 bytes without "|" (arcade_ledger::tokens tick_ok: Dogecoin's DRC-20 from block 6,495,900).
      if (v.includes("|")) { state.replaceChildren(h("span", { class: "red" }, `A DRC-20 ticker can't have "|" in it.`)); return; }
      if (n < 1 || n > 6) { state.replaceChildren(h("span", { class: "red" }, `A DRC-20 ticker is 1 to 6 characters (${n === v.length ? n : n + " bytes: an emoji or symbol takes 2 to 4"} now).`)); return; }
      const my = ++seq;
      state.replaceChildren(`Checking ${v}…`);
      try {
        const r = await api("explorer.token", { chain: "doge", tick: v });
        if (my !== seq) return;
        state.replaceChildren(h("span", { class: "red" }, `${r.shown || r.tick || v} is taken: try another ticker.`));
      } catch (e) {
        if (my !== seq) return;
        if (/no token/i.test(e.message)) { free = true; rest.disabled = false; btn.disabled = false; state.replaceChildren(h("span", { class: "green" }, `${v} is free.`)); }
        else state.replaceChildren(h("span", { class: "red" }, `Couldn't check ${v}: ${e.message}`));
      }
    };
    tick.oninput = () => { clearTimeout(t); t = setTimeout(check, 400); };
    const numOk = (s, d) => /^[0-9]+(\.[0-9]+)?$/.test(s) && (!s.includes(".") || s.split(".")[1].length <= d) && /[1-9]/.test(s);
    // The deploy is the ticker, the total supply and the most per mint, nothing else: no "dec" (every indexer then
    // takes DRC-20's default, 18).
    btn.onclick = () => {
      const d = 18;
      if (!free) return;
      if (!numOk(max.value.trim(), d) || (lim.value.trim() && !numOk(lim.value.trim(), d))) {
        review.hidden = false; review.replaceChildren(h("p", { class: "msg bad" }, "Enter the total supply and most per mint as numbers above 0.")); return;
      }
      const o = { p: "drc-20", op: "deploy", tick: tick.value, max: max.value.trim() };
      if (lim.value.trim()) o.lim = lim.value.trim();
      textReview(review, [{ name: `DRC-20 deploy · ${tick.value}`, text: JSON.stringify(o) }], "Deploy");
    };
    return [h("div", { class: "card insc-pad" },
      field("Ticker", tick, "1 to 6 characters (an emoji or symbol takes 2 to 4 of the 6 bytes; spaces count). 1, 2, 3, 5 and 6 character tickers count from block 6,495,900. The first deploy of a ticker wins; it's checked here as you type."), state, rest,
      h("p", { class: "insc-hint" }, "The deploy goes to this arcade's Dogecoin wallet."), h("div", { class: "row" }, btn)), review];
  }

  // The open tokens of chain k (its -20 format, TOKP), to mint: DRC-20 on Dogecoin, PRC-20 on Pepecoin and so on.
  // A ticker as deployed, its spaces shown (␣): "   d" is a 4-byte ticker, not a 1-letter one.
  const visTick = (t) => (/ /.test(t) ? t.replace(/ /g, "␣") : t);
  function drcMint(k = "doge") {
    const P = TOKP[k], PU = P.toUpperCase();
    const search = h("input", { type: "search", placeholder: "Search a ticker" });
    const list = h("div", { class: "insc-list" }), pager = h("div", { class: "row insc-pager" });
    const pick = h("div", { class: "card insc-pad closable", hidden: true }), review = h("div", { class: "card insc-pad closable", hidden: true });
    let page = 0, t = null, len = 0;
    // Dogecoin's DRC-20 has tickers of 1 to 6 bytes (from block 6,495,900): All, or one length at a time.
    const lens = TOKP[k] === "drc-20" && k === "doge" ? h("div", { class: "row insc-lens" }) : null;
    const drawLens = () => lens && lens.replaceChildren(h("span", { class: "insc-hint" }, "Ticker length: "),
      ...[0, 1, 2, 3, 4, 5, 6].map((n) => h("button", { class: "insc-copy" + (len === n ? " on" : ""), title: n ? `${n}-byte tickers` : "Every length",
        onclick: () => { len = n; page = 0; drawLens(); load(); } }, n ? String(n) : "All")));
    drawLens();
    const load = async () => {
      list.replaceChildren(h("p", { class: "insc-hint" }, "Loading…"));
      try {
        const r = await api("explorer.tokens", { chain: k, open: true, q: search.value.trim() || undefined, bytes: len || undefined, offset: page * 50, n: 50 });
        // One length only: the index lists that length (explorer.tokens bytes); kept here too for an arcade that doesn't yet.
        const items = (r.items || []).filter((tok) => !len || enc(tok.shown || tok.tick).length === len);
        list.replaceChildren(...(items.length ? items.map((tok) => {
          const left = BigInt(tok.lim) > 0n ? (BigInt(tok.supply) - BigInt(tok.minted)) / BigInt(tok.lim) : 0n;
          const pct = Number((BigInt(tok.minted) * 1000n) / (BigInt(tok.supply) || 1n)) / 10;
          return h("button", { class: "insc-item", onclick: () => choose(tok, left) },
            h("strong", {}, visTick(tok.shown || tok.tick)), h("span", { class: "insc-hint" }, `${lens ? `${enc(tok.shown || tok.tick).length} bytes · ` : ""}${human(tok.lim, tok.dec)} a mint · ${left.toLocaleString()} mints left · ${pct}% minted`));
        }) : [h("p", { class: "insc-hint" }, search.value.trim() ? "No open token matches that ticker." : len ? `No ${len}-byte token is open to mint.` : "No token is open to mint.")]));
        pager.replaceChildren(page > 0 ? h("button", { onclick: () => { page--; load(); } }, "← Previous") : "",
          h("span", { class: "insc-hint" }, `Page ${page + 1}`), items.length === 50 ? h("button", { onclick: () => { page++; load(); } }, "Next →") : "");
      } catch (e) { list.replaceChildren(h("p", { class: "msg bad" }, e.message)); }
    };
    search.oninput = () => { clearTimeout(t); t = setTimeout(() => { page = 0; load(); }, 350); };
    // Opened from the Explorer's Mint button: that token picked at once.
    const asked = st.pickMint && st.pickMint.kind === "token" && st.pickMint.k === k ? st.pickMint.id : null;
    if (asked) {
      st.pickMint = null;
      setTimeout(async () => {
        try {
          const tok = await api("explorer.token", { chain: k, tick: asked.toLowerCase(), n: 1 });
          const left = BigInt(tok.lim) > 0n ? (BigInt(tok.supply) - BigInt(tok.minted)) / BigInt(tok.lim) : 0n;
          search.value = tok.shown || tok.tick || asked; page = 0; load();
          choose({ ...tok, tick: tok.tick || asked }, left);
          pick.scrollIntoView({ block: "nearest" });
        } catch (e) { pick.hidden = false; pick.replaceChildren(h("p", { class: "msg bad" }, `${asked}: ${e.message}`)); }
      }, 0);
    }
    const choose = (tok, left) => {
      const tickS = tok.shown || tok.tick, amt = human(tok.lim, tok.dec);
      const per = h("input", { type: "number", min: "1", value: "1", class: "insc-num" });
      const out = h("div", { class: "insc-hint" });
      const btn = h("button", { class: "primary" }, "Mint");
      const dest = destBox(() => upd(), k);
      const upd = () => {
        review.hidden = true;
        const d = dest.get(), n = Math.floor(Number(per.value) || 0), wallets = d.list ? Math.max(1, d.list.length) : 1, total = n * wallets;
        btn.disabled = !!d.err || n < 1 || BigInt(total) > left;
        out.replaceChildren(d.err ? h("span", { class: "red" }, d.err) : BigInt(total) > left ? h("span", { class: "red" }, `Only ${left.toLocaleString()} mints are left: ${total.toLocaleString()} asked.`) : `${total.toLocaleString()} mint${total === 1 ? "" : "s"} of ${amt} ${tickS}${wallets > 1 ? `, ${n} to each of ${wallets} wallets` : ""}.`);
      };
      per.oninput = upd;
      btn.onclick = () => {
        const d = dest.get(), n = Math.floor(Number(per.value) || 0);
        if (d.err || n < 1) return;
        const wallets = d.list.length ? d.list : [""];
        const text = JSON.stringify({ p: P, op: "mint", tick: tickS, amt });
        const items = [];
        const N = n * wallets.length;
        // Each mint is its own inscription: the arcade keeps one job per body and address, so each carries its own
        // nonce (this batch's id and its place in it). A retry of one sends the same nonce and finishes that one.
        const batch = `drc-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
        for (const w of wallets) for (let i = 0; i < n; i++) items.push({ name: `${PU} mint · ${tickS} (${items.length + 1} of ${N})`, text, to: w, nonce: `${batch}-${items.length}` });
        textReview(review, items, `Mint ${N}`, k, { name: `${PU} mint · ${tickS}` });
      };
      pick.hidden = false; requestAnimationFrame(() => pick.scrollIntoView({ block: "nearest", behavior: "smooth" }));
      pick.replaceChildren(h("div", { class: "k" }, `Mint ${tickS}`),
        h("table", { class: "insc-cost" }, h("tr", {}, h("td", {}, "Amount per mint (lim)"), h("td", {}, `${amt} ${tickS}`)), h("tr", {}, h("td", {}, "Mints left"), h("td", {}, left.toLocaleString()))),
        field("Mints per wallet", per), dest.el, out,
        h("p", { class: "insc-hint" }, "Each mint is its own inscription. If others mint the last ones first, a mint that lands after the supply ran out gets nothing."),
        h("div", { class: "row" }, btn));
      upd();
      pick.scrollIntoView({ behavior: "smooth", block: "nearest" });
    };
    load();
    // The picked token's mint box (and its review) sit above the list, under the Deploy / Mint / Transfer buttons: always at the top.
    return [pick, review, h("div", { class: "card insc-pad" }, search, lens || "", list, pager)];
  }

  // ---- Dunes ----
  const EMOJI = ["🐕", "🐶", "🦴", "🚀", "🌕", "💎", "🔥", "🪙", "💰", "👑", "⚡", "🌈", "🍀", "🎮", "🏜️", "🌵", "☀️", "🐸", "🦊", "🐱", "🦁", "🐉", "👽", "🤖", "🍕", "🍩", "⭐", "❤️", "🎯", "🧿"];
  function duneEtch() {
    const name = h("input", { type: "text", class: "insc-dname", placeholder: "e.g. DOGE•TO•THE•MOON", autocomplete: "off", spellcheck: "false" });
    const state = h("div", { class: "insc-hint" });
    const symbol = h("input", { type: "text", class: "insc-sym", maxlength: "4", placeholder: "¤" });
    const chips = h("div", { class: "insc-chips" }, ...EMOJI.map((e) => h("button", { class: "insc-chip", onclick: () => { symbol.value = e; } }, e)));
    const div = h("input", { type: "number", min: "0", max: "38", value: "8" });
    const premine = h("input", { type: "text", placeholder: "0" });
    const open = h("input", { type: "checkbox", checked: true });
    const amount = h("input", { type: "text", placeholder: "e.g. 1000" });
    const cap = h("input", { type: "number", min: "1", placeholder: "e.g. 21000" });
    const hs = h("input", { type: "number", min: "0", placeholder: "block" }), he = h("input", { type: "number", min: "0", placeholder: "block" });
    const os = h("input", { type: "number", min: "0", placeholder: "blocks" }), oe = h("input", { type: "number", min: "0", placeholder: "blocks" });
    const supply = h("div", { class: "insc-hint" });
    // Minting is open by default (anyone can mint): the amount and cap show; Advanced can turn it off (premine only)
    // and set when minting opens and closes.
    const terms = h("div", {}, field("Amount per mint", amount), field("Number of mints (cap)", cap));
    const when = h("div", {},
      h("div", { class: "insc-two" }, field("Opens at block", hs), field("Closes at block", he)),
      h("div", { class: "insc-two" }, field("Opens … blocks after the etch", os), field("Closes … blocks after the etch", oe)),
      h("p", { class: "insc-hint" }, "All empty: minting is open from the etch until the cap is reached."));
    const adv = h("details", { class: "insc-adv" }, h("summary", {}, "Advanced: open minting, and when it opens and closes"),
      h("label", { class: "insc-check" }, open, " Open minting (anyone can mint): on unless you turn it off, for a dune that is only its premine"),
      when);
    const rest = h("fieldset", { class: "insc-fields", disabled: true },
      field("Symbol", h("div", { class: "insc-name-row" }, symbol), "One character: pick one below or type an emoji or a letter."), chips,
      field("Decimals (divisibility)", div, "0 to 38: how finely one dune can be split."),
      field("Premine", premine, "Etched straight to this arcade's Dogecoin wallet. Optional."),
      terms, adv, supply);
    const review = h("div", { class: "card insc-pad closable", hidden: true });
    const btn = h("button", { class: "primary", disabled: true }, "Etch");
    let ok = false, t = null, seq = 0;
    const check = async () => {
      ok = false; rest.disabled = true; btn.disabled = true; review.hidden = true;
      if (!name.value.trim()) { state.replaceChildren(); return; }
      const my = ++seq;
      if (name.value.endsWith("•")) { state.replaceChildren("Type the next word…"); return; }
      state.replaceChildren("Checking…");
      try {
        const r = await api("dunes.name_check", { chain: "doge", name: name.value });
        if (my !== seq) return;
        if (r.ok) { ok = true; rest.disabled = false; btn.disabled = false; state.replaceChildren(h("span", { class: "green" }, `${r.spaced_name} is free to etch.`)); }
        else state.replaceChildren(h("span", { class: "red" }, `${r.spaced_name || name.value}: ${r.why}`), h("div", {}, `Right now names of ${r.shortest.letters} letters or more can be etched (and ${r.shortest.letters - 1}-letter ones from ${r.shortest.or_from} on).`));
      } catch (e) { if (my === seq) state.replaceChildren(h("span", { class: "red" }, e.message)); }
    };
    // As typed: letters in capitals, a space (or a dot) becomes the spacer •, the only thing between two words. No
    // spacer first or two in a row; anything else is dropped. The caret stays where it was.
    name.oninput = () => {
      const v = name.value, at = name.selectionStart ?? v.length;
      const tidy = (x) => x.toUpperCase().replace(/[\s.·•]+/g, "•").replace(/[^A-Z•]/g, "").replace(/•{2,}/g, "•").replace(/^•/, "");
      const out = tidy(v);
      if (out !== v) { const c = tidy(v.slice(0, at)).length; name.value = out; name.setSelectionRange(c, c); }
      clearTimeout(t); t = setTimeout(check, 400);
    };
    // Left with a spacer at the end: drop it, and check the name as it now is.
    name.onchange = () => { if (name.value.endsWith("•")) { name.value = name.value.replace(/•+$/, ""); clearTimeout(t); check(); } };
    const req = () => {
      const r = { chain: "doge", name: name.value, divisibility: div.value || "0" };
      if (symbol.value.trim()) r.symbol = symbol.value.trim();
      if (premine.value.trim()) r.premine = premine.value.trim();
      if (open.checked) {
        r.amount = amount.value.trim(); r.cap = cap.value.trim();
        for (const [k, el] of [["height_start", hs], ["height_end", he], ["offset_start", os], ["offset_end", oe]]) if (el.value.trim()) r[k] = el.value.trim();
      }
      return r;
    };
    const total = () => {
      try {
        const d = Number(div.value || 0), f = (s) => { const [i, x = ""] = String(s || "0").split("."); return BigInt(i || 0) * 10n ** BigInt(d) + BigInt((x + "0".repeat(d)).slice(0, d) || 0); };
        const s = f(premine.value) + (open.checked ? f(amount.value) * BigInt(cap.value || 0) : 0n);
        supply.replaceChildren(`Total supply: ${human(s, d)}`);
      } catch { supply.replaceChildren(); }
    };
    for (const el of [div, premine, amount, cap]) el.oninput = total;
    open.onchange = () => { terms.hidden = when.hidden = !open.checked; total(); };
    btn.onclick = async () => {
      if (!ok) return;
      review.hidden = false;
      review.replaceChildren(h("p", { class: "insc-hint" }, "Building the etching…"));
      try {
        const e = await api("dunes.etch", req());
        // One client_ref for this etching, made once and sent again on a retry: a retry after a timeout answers the
        // first send and nothing is signed twice (receipts.rs).
        const ref = `ui-etch-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`, sent = { ...req(), send: true, client_ref: ref };
        const go = h("button", { class: "primary" }, "Etch"), fail = h("p", { class: "msg bad", hidden: true });
        go.onclick = async () => {
          if (go.dataset.sure !== "1") { go.dataset.sure = "1"; go.textContent = `Yes, etch ${e.spaced_name} for ${coins(e.cost, "doge")} (real DOGE)`; return; }
          go.disabled = true; fail.hidden = true;
          try {
            const s = await api("dunes.etch", sent);
            review.replaceChildren(h("p", { class: "msg ok" }, `Sent: ${s.spaced_name} (${s.txid}). It counts once a block holds it; follow it under Jobs.`));
          } catch (x) {
            fail.hidden = false; fail.replaceChildren(`${x.message} `, h("span", { class: "insc-hint" }, "Etch again to retry this same etching: it is never sent twice."));
            go.disabled = false;
          }
        };
        review.replaceChildren(h("div", { class: "k" }, "Review"),
          h("table", { class: "insc-cost" },
            ...[["Dune", `${e.spaced_name} ${e.symbol || ""}`], ["Decimals", String(e.divisibility)], ["Premine", e.premine],
              ["Amount per mint", e.amount_per_mint], ["Number of mints", e.mints], ["Total supply", e.supply],
              ["Dunestone", `${e.dunestone_bytes} bytes (Dogecoin relays up to 83)`], ["Network fee", coins(e.fee, "doge")],
              ["The coin it sits on", coins(e.postage, "doge")], ["Total", coins(e.cost, "doge")]].map(([a, b]) => h("tr", {}, h("td", {}, a), h("td", {}, String(b))))),
          h("p", { class: "note warn" }, h("strong", {}, "Dogecoin is a mainnet: this spends real DOGE, and the etching is permanent. "), e.note || ""),
          fail, h("div", { class: "row" }, go));
      } catch (x) { review.replaceChildren(h("p", { class: "msg bad" }, x.message)); }
    };
    total();
    return [h("div", { class: "card insc-pad" },
      field("Dune name", name, "Letters A to Z. Press space between words and it becomes •, the only separator a dune name has. Checked as you type: free, long enough for the block height, not reserved."), state, rest,
      h("p", { class: "insc-hint" }, "The etching comes from this arcade's Dogecoin wallet."), h("div", { class: "row" }, btn)), review];
  }

  function duneMint() {
    const search = h("input", { type: "search", placeholder: "Search a dune name" });
    const list = h("div", { class: "insc-list" }), pager = h("div", { class: "row insc-pager" });
    const pick = h("div", { class: "card insc-pad closable", hidden: true }), review = h("div", { class: "card insc-pad closable", hidden: true });
    let page = 0, t = null;
    const load = async () => {
      list.replaceChildren(h("p", { class: "insc-hint" }, "Loading…"));
      try {
        const r = await api("explorer.dunes", { chain: "doge", open: true, q: search.value.trim() || undefined, offset: page * 50, n: 50 });
        const items = r.items || [];
        list.replaceChildren(...(items.length ? items.map((d) => {
          const cap = d.terms && d.terms.cap != null ? BigInt(d.terms.cap) : null, left = cap === null ? null : cap - BigInt(d.mints || 0);
          return h("button", { class: "insc-item", onclick: () => choose(d, left) },
            h("strong", {}, `${d.symbol || ""} ${d.spaced_name}`), h("span", { class: "insc-hint" }, `${human(d.terms.limit, d.divisibility)} a mint · ${left === null ? "no cap" : left.toLocaleString() + " mints left"} · ${d.id}`));
        }) : [h("p", { class: "insc-hint" }, search.value.trim() ? "No open dune matches." : "No dune is open to mint.")]));
        const pages = r.open != null ? Math.max(1, Math.ceil(r.open / 50)) : null;
        pager.replaceChildren(page > 0 ? h("button", { onclick: () => { page--; load(); } }, "← Previous") : "",
          h("span", { class: "insc-hint" }, `Page ${page + 1}${pages && !r.open_more ? ` of ${pages}` : ""}${r.open != null ? ` · ${r.open}${r.open_more ? "+" : ""} open` : ""}`), items.length === 50 ? h("button", { onclick: () => { page++; load(); } }, "Next →") : "");
      } catch (e) { list.replaceChildren(h("p", { class: "msg bad" }, e.message)); }
    };
    search.oninput = () => { clearTimeout(t); t = setTimeout(() => { page = 0; load(); }, 350); };
    // Opened from the Explorer's Mint button: that dune picked at once.
    const asked = st.pickMint && st.pickMint.kind === "dune" ? st.pickMint.id : null;
    if (asked) {
      st.pickMint = null;
      setTimeout(async () => {
        try {
          const d = await api("explorer.dune", { chain: "doge", id: asked });
          const cap = d.terms && d.terms.cap != null ? BigInt(d.terms.cap) : null;
          search.value = d.spaced_name || asked; page = 0; load();
          choose(d, cap === null ? null : cap - BigInt(d.mints || 0));
          pick.scrollIntoView({ block: "nearest" });
        } catch (e) { pick.hidden = false; pick.replaceChildren(h("p", { class: "msg bad" }, `${asked}: ${e.message}`)); }
      }, 0);
    }
    const choose = (d, left) => {
      const per = h("input", { type: "number", min: "1", value: "1", class: "insc-num" });
      const out = h("div", { class: "insc-hint" });
      const btn = h("button", { class: "primary" }, "Mint");
      const dest = destBox(() => upd());
      const amt = human(d.terms.limit, d.divisibility);
      const upd = () => {
        review.hidden = true;
        const x = dest.get(), n = Math.floor(Number(per.value) || 0), wallets = x.list ? Math.max(1, x.list.length) : 1, total = n * wallets;
        const over = left !== null && BigInt(total) > left;
        btn.disabled = !!x.err || n < 1 || over || total > 2000;
        out.replaceChildren(x.err ? h("span", { class: "red" }, x.err) : over ? h("span", { class: "red" }, `Only ${left.toLocaleString()} mints are left: ${total.toLocaleString()} asked.`)
          : total > 2000 ? h("span", { class: "red" }, "At most 2,000 mints in one go.") : `${total.toLocaleString()} mint${total === 1 ? "" : "s"} of ${amt} ${d.spaced_name}${wallets > 1 ? `, ${n} to each of ${wallets} wallets` : ""}.`);
      };
      per.oninput = upd;
      const req = () => { const x = dest.get(); return { chain: "doge", dune: d.id, per_wallet: Math.floor(Number(per.value) || 1), to: x.list && x.list.length ? x.list : undefined }; };
      btn.onclick = async () => {
        review.hidden = false;
        review.replaceChildren(h("p", { class: "insc-hint" }, "Building the mints…"));
        try {
          const m = await api("dunes.mint", req());
          // One client_ref for these mints, made once and sent again on a retry (as the etching's).
          const ref = `ui-dmint-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`, sent = { ...req(), send: true, client_ref: ref };
          const go = h("button", { class: "primary" }, `Mint ${m.mints}`), fail = h("p", { class: "msg bad", hidden: true });
          go.onclick = async () => {
            if (go.dataset.sure !== "1") { go.dataset.sure = "1"; go.textContent = `Yes, mint ${m.mints} for ${coins(m.cost, "doge")} (real DOGE)`; return; }
            go.disabled = true; fail.hidden = true;
            try {
              const s = await api("dunes.mint", sent);
              review.replaceChildren(h("p", { class: "msg ok" }, `Started: ${s.mints} mint${s.mints === 1 ? "" : "s"} of ${s.spaced_name}. Follow it under Jobs.`));
            } catch (x) {
              fail.hidden = false; fail.replaceChildren(`${x.message} `, h("span", { class: "insc-hint" }, "Mint again to retry these same mints: they are never sent twice."));
              go.disabled = false;
            }
          };
          review.replaceChildren(h("div", { class: "k" }, "Review"),
            h("table", { class: "insc-cost" },
              ...[["Dune", `${m.symbol || ""} ${m.spaced_name}`], ["Mints", `${m.mints} (${m.per_wallet} to each of ${m.wallets.length} wallet${m.wallets.length === 1 ? "" : "s"})`],
                ["Each mint gives", `${m.amount_per_mint}`], ["Received in all", m.received], ["Network fees", coins(m.fee, "doge")],
                ["The coins they sit on", coins(Number(m.postage) * Number(m.mints), "doge")], ["Total", coins(m.cost, "doge")]].map(([a, b]) => h("tr", {}, h("td", {}, a), h("td", {}, String(b))))),
            h("p", { class: "insc-hint" }, m.how),
            h("p", { class: "note warn" }, h("strong", {}, "Dogecoin is a mainnet: this spends real DOGE. "), "If others mint the last ones first, the arcade sends only the mints still left and your coins for the rest stay in your wallet."),
            fail, h("div", { class: "row" }, go));
        } catch (x) { review.replaceChildren(h("p", { class: "msg bad" }, x.message)); }
      };
      pick.hidden = false; requestAnimationFrame(() => pick.scrollIntoView({ block: "nearest", behavior: "smooth" }));
      pick.replaceChildren(h("div", { class: "k" }, `Mint ${d.symbol || ""} ${d.spaced_name}`),
        h("table", { class: "insc-cost" }, h("tr", {}, h("td", {}, "Amount per mint"), h("td", {}, amt)), h("tr", {}, h("td", {}, "Mints left"), h("td", {}, left === null ? "no cap" : left.toLocaleString()))),
        field("Mints per wallet", per), dest.el, out, h("div", { class: "row" }, btn));
      upd();
      pick.scrollIntoView({ behavior: "smooth", block: "nearest" });
    };
    load();
    // The picked dune's mint box (and its review) sit above the list, under the Etch / Mint buttons: always at the top.
    return [pick, review, h("div", { class: "card insc-pad" }, search, list, pager)];
  }

  // ---- Names (every chain) ----
  // Endings offered as chips, each chain's own first, then the common ones. Any "<name>.<ending>" can be typed.
  const COMMON_ENDS = ["ai", "x", "art", "nft", "gm", "fun", "lol", "meme", "memes", "ord", "ordinals", "coin", "cash", "pay", "bank", "dao",
    "web", "app", "game", "games", "play", "club", "vip", "king", "og", "fam", "labs", "lab", "io", "xyz", "crypto", "dev", "music", "film",
    "news", "shop", "store", "love", "life", "world", "earth", "space", "moon", "mars", "punk", "punks", "ape"];
  const CHAIN_ENDS = {
    doge: ["doge", "dogecoin", "dogefeed", "elon", "doginals", "dog", "shibe", "much", "wow", "such", "very", "kabosu", "shib", "inu", "bark",
      "woof", "pup", "puppy", "btc", "eth", "sol"],
    pep: ["pepe", "pepecoin", "pepinals", "frog", "kek", "feels", "ribbit", "rare", "based", "hop", "lily", "swamp", "toad", "smug", "comfy"],
    dgb: ["dgb", "digibyte", "digi", "byte", "digiasset", "digidollar", "dgbx", "blue", "fast", "secure"],
    ltc: ["ltc", "lite", "litecoin", "silver", "lit", "charlie", "mweb", "scrypt"],
    flop: ["flop", "flopcoin", "floppy", "disk", "flip", "save"],
    wjk: ["wojak", "wjk", "feels", "doomer", "bloomer", "coomer", "zoomer", "npc", "chad"],
    shic: ["shib", "shiba", "shibacoin", "inu", "shibe", "woof", "bark", "pup"],
  };
  const endsOf = (k) => {
    const own = CHAIN_ENDS[k] || CHAIN_ENDS[k.replace(/test$/, "")] || endingsOf(k);
    return [...own, ...COMMON_ENDS].filter((x, i, a) => a.indexOf(x) === i);
  };
  const nameValid = (n) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(n) && !/(map|maps|mep)$/.test(n.split(".")[1]);
  function names() {
    const k = st.chain;
    if (!CHAINS[k]) return [notHere()];
    const ends = endsOf(k);
    let focus = null;
    const rowsBox = h("div", { class: "insc-nrows" });
    const many = h("input", { type: "checkbox" }), other = h("input", { type: "checkbox" });
    const count = h("input", { type: "number", min: "1", max: "100", value: "2", class: "insc-num" });
    const countRow = h("label", { class: "insc-inline", hidden: true }, "How many wallets? ", count);
    const review = h("div", { class: "card insc-pad closable", hidden: true });
    const btn = h("button", { class: "primary", disabled: true }, "Inscribe");
    const rows = [];
    const recheck = () => {
      review.hidden = true;
      const seen = new Set();
      let good = rows.length > 0;
      for (const r of rows) {
        const n = r.name.value.trim().toLowerCase();
        const dup = n && seen.has(n); seen.add(n);
        if (dup) { r.state.replaceChildren(h("span", { class: "red" }, `${n} is in another row already.`)); good = false; }
        else if (r.state.dataset.free !== "1" || r.state.dataset.name !== n) good = false;
        if (r.addr && !addrOk(k, r.addr.value.trim())) good = false;
      }
      btn.disabled = !good;
    };
    const mkRow = (i, withAddr) => {
      const name = h("input", { type: "text", class: "insc-nname", placeholder: `anything.${ends[0]}`, autocomplete: "off", spellcheck: "false" });
      const addr = withAddr ? h("input", { type: "text", class: "insc-waddr", placeholder: many.checked ? `Wallet ${i + 1}: ${CHAINS[k]} address` : `${CHAINS[k]} address of the other wallet` }) : null;
      const state = h("div", { class: "insc-hint" });
      let t = null, seq = 0;
      const check = async () => {
        const n = name.value.trim().toLowerCase();
        state.dataset.free = "0"; state.dataset.name = n;
        if (!n) { state.replaceChildren(); recheck(); return; }
        if (!nameValid(n)) { state.replaceChildren(h("span", { class: "red" }, "A name is word.word: one dot, letters, digits and inner hyphens.")); recheck(); return; }
        if (claimQueued(k, n)) { state.replaceChildren(`${n} is already on its way from here.`); recheck(); return; }
        const my = ++seq;
        state.replaceChildren(`Checking ${n}…`);
        const s = await nameState(k, n);
        if (my !== seq) return;
        if (s.error) state.replaceChildren(h("span", { class: "red" }, `Couldn't check ${n}: ${s.error}`));
        else if (s.taken) state.replaceChildren(h("span", { class: "red" }, `${n} is taken`), s.owner ? ` (held by ${s.owner})` : "", ": try another.");
        else { state.dataset.free = "1"; state.replaceChildren(h("span", { class: "green" }, `${n} is free on ${CHAINS[k]}.`)); }
        recheck();
      };
      name.oninput = () => { clearTimeout(t); t = setTimeout(check, 400); recheck(); };
      name.onfocus = () => { focus = r; };
      if (addr) addr.oninput = () => { addr.classList.toggle("bad", !!addr.value.trim() && !addrOk(k, addr.value.trim())); recheck(); };
      const r = { name, addr, state, check, el: h("div", { class: "insc-nrow" }, h("div", { class: "insc-name-row" }, name, addr || ""), state) };
      if (addr) attachBook(addr, () => k);
      return r;
    };
    const draw = () => {
      const keep = rows.map((r) => [r.name.value, r.addr ? r.addr.value : ""]);
      rows.length = 0;
      const n = many.checked ? Math.max(1, Math.min(100, Math.floor(Number(count.value) || 1))) : 1;
      for (let i = 0; i < n; i++) {
        const r = mkRow(i, many.checked || other.checked);
        if (keep[i]) { r.name.value = keep[i][0]; if (r.addr) r.addr.value = keep[i][1]; }
        rows.push(r);
        if (r.name.value) r.check();
      }
      focus = rows[0];
      rowsBox.replaceChildren(...rows.map((r) => r.el));
      recheck();
    };
    other.onchange = () => { if (other.checked) many.checked = false; countRow.hidden = true; draw(); };
    many.onchange = () => { if (many.checked) other.checked = false; countRow.hidden = !many.checked; draw(); };
    count.oninput = draw;
    const chips = h("div", { class: "insc-chips" }, ...ends.map((e) => h("button", { class: "insc-chip", onclick: () => {
      const r = focus || rows[0];
      if (!r) return;
      const w = r.name.value.trim().split(".")[0] || "";
      r.name.value = `${w}.${e}`;
      r.name.focus();
      r.check();
    } }, "." + e)));
    btn.onclick = () => {
      const items = rows.map((r) => {
        const n = r.name.value.trim().toLowerCase();
        return { name: `Name · ${n}`, text: n, to: r.addr ? r.addr.value.trim() : "", claim: n };
      });
      textReview(review, items, items.length === 1 ? "Inscribe" : `Inscribe ${items.length} names`, k);
    };
    draw();
    return [h("div", { class: "card insc-pad" },
      h("div", { class: "k" }, `DNS names on ${CHAINS[k]}`),
      h("p", { class: "insc-hint" }, `These are written like a website's name (yourname.${ends[0]}) and live on this coin's chain; they aren't @handles. Type the name you want: anything.ending, one dot. The first claim of a name wins, so it's checked as you type (here, or on the mesh when this arcade doesn't keep the DNS names index) and again just before it is sent. Click an ending to use it.`),
      h("p", { class: "insc-hint" }, NAME_NOTE),
      rowsBox, chips,
      h("label", { class: "insc-check" }, other, " Inscribe to another wallet"),
      h("label", { class: "insc-check" }, many, " Send to several wallets (a name for each)"), countRow,
      h("p", { class: "insc-hint" }, `Without either box ticked, the names go to this arcade's ${CHAINS[k]} wallet.`),
      h("div", { class: "row" }, btn)), review];
  }

  // Dune jobs for the Jobs view (dunes.jobs), as cards: "Dune etched · NAME", "Dune mint · NAME (n of N)".
  // Token mint jobs (ord.mint_jobs): one card each, filling as its mints go out and into blocks, with Stop while it runs.
  async function mintJobCards() {
    let jobs = [];
    try { jobs = ((await api("ord.mint_jobs", { chain: st.chain })).jobs || []); } catch { return { cards: [], ids: [] }; }
    // A running job's mints show on its card, not one by one (a refused one still shows, with its own Stop).
    const ids = jobs.filter((j) => j.active).flatMap((j) => [...(j.ids || []), ...(j.current ? [j.current] : [])]);
    const cards = jobs.filter((j) => j.shown || j.active).map((j) => {
      const total = Number(j.count || 1), conf = Number(j.confirmed || 0), sent = Number(j.started || 0);
      const stop = h("button", { onclick: async () => {
        if (stop.dataset.sure !== "1") { stop.dataset.sure = "1"; stop.textContent = "Stop this job? Click again"; return; }
        try { const r = await api("ord.mint_job_stop", { id: j.id }); say("insc-jmsg", r.note || "Stopped."); } catch (e) { say("insc-jmsg", e.message, true); }
        refresh();
      } }, "Stop mint");
      return h("div", { class: "card insc-job" },
        h("div", { class: "insc-jhead" }, h("strong", {}, `${j.name || "Mint"} · ${sent} of ${total}`), h("span", { class: "insc-hint" }, `${CHAINS[j.chain] || j.chain} · ${conf} in blocks`)),
        h("div", { class: "insc-bar" }, h("i", { class: "m", style: `width:${100 * conf / total}%` }), h("i", { class: "s", style: `width:${100 * Math.max(0, sent - conf) / total}%` })),
        h("div", { class: j.state === "failed" ? "insc-hint red" : "insc-hint" }, j.note || ""),
        j.retrying ? h("div", { class: "insc-hint red" }, `Retrying: ${j.retrying}`) : "",
        j.active ? h("div", { class: "row" }, stop) : "");
    });
    return { cards, ids };
  }
  async function duneJobCards(open) {
    if (st.chain !== "doge") return [];
    let jobs = [];
    try { jobs = (await api("dunes.jobs", { chain: "doge" })).jobs || []; } catch { return []; }
    return jobs.filter((j) => open ? j.done !== true : true).map((j) => {
      const total = Number(j.total || 1), conf = j.kind === "dune-etch" ? (j.done ? 1 : 0) : Number(j.confirmed || 0), sent = j.kind === "dune-etch" ? 1 : Number(j.sent || 0);
      const title = j.kind === "dune-etch" ? `Dune etched · ${j.spaced_name}` : `Dune mint · ${j.spaced_name} (${conf} of ${total})`;
      return h("div", { class: "card insc-job" },
        h("div", { class: "insc-jhead" }, h("strong", {}, title), h("span", { class: "insc-hint" }, `Dogecoin · ${j.dune || ""}`)),
        h("div", { class: "insc-bar" }, h("i", { class: "m", style: `width:${100 * conf / total}%` }), h("i", { class: "s", style: `width:${100 * Math.max(0, sent - conf) / total}%` })),
        h("div", { class: "insc-hint" }, j.state || ""),
        j.kind === "dune-mint" && j.done !== true && j.stopped !== true ? h("div", { class: "row" }, (() => {
          const b = h("button", { onclick: async () => {
            if (b.dataset.sure !== "1") { b.dataset.sure = "1"; b.textContent = "Stop this job? Click again"; return; }
            try { const r = await api("dunes.job_stop", { id: j.id }); say("insc-jmsg", r.note || "Stopped."); } catch (e) { say("insc-jmsg", e.message, true); }
            refresh();
          } }, "Stop mint");
          return b;
        })()) : "");
    });
  }

  async function add(list) {
    const files = Array.from(list || []);
    // (A batch whose names all have a number comes in in number order: 1, 2, 10.)
    if (files.length > 1 && files.every((x) => num(x.name) !== null)) files.sort((a, b) => num(a.name) - num(b.name));
    const MAX = await loadMax(st.chain);
    for (const f of files) {
      if (f.size > MAX) { say("insc-msg", `${f.name} is ${f.size.toLocaleString()} bytes: at most ${MAX.toLocaleString()} a file.`, true); continue; }
      const bytes = new Uint8Array(await f.arrayBuffer());
      const type = typeOf(f.name, f.type);
      // Pictures as data: URLs (the window's CSP allows data:, not blob:).
      const pic = type.startsWith("image/") ? `data:${type};base64,${b64(bytes)}` : null;
      st.files.push({ name: f.name, type, bytes, data: b64(bytes), pic, added: performance.now() + Math.random() });
    }
    st.confirm = false;
    drawFiles();
    price();
  }

  function drawFiles() {
    const box = $("insc-files");
    if (!box) return;
    const card = $("insc-send");
    if (card) card.hidden = !st.files.length;
    const free = st.files.filter((x) => five(x.name) === null);
    const g = numberGaps();
    box.replaceChildren(
      g ? h("p", { class: g.ok ? "insc-hint" : "note warn" }, g.ok ? `Numbered files go out in number order, ${g.range}; the rest after them, in the order shown (↑ ↓ to move them).` : g.why) : "",
      ...ordered().map((f, i) => h("div", { class: "insc-file" },
      h("span", { class: "insc-n" }, String(i + 1)),
      f.pic ? h("img", { src: f.pic, alt: "" }) : h("span", { class: "insc-tile" }, (f.type.split("/")[1] || "file").slice(0, 5)),
      h("div", { class: "insc-fname" }, h("div", {}, f.name), h("div", { class: "insc-hint" }, `${f.bytes.length.toLocaleString()} bytes · ${f.type}${five(f.name) !== null ? ` · number ${String(five(f.name)).padStart(5, "0")}` : ""}`)),
      five(f.name) === null && free.length > 1 ? h("span", { class: "insc-move" },
        h("button", { class: "insc-x", title: "Move up", disabled: free.indexOf(f) === 0, onclick: () => moveFile(f, -1) }, "↑"),
        h("button", { class: "insc-x", title: "Move down", disabled: free.indexOf(f) === free.length - 1, onclick: () => moveFile(f, 1) }, "↓")) : "",
      h("button", { class: "insc-x", title: "Remove", onclick: () => { st.files = st.files.filter((x) => x !== f); st.confirm = false; drawFiles(); price(); } }, "×"))));
  }

  async function price() {
    const box = $("insc-review");
    if (!box) return;
    st.quotes = null;
    if (!st.files.length || !st.chain) { box.hidden = true; return; }
    box.hidden = false;
    box.replaceChildren(h("p", { class: "insc-hint" }, "Working out the cost…"));
    st.toAddr = "";
    try {
      // To another address or an @tag: a plain @name held on several chains asks which one first.
      let toIn = $("insc-to-on").checked ? $("insc-to").value.trim() : "";
      if (toIn) {
        const t = await pickTag(toIn);
        if (t === null) { box.replaceChildren(h("p", { class: "insc-hint" }, "Pick who it goes to.")); return; }
        if (t !== toIn) { $("insc-to").value = t; toIn = t; }
      }
      const qs = [];
      for (const f of ordered()) qs.push(await api("ord.inscribe_estimate", { chain: st.chain, data: f.data, encoding: "base64", contenttype: f.type, to: (toIn && !qs.length) ? toIn : undefined }));
      // The address it lands on, worked out once here: the files go there even if the tag changes hands meanwhile.
      st.toAddr = toIn ? String(qs[0].to || toIn) : "";
      st.quotes = qs;
      const sum = (k) => qs.reduce((a, q) => a + Number(q[k] || 0), 0);
      const f = await freeOf(st.chain);
      const total = sum("total"), txs = sum("transactions"), rounds = qs.reduce((a, q) => a + Number(q.rounds || 1), 0);
      const to = !toIn ? "" : st.toAddr !== toIn ? `${toIn} (${st.toAddr})` : toIn;
      const rows = [["Files", String(qs.length)], ["Data", `${sum("bytes").toLocaleString()} bytes in ${sum("pieces").toLocaleString()} pieces`],
        ["Transactions", txs.toLocaleString()], ["Network fees", coins(sum("fee"), st.chain)], [`The coin each one sits on (${qs.length} ×)`, coins(sum("postage"), st.chain)],
        ["Total", coins(total, st.chain)]];
      if (f) rows.push(["In your wallet", freeText(f, st.chain)]);
      // Short only when the whole wallet is known; a part known and too small can't tell (more may be there).
      const short = !!f && f.all && f.sum < total;
      const unsure = !!f && !f.all && f.sum < total;
      const real = realCoins(st.chain), testKey = st.chain + "test";
      const gaps = numberGaps(), gapped = !!gaps && !gaps.ok;
      box.replaceChildren(
        h("div", { class: "k" }, "Review"),
        real ? h("p", { class: "note warn" }, h("strong", {}, `${pickedName()} is a mainnet: this spends real ${unit(st.chain)}, and the inscription is permanent.`),
          CHAINS[testKey] ? ` To try it first, pick ${CHAINS[testKey]} in Chain above.` : "") : "",
        h("table", { class: "insc-cost" }, ...rows.map(([a, b]) => h("tr", {}, h("td", {}, a), h("td", {}, b)))),
        h("p", { class: "insc-hint" }, `Goes to ${to || "this wallet"}. ` + (rounds > qs.length
          ? `The network takes 25 waiting transactions at once, so this takes about ${rounds} blocks; the arcade sends the rest on its own, after a restart too.`
          : "Each file goes out at once; the next starts when a block holds the one before.")),
        short ? h("p", { class: "note warn" }, `Not enough ${unit(st.chain)}: ${coins(total - f.sum, st.chain)} more is needed.`) : "",
        unsure ? cantTell(f, st.chain) : "",
        st.confirm
          ? h("div", { class: "row" },
              h("button", { class: "primary", onclick: go }, `Yes, inscribe ${qs.length} file${qs.length === 1 ? "" : "s"} on ${pickedName()} for ${coins(total, st.chain)}${real ? " (real coins)" : ""}`),
              h("button", { onclick: () => { st.confirm = false; price(); } }, "Not now"))
          : h("div", { class: "row" }, h("button", { class: "primary", disabled: short || st.running || gapped, onclick: () => { st.confirm = true; price(); } }, st.running ? "Inscribing…" : gapped ? "Fix the numbers first" : "Inscribe")));
    } catch (e) { box.replaceChildren(h("p", { class: "msg bad" }, e.message)); }
  }

  // One file after another: the next once a block holds the one before's commit.
  async function go() {
    const gaps = numberGaps();
    if (gaps && !gaps.ok) { st.confirm = false; price(); return say("insc-msg", gaps.why, true); }
    const to = st.toAddr;
    // (runId, not run: run() below sends the queue.)
    const files = ordered(), runId = "run-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 7);
    const runName = files.length > 1 ? `${stemOf(files[0].name)} × ${files.length}` : files[0] ? files[0].name : "";
    st.queue.push(...files.map((f, i) => ({ ...f, chain: st.chain, to, run: runId, runName, runN: i + 1 })));
    st.files = []; st.confirm = false;
    drawFiles(); price();
    say("insc-msg", "Started. Follow it under Jobs; keep this window open until every file has started.");
    run();
  }

  async function run() {
    if (st.running) return;
    st.running = true;
    let last = null;
    try {
      while (st.queue.length) {
        if (last) {
          // Wait until the last file's first transaction (its commit) is out: the next one pays from its change, so a
          // run's files are one row in this order, as the Arcade Browser sends them. The network takes 25 waiting in
          // a row: the arcade refuses a commit past that ("after the next block"), and it is tried again below.
          for (;;) {
            const s = await api("ord.inscribe_status", { id: last }).catch(() => null);
            if (!s || s.state === "stopped" || s.state === "refused" || Number(s.sent || 0) >= 1 || Number(s.in_blocks || 0) >= 1 || s.state === "confirmed") break;
            await new Promise((r) => setTimeout(r, 3000));
          }
        }
        const f = st.queue[0];
        if (f.claim) {
          // A second claim of a name this session already sent (the list changed chain between two adds, say): the
          // first one wins, so this one would only pay.
          if (claimsSent.has(claimKey(f.chain, f.claim))) {
            st.queue.shift();
            say("insc-msg", `${f.claim} is already being claimed from here: the second claim was not sent, nothing paid.`, true);
            continue;
          }
          const s = await nameState(f.chain, f.claim);
          if (s.taken) {
            st.queue.shift();
            say("insc-msg", `${f.claim} was claimed by someone else first: not sent, nothing paid.`, true);
            continue;
          }
          // The check itself failed: whether the name is still free isn't known, and a claim that comes second pays
          // and means nothing. Stop this claim (not the rest of the queue) and say how to go on.
          if (s.error) {
            st.queue.shift();
            say("insc-msg", `${f.claim} couldn't be checked just before sending (${s.error}): not sent, nothing paid. Claim it again under DNS names once this arcade can read the chain's names.`, true);
            continue;
          }
        }
        try {
          const r = await api("ord.inscribe", { chain: f.chain, data: f.data, encoding: "base64", contenttype: f.type, to: f.to || undefined, name: f.name, nonce: f.nonce || undefined, client_ref: f.nonce || undefined, run: f.run || undefined, run_name: f.runName || undefined, run_n: f.runN || undefined });
          last = r.id;
          if (f.claim) claimsSent.add(claimKey(f.chain, f.claim));
          if (f.pic) { st.pics.set(r.id, f.pic); keepPic(r.id, f.pic); }
          st.queue.shift();
        } catch (e) {
          // The row is full (24 of this wallet's waiting): the rest go after the next block, not an error.
          const full = /waiting in a row/.test(e.message);
          say("insc-msg", full ? `${st.queue.length} file${st.queue.length === 1 ? "" : "s"} wait for the next block (24 of this wallet's transactions are waiting in a row); they go on by themselves.` : `${f.name}: ${e.message} (trying again in a minute)`, !full);
          await new Promise((r) => setTimeout(r, full ? 20000 : 60000));
        }
        if (st.view !== "inscribe") refresh();
      }
      say("insc-msg", "Every file has started. Each finishes on its own.");
    } finally { st.running = false; }
  }

  // Jobs (2026-12-10): Current (going out now) and Completed (every inscription made here that is all in blocks or was
  // stopped, and every dune etching and mint that is done: kept for good, newest first, 20 a page).
  st.jobsTab = "current"; st.jobsPage = 0;
  let jobsSig = "";
  const when = (t) => { const n = Number(t || 0); return n ? new Date(n > 1e12 ? n : n * 1000).toLocaleString() : ""; };
  async function drawJobs() {
    const box = $("insc-v-jobs");
    const tabs = h("div", { class: "insc-subs" }, ...[["current", "Current jobs"], ["done", "Completed jobs"]].map(([k, t]) =>
      h("button", { class: "insc-subb" + (st.jobsTab === k ? " on" : ""), onclick: () => { st.jobsTab = k; st.jobsPage = 0; jobsSig = ""; drawJobs(); } }, t)));
    if (st.jobsTab === "done") return drawDone(box, tabs);
    jobsSig = "";
    const all = await mine();
    // waiting: going out; retrying: its last try failed and the arcade tries again on its own; refused: the network
    // refused it for good, so it only waits to be stopped (its locked coins come back); sent: all out, not all in blocks.
    const mints = await mintJobCards();
    // A mint job's own inscriptions show on its card, not one by one.
    const inJob = new Set(mints.ids);
    const open = all.filter((j) => ["waiting", "retrying", "refused", "sent"].includes(j.state) && !(inJob.has(j.id) && ["waiting", "sent"].includes(j.state)));
    const queued = st.queue.filter((f) => f.chain === st.chain);
    const dunes = await duneJobCards(true);
    // Files still to start: one card that fills as they start (no list of names).
    const outRuns = new Set(open.map((j) => j.run).filter(Boolean));
    const alone = queued.filter((f) => !f.run || !outRuns.has(f.run));
    const qCard = alone.length ? h("div", { class: "card insc-job" },
      h("div", { class: "insc-jhead" }, h("strong", {}, alone[0].runName ? `${alone[0].runName.replace(/ × \d+$/, "")}: ${alone.length} waiting to start` : `${alone.length} waiting to start`), h("span", { class: "insc-hint" }, pickedName())),
      h("div", { class: "insc-bar" }, h("i", { class: "s", style: `width:${100 * (1 - queued.length / Math.max(queued.length, st.queueBig || queued.length))}%` })),
      h("div", { class: "insc-hint" }, "They start one after another; keep this window open until every one has.")) : "";
    if (!queued.length) st.queueBig = 0; else st.queueBig = Math.max(st.queueBig || 0, queued.length);
    box.replaceChildren(tabs,
      qCard,
      ...mints.cards,
      ...dunes,
      open.length || dunes.length || mints.cards.length || queued.length ? "" : h("p", { class: "insc-hint" }, `Nothing is going out on ${pickedName()} now. Finished jobs are under Completed jobs.`),
      ...groupJobs(open).flatMap((g) => {
        const waitingHere = g.run ? queued.filter((f) => f.run === g.run).length : 0;
        const runAll = g.run ? all.filter((j) => j.run === g.run) : g.files;
        // One file on its own: its own card, with its Stop button in sight.
        if (runAll.length === 1 && !waitingHere && g.kind === "Files") return [oneJob(g.files[0])];
        const n = runAll.length + waitingHere, done = runAll.filter((j) => j.state === "confirmed").length, out = runAll.length;
        const bad = g.files.filter((j) => j.state === "refused" || j.state === "retrying").length;
        return [h("div", { class: "card insc-job" },
          h("div", { class: "insc-jhead" }, h("strong", {}, groupTitle(g, n)), bad ? h("span", { class: "pill bad" }, `${bad} need${bad === 1 ? "s" : ""} a look`) : "", h("span", { class: "insc-hint" }, `${CHAINS[g.chain] || g.chain}`), h("span", { class: "insc-jright" }, idsButton({ ...g, files: runAll }))),
          h("div", { class: "insc-bar" }, h("i", { class: "m", style: `width:${100 * done / n}%` }), h("i", { class: "s", style: `width:${100 * Math.max(0, out - done) / n}%` })),
          h("div", { class: "insc-hint" }, `${done} of ${n} inscribed · ${out - done} going out${waitingHere ? ` · ${waitingHere} waiting to start (keep this window open)` : ""}`),
          filesList({ ...g, files: g.files }, oneJob))];
      }),
      h("p", { id: "insc-jmsg", class: "msg" }));
    function oneJob(j) {
        const sent = Number(j.sent || 0), total = Number(j.total || 1), mined = Number(j.in_blocks || 0);
        const stop = h("button", { class: j.state === "refused" ? "primary" : "", onclick: async () => {
          if (stop.dataset.sure !== "1") { stop.dataset.sure = "1"; stop.textContent = "Stop it? Click again"; return; }
          try { const r = await api("ord.inscribe_cancel", { id: j.id }); say("insc-jmsg", r.note || "Stopped."); } catch (e) { say("insc-jmsg", e.message, true); }
          refresh();
        } }, j.state === "refused" ? "Stop and get the coins back" : "Stop");
        const tag = { retrying: ["retrying", ""], refused: ["refused", " bad"] }[j.state];
        return h("div", { class: "card insc-job" },
          h("div", { class: "insc-jhead" }, h("strong", {}, j.name || j.id.slice(0, 16) + "…"), tag ? h("span", { class: "pill" + tag[1] }, tag[0]) : "", h("span", { class: "insc-hint" }, `${CHAINS[j.chain] || j.chain} · ${Number(j.bytes || 0).toLocaleString()} bytes`)),
          h("div", { class: "insc-bar" }, h("i", { class: "m", style: `width:${100 * mined / total}%` }), h("i", { class: "s", style: `width:${100 * Math.max(0, sent - mined) / total}%` })),
          h("div", { class: "insc-hint" }, `${mined} of ${total} in blocks · ${sent} sent · ${j.note || ""}`),
          h("div", { class: "row" }, j.state === "waiting" || j.state === "retrying" || j.state === "refused" ? stop : "", revealed(j) ? viewOn(j) : "", h("code", {}, j.id)));
    }
  }

  // Completed: every finished inscription on the picked coin (ord.inscribe_list pages, all of them) and its finished
  // dune jobs, newest first, 20 a page. The 4-second tick draws it again only when something in it changed.
  const PAGE_N = 20;
  let doneAt = 0;
  async function drawDone(box, tabs) {
    const chain = st.chain;
    // Read again at most every 30 s on the tick; a click (tab, page) clears jobsSig and reads it at once.
    if (jobsSig && Date.now() - doneAt < 30000 && box.querySelector(".insc-done")) return;
    doneAt = Date.now();
    let rows = [];
    for (let off = 0; ; off += 500) {
      const r = await api("ord.inscribe_list", { chain, offset: off, limit: 500 });
      rows = rows.concat((r.inscriptions || []).filter((j) => j.chain === chain));
      // A node before chain/offset paging (no "offset" in its answer): its one list is all there is.
      if (r.offset === undefined || off + 500 >= Number(r.total || 0)) break;
    }
    if (st.chain !== chain || st.jobsTab !== "done") return;
    // A job is done when none of its files is still going out (nor waiting to start in this window).
    const busyRuns = new Set([...rows.filter((j) => !["confirmed", "stopped"].includes(j.state) && j.run).map((j) => j.run), ...st.queue.map((f) => f.run).filter(Boolean)]);
    const done = groupJobs(rows.filter((j) => j.state === "confirmed" || j.state === "stopped")).filter((g) => !g.run || !busyRuns.has(g.run)).map((g) => ({ at: g.at, group: g }));
    if (chain === "doge") {
      try { for (const d of (await api("dunes.jobs", { chain })).jobs || []) if (d.done === true) done.push({ at: Number(d.at || 0), dune: d }); } catch { /* no dunes here */ }
    }
    done.sort((a, b) => b.at - a.at);
    const pages = Math.max(1, Math.ceil(done.length / PAGE_N));
    // (A page counts jobs, not files.)
    st.jobsPage = Math.min(st.jobsPage, pages - 1);
    const sig = chain + "|" + st.jobsPage + "|" + done.map((x) => x.group ? x.group.key + x.group.files.length : x.dune.id + x.dune.confirmed).join(",");
    if (sig === jobsSig && box.querySelector(".insc-done")) return;
    jobsSig = sig;
    const show = done.slice(st.jobsPage * PAGE_N, (st.jobsPage + 1) * PAGE_N);
    const pager = () => pages > 1 ? h("div", { class: "row insc-pager" },
      h("button", { disabled: st.jobsPage === 0, onclick: () => { st.jobsPage--; jobsSig = ""; drawJobs(); } }, "← Newer"),
      h("span", { class: "insc-hint" }, `Page ${st.jobsPage + 1} of ${pages} · ${done.length.toLocaleString()} done`),
      h("button", { disabled: st.jobsPage >= pages - 1, onclick: () => { st.jobsPage++; jobsSig = ""; drawJobs(); } }, "Older →")) : "";
    box.replaceChildren(tabs,
      done.length ? "" : h("p", { class: "insc-hint" }, `Nothing finished on ${pickedName()} from here yet.`),
      pager(),
      h("div", { class: "insc-done" }, ...show.map((x) => {
        if (x.dune) {
          const d = x.dune, etch = d.kind === "dune-etch";
          return h("div", { class: "card insc-job" },
            h("div", { class: "insc-jhead" }, h("strong", {}, etch ? `Dune etched · ${d.spaced_name || d.dune || ""}` : `Dune mint · ${d.spaced_name || d.dune || ""} (${Number(d.confirmed || 0)} of ${Number(d.total || d.sent || 0)})`),
              h("span", { class: "pill ok" }, "done"), h("span", { class: "insc-hint" }, `Dogecoin · ${when(d.at)}`)),
            h("div", { class: "insc-hint" }, [d.dune ? `dune ${d.dune}` : "", Number(d.skipped || 0) ? `${d.skipped} left out (the mints ran out)` : "", d.state || ""].filter(Boolean).join(" · ")));
        }
        const g = x.group, n = g.files.length, ok = g.files.filter((j) => j.state === "confirmed").length;
        const bytes = g.files.reduce((t, j) => t + Number(j.bytes || 0), 0);
        if (n === 1 && g.kind === "Files") {
          const j = g.files[0];
          return h("div", { class: "card insc-job" },
            h("div", { class: "insc-jhead" }, h("strong", {}, groupTitle(g)), h("span", { class: "pill" + (ok ? " ok" : " bad") }, ok ? "inscribed" : "stopped"),
              h("span", { class: "insc-hint" }, `${CHAINS[j.chain] || j.chain} · ${bytes.toLocaleString()} bytes · ${when(j.at)}`), h("span", { class: "insc-jright" }, idsButton(g))),
            j.note && !ok ? h("div", { class: "insc-hint" }, j.note) : "",
            h("div", { class: "row" }, ok ? viewOn(j) : "", h("code", {}, j.id)));
        }
        return h("div", { class: "card insc-job" },
          h("div", { class: "insc-jhead" }, h("strong", {}, groupTitle(g)), h("span", { class: "pill" + (ok === n ? " ok" : ok ? "" : " bad") }, ok === n ? "inscribed" : ok ? `${ok} of ${n} inscribed` : "stopped"),
            h("span", { class: "insc-hint" }, `${CHAINS[g.chain] || g.chain} · ${bytes.toLocaleString()} bytes · ${when(g.at)}`), h("span", { class: "insc-jright" }, idsButton(g))),
          filesList(g, (j) => h("div", { class: "row insc-frow" }, h("span", {}, j.name || ""), h("span", { class: "insc-hint" }, j.state === "confirmed" ? "inscribed" : "stopped"), j.state === "confirmed" ? viewOn(j) : "", h("code", {}, j.id))));
      })),
      pager());
  }

  // Download ids (2026-12-23): each run of files sent together (one Start) as one JSON file, its files in order: name,
  // inscription id, type, size, state. Runs from before runs were kept are put together by their file names (the
  // same name but for its five-digit number, sent within six hours of each other). Plain files only: no tokens, names
  // or map claims (small texts).
  const stemOf = (n) => String(n || "").replace(/\.[a-z0-9]{1,6}$/i, "").replace(/[-_ .]*\d{5}$|^\d{5}[-_ .]*/, "").trim() || String(n || "");
  // What a job is, for its card: "Files", "DRC-20 mint" (the chain's own format), "DNS names", "Maps".
  function jobKind(j) {
    const t = typeof j.text === "string" ? j.text : null;
    if (t) {
      const o = tokenOfText(t);
      if (o) return `${String(o.p).toUpperCase()} ${o.op}${o.tick != null ? " " + o.tick : ""}`;
      if (/^\d+\.[a-z]*(map|maps|mep)$/.test(t.trim())) return "Maps";
      if (nameOfText(t)) return "DNS names";
      return "Texts";
    }
    return "Files";
  }
  // The jobs as the user started them: every file of one Start is one job (its run). Older ones, from before runs were
  // kept, are put together by kind and name (files: the same name but for the five-digit number; texts: the same
  // kind), sent within six hours of each other. Newest first.
  function groupJobs(rows) {
    const out = new Map();
    for (const j of rows.slice().sort((a, b) => Number(a.at || 0) - Number(b.at || 0))) {
      const kind = jobKind(j), stem = kind === "Files" ? stemOf(j.name) : kind;
      let k = j.run;
      if (!k) {
        const last = [...out.values()].reverse().find((g) => !g.run && g.kind === kind && g.stem === stem && g.chain === j.chain && Number(j.at || 0) - g.at < 6 * 3600);
        k = last ? last.key : `old-${kind}-${stem}-${j.at}-${j.id}`;
      }
      if (!out.has(k)) out.set(k, { key: k, run: j.run || null, kind, stem, chain: j.chain, name: j.run_name || "", at: Number(j.at || 0), files: [] });
      const g = out.get(k);
      g.files.push(j);
      g.at = Math.max(g.at, Number(j.at || 0));
    }
    const groups = [...out.values()];
    for (const g of groups) g.files.sort((a, b) => (a.run_n != null && b.run_n != null ? a.run_n - b.run_n : Number(a.at || 0) - Number(b.at || 0)));
    return groups.sort((a, b) => b.at - a.at);
  }
  const groupTitle = (g, n = g.files.length) => (n > 1 || g.kind !== "Files" ? `${g.kind} × ${n}` : g.files[0].name || g.files[0].id.slice(0, 16) + "…");
  function downloadRun(g) {
    const doc = { run: g.name || groupTitle(g), kind: g.kind, chain: g.chain, files: g.files.map((j, i) => ({ n: j.run_n || i + 1, file: j.name || "", id: j.id, type: j.content_type || "", bytes: Number(j.bytes || 0), state: j.state })) };
    const a = h("a", { href: URL.createObjectURL(new Blob([JSON.stringify(doc, null, 2)], { type: "application/json" })), download: `${(g.name || g.stem || "files").replace(/[^\w.-]+/g, "-").replace(/-+/g, "-")}-ids.json` });
    document.body.append(a); a.click(); a.remove();
  }
  const idsButton = (g) => g.kind === "Files" ? h("button", { class: "insc-ids", onclick: () => downloadRun(g) }, "Download ids") : "";
  // Each file of a job, under "Show the files": its name, state and id. Left open when the list is drawn again (Jobs is
  // drawn every few seconds).
  const filesOpen = new Set();
  function filesList(g, each) {
    const d = h("details", { class: "insc-jfiles" }, h("summary", {}, `Show the ${g.files.length} ${g.kind === "Files" ? "files" : "inscriptions"}`));
    const fill = () => { if (d.children.length === 1) d.append(...g.files.map(each)); };
    if (filesOpen.has(g.key)) { d.open = true; fill(); }
    d.addEventListener("toggle", () => { if (d.open) { filesOpen.add(g.key); fill(); } else if (d.isConnected) filesOpen.delete(g.key); });
    return d;
  }

  // My inscriptions, sorted as the Wallet sorts what it holds (NFTs, Tokens, DNS names, Other inscriptions), each tab with its
  // count. Tokens are totals, a row a ticker (how many mints, how much), never a card for every mint.
  const MINE_TABS = [["nfts", "NFTs"], ["tokens", "Tokens"], ["names", "DNS names"], ["other", "Other inscriptions"]];
  const MINE_EMPTY = { nfts: "No pictures or pages inscribed from here yet.", tokens: "No token deploys, mints or transfers inscribed from here yet.",
    names: "No DNS names claimed from here yet.", other: "Nothing else inscribed from here yet." };
  const textOf = (j) => (typeof j.text === "string" ? j.text : st.texts.get(j.id));
  // A name claimed as plain text (name.doge) or as a name record ({"p":"dns","op":"reg","name":"name.doge"}).
  const nameIn = (text) => {
    const n = nameOfText(text);
    if (n) return n;
    try { const o = JSON.parse(text); return o && /^reg(ister)?$/i.test(o.op) && !/-20$/i.test(o.p) ? nameOfText(o.name) : null; } catch { return null; }
  };
  const mineKind = (j) => {
    const t = textOf(j);
    if (t !== undefined && tokenOfText(t)) return "tokens";
    if (t !== undefined && nameIn(t)) return "names";
    return /^(image\/|text\/html)/i.test(j.content_type || "") ? "nfts" : "other";
  };
  // Token amounts are decimal strings of any size: added as whole numbers of 18 decimals.
  const ONE18 = 10n ** 18n;
  const dec18 = (v) => { const m = /^(\d{1,40})(?:\.(\d{1,18}))?$/.exec(String(v ?? "").trim()); return m ? BigInt(m[1]) * ONE18 + BigInt((m[2] || "").padEnd(18, "0")) : 0n; };
  const show18 = (n) => { const f = (n % ONE18).toString().padStart(18, "0").replace(/0+$/, ""); return (n / ONE18).toLocaleString() + (f ? "." + f : ""); };
  const many = (n, one, more) => `${n.toLocaleString()} ${n === 1 ? one : more || one + "s"}`;

  let mineSig = "";
  async function drawMine() {
    const box = $("insc-v-mine"), chain = st.chain;
    const rows = await mine(true);
    if (st.chain !== chain || st.view !== "mine") return;
    // One stopped was never inscribed: it stays under Jobs, Completed jobs.
    const all = rows.filter((j) => j.state !== "stopped"), stopped = rows.length - all.length;
    if (!rows.length) { mineSig = ""; box.replaceChildren(h("p", { class: "insc-hint" }, `Nothing inscribed on ${pickedName()} from here yet. Pick another coin at the top to see its inscriptions.`)); return; }
    // A small text this arcade didn't give (an older one, or one it no longer keeps): read from the chain.
    for (const j of all) if (textOf(j) === undefined && /^(text\/plain|application\/json)/.test(j.content_type || "") && Number(j.bytes || 0) <= 1000 && revealed(j)) loadText(j);
    const by = { nfts: [], tokens: [], names: [], other: [] };
    for (const j of all) by[mineKind(j)].push(j);
    const tab = st.mineTab || MINE_TABS.map((t) => t[0]).find((k) => by[k].length) || "nfts";
    // The 4-second tick: drawn again only when something shown changed, so a card being hovered or focused doesn't
    // flicker and "Copied" stays.
    const sig = [chain, tab, st.mesh, stopped, MINE_TABS.map(([k]) => by[k].length)].join("|") + "|" + by[tab].map((j) => [j.id, j.state, j.sent, j.name, st.pics.get(j.id) ? 1 : 0].join(":")).join(",");
    if (sig === mineSig && box.querySelector(".insc-mine")) return;
    mineSig = sig;
    const going = by[tab].filter((j) => j.state !== "confirmed").length;
    const sum = (...parts) => h("p", { class: "insc-hint insc-sum" }, [...parts, going ? `${going.toLocaleString()} still going out` : ""].filter(Boolean).join(" · "));
    box.replaceChildren(
      h("div", { class: "wl-tabs insc-mine", role: "tablist" }, ...MINE_TABS.map(([k, t]) =>
        h("button", { type: "button", role: "tab", "aria-selected": String(k === tab), class: k === tab ? "on" : "", onclick: () => { st.mineTab = k; drawMine().catch((e) => say("insc-msg", e.message, true)); } },
          t, " ", h("span", { class: "insc-n" }, by[k].length.toLocaleString())))),
      ...(!by[tab].length ? [h("p", { class: "insc-hint" }, MINE_EMPTY[tab])]
        : tab === "tokens" ? mineTokens(by.tokens, sum) : tab === "names" ? mineNames(by.names, sum) : mineArt(by[tab], tab, sum)),
      h("p", { class: "insc-hint" }, `${many(all.length, "inscription")} made here on ${pickedName()}.`, stopped ? ` ${stopped.toLocaleString()} stopped before finishing: under Jobs, Completed jobs.` : ""));
  }

  // A row for each ticker: what was inscribed for it from here. A mint past a token's cap gives nothing and what was
  // minted may have been sent on, so the balance is the Wallet's to say.
  function mineTokens(list, sum) {
    const by = new Map();
    const n = { mint: 0, deploy: 0, transfer: 0 };
    for (const j of list) {
      const t = tokenOfText(textOf(j)), op = String(t.op).toLowerCase(), tick = String(t.tick), key = `${String(t.p).toUpperCase()} ${tick.toLowerCase()}`;
      if (!by.has(key)) by.set(key, { p: String(t.p).toUpperCase(), tick, mint: 0, deploy: 0, transfer: 0, amount: 0n, going: 0 });
      const r = by.get(key);
      if (!(op in n)) continue;
      n[op]++; r[op]++;
      if (op === "mint") r.amount += dec18(t.amt);
      if (j.state !== "confirmed") r.going++;
    }
    const rows = [...by.values()].sort((a, b) => b.mint - a.mint || a.tick.localeCompare(b.tick));
    return [
      sum(many(rows.length, "token"), many(n.mint, "mint"), many(n.deploy, "deploy"), n.transfer ? many(n.transfer, "transfer note") : ""),
      h("div", { class: "wl-rows" }, ...rows.map((r) => h("div", { class: "wl-row click", tabindex: "0", title: `Open ${r.tick} in the Explorer tab`, onclick: () => openExplorer("token", r.tick, st.chain) },
        h("span", { class: "ic" }, (r.tick.trim() || "?")[0].toUpperCase()),
        h("div", { class: "mid" }, h("div", {}, r.tick), h("div", { class: "s" },
          [r.p, r.mint ? many(r.mint, "mint") : "", r.deploy ? "deployed from here" : "", r.transfer ? many(r.transfer, "transfer note") : "", r.going ? `${r.going.toLocaleString()} still going out` : ""].filter(Boolean).join(" · "))),
        r.mint ? h("span", { class: "amt" }, `${show18(r.amount)} in mints`) : ""))),
      h("p", { class: "insc-hint" }, "The totals of what was inscribed from here. Your balances are in the Wallet, under Tokens."),
    ];
  }

  function mineNames(list, sum) {
    return [sum(many(list.length, "name")),
      h("div", { class: "wl-rows" }, ...list.map((j) => h("div", { class: "wl-row click", tabindex: "0", title: j.id, onclick: () => revealed(j) && openExplorer("inscription", j.id, j.chain) },
        h("span", { class: "ic" }, "🌐"),
        h("div", { class: "mid" }, h("div", {}, nameIn(textOf(j))), h("div", { class: "s" }, [when(j.at), j.id].filter(Boolean).join(" · "))),
        h("span", { class: "pill" + (j.state === "confirmed" ? " ok" : j.state === "refused" ? " bad" : "") }, MINE_STATE[j.state] || j.state))))];
  }

  const MINE_STATE = { confirmed: "inscribed", sent: "sent", waiting: "going out", retrying: "retrying", refused: "refused: stop it under Jobs" };
  // NFTs and the rest: each card is the art alone, edge to edge; its details and buttons come up over it on hover (or
  // keyboard focus): the state, the name, the chain and size, the inscription id on a line of its own, then Copy and View
  // on explorer.
  function mineArt(list, tab, sum) {
    const bytes = list.reduce((n, j) => n + Number(j.bytes || 0), 0);
    const size = bytes >= 1e6 ? `${(bytes / 1e6).toFixed(1)} MB` : `${Math.max(1, Math.round(bytes / 1000)).toLocaleString()} KB`;
    const pages = list.filter((j) => /^text\/html/i.test(j.content_type || "")).length, pics = list.length - pages;
    return [
      tab === "nfts" ? sum(pics ? many(pics, "picture") : "", pages ? many(pages, "page") : "", `${size} in all`) : sum(many(list.length, "file"), `${size} in all`),
      // A picture this arcade's own ord index doesn't hold yet (still being built, or not kept) came from an arcade keeping it.
      st.mesh && tab === "nfts" ? h("p", { class: "insc-hint" }, "Some pictures here come from other arcades on the mesh: this arcade's own inscription index doesn't hold them yet (still being built, or not kept here).") : "",
      h("div", { class: "insc-grid insc-art" }, ...list.map((j) => {
        const pic = st.pics.get(j.id) || own[j.id];
        const img = pic ? h("img", { src: pic, alt: j.name || "inscription" }) : h("span", { class: "insc-tile big" }, String(j.content_type || "").split("/")[1]?.split(";")[0].slice(0, 5) || "file");
        if (!pic && j.state === "confirmed" && String(j.content_type || "").startsWith("image/")) loadPic(j);
        const copy = h("button", { class: "insc-copy", onclick: (e) => {
          e.stopPropagation();
          if (navigator.clipboard) navigator.clipboard.writeText(j.id).then(() => { copy.textContent = "Copied"; setTimeout(() => { copy.textContent = "Copy ID"; }, 1500); }, () => {});
        } }, "Copy ID");
        return h("div", { class: "insc-cardi" + (j.state === "confirmed" ? " click" : ""), tabindex: "0", title: j.name || "",
          onclick: () => j.state === "confirmed" && openExplorer("inscription", j.id, j.chain) },
          h("div", { class: "insc-pic" }, img),
          // The state always shows (a refused one needs seeing without a hover).
          h("span", { class: "pill insc-state" + (j.state === "confirmed" ? " ok" : j.state === "refused" ? " bad" : "") }, MINE_STATE[j.state] || j.state),
          h("div", { class: "insc-over" },
            h("strong", { class: "insc-oname" }, j.name || "inscription"),
            h("div", { class: "insc-ometa" }, `${CHAINS[j.chain] || j.chain} · ${Number(j.bytes || 0).toLocaleString()} bytes`),
            h("code", { class: "insc-oid" }, j.id),
            h("div", { class: "insc-obtns" }, copy, revealed(j) ? viewOn(j) : "")));
      })),
    ];
  }

  // Every inscription made here on the picked coin, newest first. `kept`: a long list (more than a page) read in the last
  // 20 seconds will do.
  let mineKept = null;
  async function mine(kept) {
    const chain = st.chain;
    if (kept && mineKept && mineKept.chain === chain && mineKept.rows.length > 500 && Date.now() - mineKept.at < 20000) return mineKept.rows;
    let rows = [];
    for (let off = 0; ; off += 500) {
      const r = await api("ord.inscribe_list", { chain, offset: off, limit: 500 });
      rows = rows.concat((r.inscriptions || []).filter((j) => j.chain === chain));
      // A node before chain/offset paging (no "offset" in its answer): its one list is all there is.
      if (r.offset === undefined || off + 500 >= Number(r.total || 0)) break;
    }
    mineKept = { chain, rows, at: Date.now() };
    return rows;
  }

  // The first reveal is out (the commit and it: two sent), so the inscription has its id on the chain.
  const revealed = (j) => j.state === "confirmed" || Number(j.sent || 0) >= 2;
  // View on explorer: the Explorer tab, on the inscription's chain, at its page (until a block holds the first reveal,
  // the ord index may not know it yet).
  const viewOn = (j) => h("button", { class: "insc-copy", title: "Open this inscription in the Explorer tab", onclick: (e) => { e.stopPropagation(); openExplorer("inscription", j.id, j.chain); } }, "View on explorer");

  // A text or a picture came: My inscriptions drawn again once for all that come together.
  let redraw = 0;
  function redrawMine() {
    if (redraw || st.view !== "mine") return;
    redraw = setTimeout(() => { redraw = 0; if (st.view === "mine") drawMine().catch(() => {}); }, 300);
  }

  // A small text inscription's text (a name, a token operation), read from the chain when the list didn't give it.
  st.texts = new Map();
  const textBusy = new Set();
  async function loadText(j) {
    if (textBusy.has(j.id)) return;
    textBusy.add(j.id);
    try {
      const r = await api("explorer.inscription", { chain: j.chain, id: j.id });
      const c = (r && r.content) || {};
      if (c.kind === "text" && typeof c.text === "string") { st.texts.set(j.id, c.text); redrawMine(); }
    } catch { /* not readable yet: asked again on a later draw */ } finally { setTimeout(() => textBusy.delete(j.id), 30000); }
  }

  async function loadPic(j) {
    st.pics.set(j.id, "");
    try {
      const r = await api("explorer.inscription", { chain: j.chain, id: j.id });
      const c = (r && r.content) || {};
      // Small pictures come inline; bigger ones (and any from another arcade over 96 KB) as this arcade's /content/ link.
      const d = c.data && c.data.startsWith("data:image/") ? c.data : c.kind === "image" && c.src ? c.src : "";
      if (d) {
        st.pics.set(j.id, d);
        if (r._mesh) st.mesh = true;
        redrawMine();
      }
    } catch { /* not readable here yet */ }
  }

  // ---- Feed (D:// / DogeFeed Protocol): DogeFeed on Dogecoin, and the same records written by arcades elsewhere ----
  // This arcade's HTTP base, for a post's media (/content/<id>); worked out once.
  let feedHttp = null;
  const feedBase = async () => {
    if (feedHttp === null) {
      try { feedHttp = (typeof arcadeUrl === "function" ? arcadeUrl((await api("rpc.info")).url.replace(/\/rpc$/, "")) : ""); } catch { feedHttp = ""; }
    }
    return feedHttp;
  };
  const fcoin = (v) => `${(Number(v || 0) / 1e8).toLocaleString(undefined, { maximumFractionDigits: 8 })} ${(feedHere() || FEEDS.doge).coin}`;
  const feedAgo = (t) => {
    if (!t) return "";
    const s = Math.max(0, Math.floor(Date.now() / 1000 - (t > 1e12 ? t / 1000 : t)));
    if (s < 90) return `${s}s ago`; if (s < 5400) return `${Math.floor(s / 60)}m ago`; if (s < 172800) return `${Math.floor(s / 3600)}h ago`;
    return new Date((t > 1e12 ? t : t * 1000)).toLocaleDateString();
  };
  const feedWho = (ev) => {
    const a = ev.account || ev.author || "", handle = ev.account_handle || ev.handle;
    const nm = handle ? "@" + handle : (a.slice(0, 6) + "…" + a.slice(-4));
    return h("span", { class: "insc-fwho" }, nm);
  };
  const feedText = (t) => {
    const out = [];
    String(t || "").split(/(#[\w]+|@[\w.]+)/g).forEach((p) => out.push(/^[#@]/.test(p) ? h("b", { class: "insc-ftag" }, p) : p));
    return h("div", { class: "insc-ftext" }, ...out);
  };

  // A small confirm-then-send flow shared by Post, Like, Tip and Reply: preview shows the cost (nothing is signed),
  // then the arcade spends from its own Dogecoin wallet on the second click.
  async function feedConfirm(mountEl, preview, label, send, after) {
    mountEl.replaceChildren(h("span", { class: "insc-hint" }, "Working out the cost…"));
    let q;
    try { q = await preview(); } catch (e) { mountEl.replaceChildren(h("p", { class: "msg bad" }, e.message)); return; }
    const cost = Number(q.cost != null ? q.cost : (Number(q.fee || 0) + Number(q.network_fee || 0) + Number(q.recipient?.value || 0)));
    const caution = q.caution && q.caution.note;
    mountEl.replaceChildren(
      caution ? h("p", { class: "note warn" }, caution) : "",
      h("div", { class: "row" },
        h("button", { class: "primary", onclick: async (e) => {
          e.target.disabled = true; e.target.textContent = "Sending…";
          try { const r = await send(); mountEl.replaceChildren(h("p", { class: "msg" }, "Done.")); if (after) after(r); }
          catch (err) { mountEl.replaceChildren(h("p", { class: "msg bad" }, err.message)); }
        } }, `${label} for ${fcoin(cost)}`),
        h("button", { onclick: () => mountEl.replaceChildren() }, "Not now")));
  }

  function feedCard(ev) {
    const id = ev.inscription || ev.txid;
    const c = ev.counts || {};
    const chain = st.chain;
    const act = h("div", { class: "insc-fact" });
    const open = h("button", { class: "insc-copy", onclick: () => openExplorer("dfpost", id, chain) }, "Open");
    const likeBtn = h("button", { class: "insc-copy", onclick: () =>
      feedConfirm(act, () => api("dogefeed.act", { chain, op: "like", target: id }), "Like", () => api("dogefeed.act", { chain, op: "like", target: id, send: true }), () => drawFeed()) }, "♥ Like");
    const tipBtn = h("button", { class: "insc-copy", onclick: () => {
      const amt = h("input", { type: "text", class: "insc-ftip", placeholder: `${(FEEDS[chain] || FEEDS.doge).coin}, e.g. 5` });
      act.replaceChildren(amt, h("button", { class: "insc-copy", onclick: () => {
        const a = amt.value.trim(); if (!a) return;
        feedConfirm(act, () => api("dogefeed.act", { chain, op: "tip", target: id, amount: a }), "Tip", () => api("dogefeed.act", { chain, op: "tip", target: id, amount: a, send: true }), () => drawFeed());
      } }, "Tip"));
    } }, "🪙 Tip");
    const replyBtn = h("button", { class: "insc-copy", onclick: () => {
      const ta = h("textarea", { class: "insc-freply", rows: "2", placeholder: "Reply…" });
      act.replaceChildren(ta, h("button", { class: "insc-copy", onclick: () => {
        const t = ta.value.trim(); if (!t) return;
        feedConfirm(act, () => api("dogefeed.post", { chain, type: "comment", reply: id, text: t }), "Reply", () => api("dogefeed.post", { chain, type: "comment", reply: id, text: t, send: true }), () => drawFeed());
      } }, "Send reply"));
    } }, "💬 Reply");
    // A record is anyone's: media that isn't a list of inscription ids is not shown.
    const pics = (Array.isArray(ev.media) ? ev.media : []).filter((m) => /^[0-9a-f]{64}i\d+$/.test(String(m)));
    const media = pics.length
      ? h("div", { class: "insc-fmedia" }, ...pics.map((m) => h("img", { src: (feedHttp || "") + "/content/" + m, loading: "lazy", alt: "" }))) : "";
    return h("div", { class: "card insc-fcard" + (ev.valid ? "" : " bad") },
      h("div", { class: "insc-fhead" }, feedWho(ev), h("span", { class: "insc-fop" }, ev.type),
        h("span", { class: "insc-hint" }, (ev.height ? "#" + Number(ev.height).toLocaleString() : "") + (ev.status === "pending" ? ` · pending (${ev.confirmations || 0} conf)` : ""))),
      ev.target && ev.type !== "post" ? h("div", { class: "insc-fref" }, "→ ", h("code", {}, String(ev.target).slice(0, 12) + "…")) : "",
      ev.text ? feedText(ev.text) : "", media,
      h("div", { class: "insc-ffoot" },
        h("span", { class: "insc-hint" }, `♥ ${Number(c.likes || 0)}  💬 ${Number(c.comments || 0)}  ❝ ${Number(c.quotes || 0)}${c.tips && c.tips.n ? `  🪙 ${c.tips.coins || c.tips.doge} ${(FEEDS[chain] || FEEDS.doge).coin}` : ""}`),
        ev.valid ? h("span", { class: "insc-fok" }, "✓ valid") : h("span", { class: "insc-fbad", title: ev.reason || "" }, "✕ " + (ev.reason || "invalid"))),
      // Like, Reply and Tip act on a post; a like, follow or tip row only opens.
      h("div", { class: "insc-frow" }, ...(["post", "comment", "quote"].includes(ev.type) ? [likeBtn, replyBtn, tipBtn] : []), open), act);
  }

  async function drawFeed() {
    // The Inscribe view's Post page shows the same composer and feed as the Feed view.
    const box = st.view !== "feed" && st.mode === "post" && $("insc-flow") ? $("insc-flow") : $("insc-v-feed");
    st.feedDrawn = st.chain;
    if (!box) return;
    // A coin with no feed: say so and offer the feed coins here.
    const fd = feedHere();
    if (!fd) {
      let have = [];
      try { const l = await api("chains.list"); have = (l.chains || l || []).filter((c) => FEEDS[c.key] && (c.installed || c.borrowed)).map((c) => c.key); } catch { /* none */ }
      box.replaceChildren(h("div", { class: "card insc-pad" },
        h("p", {}, `${pickedName()} has no feed. D:// feeds: ${Object.values(FEEDS).filter((x) => !/testnet$/.test(x.name)).map((x) => `${x.name} on ${x.chain}`).join(", ")}.`),
        have.length ? h("div", { class: "row" }, ...have.map((k) => h("button", { onclick: () => switchTo(k) }, `${FEEDS[k].name} (${FEEDS[k].chain})`)))
          : h("p", { class: "note" }, `Add one of ${Object.values(FEEDS).filter((x) => !/testnet$/.test(x.name)).map((x) => x.chain).join(", ")} under Chains & Coins to use a feed.`)));
      return;
    }
    const chain = st.chain;
    await feedBase();
    // Composer: a post from this arcade's own Dogecoin wallet. The cost is shown before anything is signed.
    const ta = h("textarea", { class: "insc-fcompose", rows: "3", placeholder: `Say something on ${fd.name}…`, maxlength: "5000" });
    const tags = h("input", { type: "text", class: "insc-ftags", placeholder: "Tags, space-separated (optional)" });
    const cmount = h("div", {});
    const composer = h("div", { class: "card insc-pad" },
      h("div", { class: "k" }, `New ${fd.name} post`),
      ta, tags,
      h("p", { class: "insc-hint" }, `Posted as an ordinal on ${fd.chain}, signed and stamped by this arcade (its own ${fd.name} registrar). The registrar fee is 0.1 ${fd.coin} plus the network fee.`),
      h("div", { class: "row" }, h("button", { class: "primary", onclick: () => {
        const text = ta.value.trim(); if (!text) { cmount.replaceChildren(h("p", { class: "msg bad" }, "Write something first.")); return; }
        const tagList = tags.value.trim() ? tags.value.trim().split(/\s+/).map((t) => t.replace(/^#/, "")) : undefined;
        const body = { chain, type: "post", text, ...(tagList ? { tags: tagList } : {}) };
        feedConfirm(cmount, () => api("dogefeed.post", body), "Post", () => api("dogefeed.post", { ...body, send: true }),
          () => { ta.value = ""; tags.value = ""; drawFeed(); });
      } }, "Post")),
      cmount);

    // Whole-chain feed, newest first; needs the dogefeed index on this chain (here or on the mesh).
    const list = h("div", { class: "insc-feed" }, h("p", { class: "insc-hint" }, "Loading the feed…"));
    box.replaceChildren(composer, h("div", { class: "k insc-fsec" }, `Latest on ${fd.name}`), list);
    try {
      const r = await api("explorer.dogefeed", { chain, limit: 30 });
      const items = (r.activity && r.activity.items) || r.items || [];
      st.feedNext = (r.activity && r.activity.next) || r.next || null;
      if (st.chain !== chain) return; // another coin picked meanwhile
      list.replaceChildren(
        ...(items.length ? items.map(feedCard) : [h("p", { class: "insc-hint" }, `No ${fd.name} posts yet.`)]),
        st.feedNext ? h("div", { class: "row" }, h("button", { onclick: (e) => loadMore(e.target, list) }, "Load more")) : "");
    } catch (e) {
      list.replaceChildren(h("p", { class: "note" }, `The feed needs the D:// index on ${fd.chain} (here, or an arcade on the mesh keeping it). You can still post above. (${e.message})`));
    }
  }

  async function loadMore(btn, list) {
    if (st.feedBusy || !st.feedNext) return;
    st.feedBusy = true; btn.disabled = true; btn.textContent = "Loading…";
    try {
      const r = await api("explorer.dogefeed", { chain: st.chain, limit: 30, cursor: st.feedNext });
      const items = (r.activity && r.activity.items) || r.items || [];
      st.feedNext = (r.activity && r.activity.next) || r.next || null;
      btn.closest(".row")?.remove();
      items.forEach((ev) => list.append(feedCard(ev)));
      if (st.feedNext) list.append(h("div", { class: "row" }, h("button", { onclick: (e) => loadMore(e.target, list) }, "Load more")));
    } catch { btn.disabled = false; btn.textContent = "Load more"; }
    finally { st.feedBusy = false; }
  }

  async function refresh() {
    st.chain = picked()?.key || "";
    if (!built) st.drawn = st.chain;
    build();
    paint();
    drawPicker();
    drawWallet();
    // Another coin since the Inscribe view was drawn (build draws it once): drawn again for it.
    if (st.drawn !== st.chain) { st.drawn = st.chain; hs.files = []; siteMoved(); drawInscribe(); drawHelper(); }
    // The coin's file limit, asked once: the Files page's hint is drawn again with it.
    if (st.chain && !maxes[st.chain]) loadMax(st.chain).then(() => { if (maxes[st.chain] && maxes[st.chain] !== MAX_DEFAULT) drawFlow(false); });
    try {
      if (st.view === "jobs") await drawJobs();
      if (st.view === "mine") await drawMine();
      // The 4-second tick must not redraw the Feed: that rebuilt the composer and threw away what was being typed.
      // It is drawn on opening, on another coin, and after a post, like, reply or tip.
      if (st.view === "feed" && st.feedDrawn !== st.chain) await drawFeed();
    } catch (e) { say("insc-msg", e.message, true); }
  }

  // Another coin picked (the top of the window, ArcadeCore's Balances, the Chain menu here): the tab redraws for it.
  window.addEventListener("arcade:chain", () => { if (document.querySelector(".tab.on")?.id === "inscribe") refresh(); });

  // From the Explorer's Mint buttons: Inscribe opens on Mint with that token (or dune) picked, its amount (the most one
  // mint gives) filled in, so Mint is the next click. canMint: whether this chain's tokens (or dunes) can be minted here.
  function canMint(k, kind) { return kind === "dune" ? k === "doge" : !!TOKP[k]; }
  function mintFrom(k, kind, id) {
    st.pickMint = { k, kind, id };
    if (kind === "dune") goMode("dunes", "mint"); else if (k === "doge") goMode("drc20", "mint"); else goMode("token", "mint");
    if (typeof goTab === "function") goTab("inscribe");
  }
  // From Kiko (kiko.js): a page of the Inscribe view opened on chain `k` with what the person asked for typed in, as they
  // would have typed it: `v` is a name, a ticker, how many items, or a website's {name, files: [{name, bytes}]}. Nothing is
  // priced, signed or sent from here: Check and Yes are the person's. Answers "", or why it wasn't done.
  async function fill(page, k, v) {
    const name = CHAINS[k] || k;
    // (ARCADE testnet has names of its own, on a page of its own: drawArcade.)
    if (k === "arctest" && page === "names") {
      switchTo(k);
      if (picked()?.key !== k) return "ARCADE testnet isn't on this arcade yet. Open Chains & Coins and tick Borrow beside it first.";
      goTab("inscribe");
      await refresh();
      Object.assign(arcSt, { mode: "name", name: v, quote: null, done: null, err: "" });
      show("inscribe"); await drawInscribe();
      return "";
    }
    if (!(await chainsHere()).includes(k)) return `${name} isn't on this arcade yet. Open Chains & Coins and tick Borrow beside it first.`;
    if (page === "mint" && !canMint(k, "token")) return `Tokens on ${name} can't be minted from here.`;
    switchTo(k);
    if (picked()?.key !== k) return `${name} couldn't be picked just now. Try again in a moment.`;
    goTab("inscribe");
    await refresh();
    // (The coin's file limit, before the page is drawn: it draws the page again when it comes, and what is typed in would go.)
    if (!maxes[k]) await loadMax(k);
    if (page === "site") Object.assign(site, { kind: "site", name: v.name, files: [], entry: "/index.html", mounts: [], state: null, prev: null, legacy: false, lid: "", lstate: null, kiko: true });
    if (page === "collection") {
      col.supply = v;
      // (Five kinds of parts to begin with, the last one missing from some items: all of it can be changed there.)
      if (!col.layers.length) col.layers = ["background", "body", "eyes", "mouth", "hat"].map((n) => ({ name: n, traits: [], optional: n === "hat" ? 0.4 : 0 }));
    }
    st.mode = page;
    if (page === "mint") {
      st.pickMint = { k, kind: "token", id: v };
      if (k === "doge") { st.mode = "drc20"; st.drcSub = "mint"; } else { st.mode = "token"; st.tokSub = "mint"; }
    }
    show("inscribe");
    await drawInscribe();
    if (page === "names") { const f = document.querySelector("#insc-flow .insc-nname"); if (f) { f.value = v; f.oninput(); } }
    if (page === "site") {
      await addSiteFiles(v.files.map((f) => ({ f: new File([f.bytes], f.name), path: f.name })));
      await checkSiteName();
      $("insc-kiko-note")?.scrollIntoView({ block: "start" });
      return "";
    }
    $("insc-v-inscribe").scrollIntoView({ block: "start" });
    return "";
  }
  return { refresh, canMint, mintFrom, fill, takes: (k) => !!CHAINS[k], endingOf: (k) => endingsOf(k)[0] };
})();

async function refreshInscribe() { await INSC.refresh(); }
