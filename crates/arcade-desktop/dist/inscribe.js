// Inscribe tab: ord inscriptions of any size (up to 400 kB a file) from this arcade's wallet: the Doginals way on a
// chain the ord index reads by scriptSig, the Taproot way on Litecoin (docs/DOGINALS.md). Four views:
//   Inscribe          files (dropped or picked), the chain, where they go, the full cost, then a yes;
//   Jobs              inscriptions still going out (or retrying, or refused) or not all in blocks yet, with Stop;
//   My inscriptions   everything inscribed from here, with a picture once a block holds it;
//   Feed              D:// posts: DogeFeed on Dogecoin, DigiFeed on DigiByte (write, like, reply, tip; each costed first).
// All four follow the coin picked at the top of the window (as the Wallet and Explorer do): the chain inscribed on, and
// the jobs and inscriptions shown, are that coin's. The Chain menu here picks the window's coin.
// Several files go one after another: the next starts once a block holds the one before's first transaction (its
// commit), so no row of waiting transactions grows past what the network takes (25). Each file, once started,
// finishes on its own in the arcade (after a restart too); the ones not started yet wait for this window.
"use strict";
const INSC = (() => {
  // Litecoin (and its testnet) is the Taproot ord kind: one commit, one reveal (docs/DOGINALS.md).
  const CHAINS = { doge: "Dogecoin", pep: "Pepecoin", peptest: "Pepecoin testnet", dgb: "DigiByte", dgbtest: "DigiByte testnet", flop: "Flopcoin", wjk: "Wojakcoin", shic: "Shibacoin", ltc: "Litecoin", ltctest: "Litecoin testnet" };
  const MAX = 400000;
  // D:// feeds, composed and read here on the coin picked at the top: DogeFeed on Dogecoin, DigiFeed (the same records,
  // written by arcades) on DigiByte and its testnet. arcaded's dogefeed.post / dogefeed.act / explorer.dogefeed take
  // the chain. On another coin the Feed view offers the ones here.
  const FEEDS = { doge: { name: "DogeFeed", coin: "DOGE", chain: "Dogecoin" }, dgb: { name: "DigiFeed", coin: "DGB", chain: "DigiByte" },
    dgbtest: { name: "DigiFeed", coin: "DGB", chain: "DigiByte testnet" } };
  const feedHere = () => FEEDS[st.chain];
  const st = { mesh: false, view: "helper", files: [], chain: "", quotes: null, queue: [], running: false, confirm: false, list: [], pics: new Map(), feedNext: null, feedBusy: false, feedDrawn: null, toAddr: "" };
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

  // Number order when every name has a number (1, 2, 10), else the order they were added.
  function ordered() {
    const f = st.files.slice();
    if (f.length > 1 && f.every((x) => num(x.name) !== null)) f.sort((a, b) => num(a.name) - num(b.name) || a.added - b.added);
    return f;
  }

  function build() {
    if (built) return;
    built = true;
    const root = $("inscribe");
    root.replaceChildren(
      // The box at the top, in the picked chain's colours (paint()): what this is, the chain menu, the wallet's coins.
      h("div", { class: "card insc-hero" },
        h("div", { class: "insc-hero-l" },
          h("span", { class: "insc-pill", id: "insc-pill" }, "Ordinals"),
          h("h1", {}, "Inscribe"),
          h("p", {}, "Put files on chain for good as ordinals from this arcade's wallet: the Doginals way, or on Litecoin the Taproot way. You see the full cost before anything is signed."),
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
    wjk: ["#e0b25a", "#1c1405"], shic: ["#f29a3d", "#1d0f02"] };
  const rgb = (hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)).join(", ");
  function paint() {
    const root = $("inscribe");
    const t = TINTS[st.chain];
    // No inscribing chain picked: the theme's accent (style.css), never Dogecoin's yellow.
    if (!t) { for (const v of ["--ic", "--ic-ink", "--ic-rgb"]) root.style.removeProperty(v); }
    else { root.style.setProperty("--ic", t[0]); root.style.setProperty("--ic-ink", t[1]); root.style.setProperty("--ic-rgb", rgb(t[0])); }
    const pill = $("insc-pill");
    if (pill) pill.textContent = CHAINS[st.chain] ? `${CHAINS[st.chain]} · ${st.chain === "ltc" || st.chain === "ltctest" ? "Ordinals" : "Doginals"}` : "Ordinals";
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

  async function drawInscribe() {
    const box = $("insc-v-inscribe");
    const have = await chainsHere();
    if (!have.length) {
      box.replaceChildren(h("p", { class: "note warn" }, "No chain that takes ord inscriptions from here is installed or borrowed. Add Dogecoin, Pepecoin, DigiByte, Flopcoin, Wojakcoin, Shibacoin or Litecoin under Chains & Coins."));
      return;
    }
    // The picked coin takes no inscriptions from here (Bitcoin, ARCADE, a chain not installed or borrowed): say so, and offer the ones that do.
    if (!have.includes(st.chain)) {
      box.replaceChildren(h("div", { class: "card insc-pad" },
        h("p", {}, `${pickedName()} takes no inscriptions from here. Pick a coin that does:`),
        h("div", { class: "row" }, ...have.map((k) => h("button", { onclick: () => switchTo(k) }, CHAINS[k])))));
      return;
    }
    const fileIn = h("input", { type: "file", multiple: true, hidden: true, onchange: (e) => add(e.target.files) });
    const drop = h("div", { class: "insc-drop", tabindex: "0", role: "button",
      onclick: () => fileIn.click(),
      onkeydown: (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); fileIn.click(); } },
      ondragover: (e) => { e.preventDefault(); drop.classList.add("over"); },
      ondragleave: () => drop.classList.remove("over"),
      ondrop: (e) => { e.preventDefault(); drop.classList.remove("over"); add(e.dataTransfer.files); } },
      h("strong", {}, "Drop files here"), " or click to choose them", h("br"),
      h("span", { class: "insc-hint" }, `Each file becomes one inscription, up to ${MAX.toLocaleString()} bytes. Named 1, 2, 3 …, they go in number order.`));
    const toOn = h("input", { type: "checkbox", id: "insc-to-on", onchange: (e) => { $("insc-to").hidden = !e.target.checked; price(); } });
    const to = h("input", { type: "text", id: "insc-to", hidden: true, placeholder: "An address or @tag on the same chain", onchange: price });
    box.replaceChildren(
      nameCard(),
      h("div", { class: "card insc-pad" }, drop, fileIn, h("div", { id: "insc-files", class: "insc-files" })),
      h("div", { class: "card insc-pad" },
        h("div", { class: "insc-two" },
          h("label", { class: "insc-check" }, toOn, " Inscribe to another address")),
        to),
      h("div", { class: "card insc-pad", id: "insc-review", hidden: true }),
      h("p", { id: "insc-msg", class: "msg" }));
    drawFiles();
    price();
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
    { k: "name", icon: "@", t: "A name", d: "Claim a name in this chain's own dns format (a tiny text inscription). The first claim wins." },
    { k: "library", icon: "⧉", t: "A library", d: "Code or art many people reuse: inscribed once as a block set (a deploy), mounted by its id by any site. Never inscribed twice." },
    { k: "token", icon: "◎", t: "A token", d: "Deploy, mint or send a token in this chain's -20 format (drc-20, prc-20, dgb-20, ltc-20 …)." },
    { k: "post", icon: "✎", t: "A post", d: "A D:// post on DogeFeed or DigiFeed: write, reply, like, tip." },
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
    for (const file of Array.from(list || [])) {
      if (file.size > MAX) { say("insc-help-msg", `${file.name} is ${file.size.toLocaleString()} bytes: at most ${MAX.toLocaleString()} a file.`, true); continue; }
      const bytes = new Uint8Array(await file.arrayBuffer());
      const type = typeOf(file.name, file.type);
      const pic = type.startsWith("image/") ? `data:${type};base64,${b64(bytes)}` : null;
      const f = { name: file.name, type, bytes, pic, state: "checking" };
      if (pic && type !== "image/svg+xml") f.dims = await dims(pic);
      if (hs.files.some((x) => x.name === f.name && x.bytes.length === f.bytes.length)) continue;
      hs.files.push(f);
    }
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
    return h("div", { class: "insc-file" + (f.found && !f.use ? " insc-reused" : "") }, tile,
      h("div", { class: "insc-fname" }, h("div", {}, f.name), h("div", { class: "insc-hint" }, ...what)),
      h("button", { class: "insc-x", title: "Remove", onclick: () => { hs.files = hs.files.filter((x) => x !== f); drawHelper(); } }, "×"));
  }

  function fileFlow() {
    const fileIn = h("input", { type: "file", multiple: true, hidden: true, onchange: (e) => helpAdd(e.target.files) });
    const drop = h("div", { class: "insc-drop", tabindex: "0", role: "button", onclick: () => fileIn.click(),
      onkeydown: (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); fileIn.click(); } },
      ondragover: (e) => { e.preventDefault(); drop.classList.add("over"); }, ondragleave: () => drop.classList.remove("over"),
      ondrop: (e) => { e.preventDefault(); drop.classList.remove("over"); helpAdd(e.dataTransfer.files); } },
      h("strong", {}, "1. Drop your files here"), " or click to choose them", h("br"),
      h("span", { class: "insc-hint" }, `Up to ${MAX.toLocaleString()} bytes a file. Each is looked up on ${pickedName()} by its bytes before anything is paid.`));
    const done = hs.files.filter((f) => f.state === "done" && !f.dup);
    const send = done.filter((f) => f.use), reused = done.filter((f) => f.found && !f.use);
    const saved = reused.reduce((a, f) => a + f.bytes.length, 0);
    const sizes = hs.files.filter((f) => f.dims).map((f) => f.dims.join("x"));
    const sameSize = sizes.length >= 4 && sizes.every((s) => s === sizes[0]);
    const parts = [h("div", { class: "card insc-pad" }, drop, fileIn, h("div", { class: "insc-files" }, ...hs.files.map(fileRow)))];
    if (sameSize) parts.push(h("p", { class: "note" }, h("strong", {}, `These ${sizes.length} pictures are all ${sizes[0]}: `),
      "if they are items of a set, a collection is far smaller (one sheet of parts and a table, each item drawn from them). ",
      h("button", { class: "insc-copy", onclick: () => { hs.kind = "collection"; drawHelper(); } }, "How a collection is laid out")));
    if (hs.files.length) parts.push(h("div", { class: "card insc-pad" },
      h("div", { class: "k" }, "2. What goes on chain"),
      h("p", {}, send.length ? `${send.length} new file${send.length === 1 ? "" : "s"}, ${kb(send.reduce((a, f) => a + f.bytes.length, 0))}.` : "Nothing new to inscribe.",
        reused.length ? ` ${reused.length} already on chain and used by id (${kb(saved)} not paid for again).` : ""),
      // ARCADE's own inscriptions aren't sent from this tab (the Inscribe view is ord on coin chains): say where.
      !CHAINS[st.chain] && send.length ? h("p", { class: "note" }, `${pickedName()} takes its own Arcade inscriptions from Apps (publish), not from this tab. The lookup above still tells you what is already there.`) : "",
      h("div", { class: "row" },
        h("button", { class: "primary", disabled: !send.length || !CHAINS[st.chain] || hs.files.some((f) => f.state === "checking"), onclick: () => {
          for (const f of send) st.files.push({ name: f.name, type: f.type, bytes: f.bytes, data: b64(f.bytes), pic: f.pic, added: performance.now() + Math.random() });
          hs.files = []; st.confirm = false; show("inscribe"); drawFiles(); price();
        } }, "3. See the cost and send"),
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
          s.err ? h("span", { class: "red" }, s.err) :
          s.id ? h("span", {}, s.wait ? "sent; waiting for a block before the next…" : "sent", " ", h("code", {}, String(s.id).slice(0, 12) + "…"), s.note ? h("span", { class: "insc-hint" }, ` (${s.note})`) : "") :
          s.busy ? h("span", { class: "insc-hint" }, "sending…") :
          s.wait ? h("span", { class: "insc-hint" }, s.note || "waiting…") :
          h("span", { class: "insc-hint" }, `${s.size ? kb(s.size) + " · " : ""}waiting its turn`)))),
        job.done ? h("div", {}, h("p", { class: "green" }, "Every step has gone out. Each one finishes on its own in the arcade (Jobs shows them)."), after ? after(job) : "",
          h("button", { onclick: () => { saveJob(null); hs.job = null; drawHelper(); } }, "Close"))
          : h("div", { class: "row" },
              // Start or Resume: the cost and the mainnet warning first, every time (a kept job is checked again).
              h("button", { class: "primary", disabled: hs.running, onclick: () => { rv.hidden = false; reviewJob(job, rv); } }, hs.running ? "Sending…" : left === job.steps.length ? "Start" : "Resume"),
              hs.running ? "" : h("button", { onclick: () => { if (confirm("Forget this job here? Inscriptions already sent go on in the arcade.")) { saveJob(null); hs.job = null; drawHelper(); } } }, "Forget it")),
        rv);
    };
    draw();
    return box;
  }
  // Review a job (cost, what's reused, the mainnet warning), then save it and show its steps.
  async function reviewJob(job, mount) {
    mount.replaceChildren(h("p", { class: "insc-hint" }, "Working out the cost…"));
    try {
      job.v = job.v || JOBV;
      if (job.v !== JOBV) throw new Error("This job was kept by an older Inscribe tab and can't be resumed safely: Forget it and build it again (what it already sent goes on in the arcade).");
      const q = await quoteJob(job);
      const f = await freeOf(job.chain);
      const reused = job.steps.filter((s) => s.reused);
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
          h("tr", {}, h("td", {}, "Network fees"), h("td", {}, coins(q.fee, job.chain))),
          h("tr", {}, h("td", {}, "Total"), h("td", {}, coins(q.total, job.chain))),
          f ? h("tr", {}, h("td", {}, "In your wallet"), h("td", {}, freeText(f, job.chain))) : ""),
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
  // A file as a step: looked up by its bytes first (used by id when it is on chain).
  async function fileStep(label, type, bytes, to) {
    const sha = await shaHex(bytes);
    let found = null;
    try { const r = await findSha(sha); if (r.found) found = r; } catch { /* lookup not here */ }
    return found ? { label, type, id: String(found.id), reused: true, size: bytes.length, sha }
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
    const rev = h("div", { class: "card insc-pad" });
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
  const site = { kind: "site", name: "", files: [], entry: "/index.html", mounts: [], title: "", version: "", license: "", about: "", state: null, shelf: null };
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
    await Promise.all(site.files.filter((x) => x.state === "checking").map(async (x) => {
      x.sha = await shaHex(x.bytes);
      try { const r = await findSha(x.sha); x.found = r.found ? String(r.id) : null; } catch { x.found = null; }
      x.state = "done";
    }));
    drawHelper();
  }
  async function checkSiteName() {
    const n = site.name.trim().toLowerCase();
    site.state = null;
    if (!n) return drawHelper();
    if (!nameOk(n)) { site.state = { bad: `${n} isn't a name the names index takes.` }; return drawHelper(); }
    const s = await nameState(st.chain, n);
    if (s.error) site.state = { bad: `Couldn't check ${n}: ${s.error}` };
    else if (!s.taken) site.state = { free: true };
    else {
      const mine = await myAddresses(st.chain);
      let holder = null;
      try { const r = await api("explorer.site", { chain: st.chain, name: n }); holder = r.holder || null; site.prev = r.site?.id || null; } catch { /* sites not read here */ }
      site.state = holder && mine.includes(holder) ? { mine: true, holder } : { bad: `${n} is held by ${s.owner || holder || "someone else"}.` };
    }
    drawHelper();
  }
  function siteFlow(kind) {
    if (!CHAINS[st.chain]) return [notHere()];
    if (site.kind !== kind) Object.assign(site, { kind, files: [], mounts: [], state: null, name: "" });
    const lib = kind === "library";
    const parts = [];
    // 1. Name.
    const nm = h("input", { type: "text", value: site.name, placeholder: lib ? "optional, e.g. three.dgb" : `yours.${endingsOf(st.chain)[0]}`,
      oninput: (e) => { site.name = e.target.value; clearTimeout(site.t); site.t = setTimeout(checkSiteName, 500); } });
    const ns = site.state;
    parts.push(h("div", { class: "card insc-pad" }, h("div", { class: "k" }, lib ? "1. What it is" : "1. The name"),
      lib ? h("div", { class: "insc-grid2" },
        field("Title", h("input", { type: "text", value: site.title, placeholder: "three.js", oninput: (e) => { site.title = e.target.value; } })),
        field("Version", h("input", { type: "text", value: site.version, placeholder: "1.0.0", oninput: (e) => { site.version = e.target.value.trim(); } }), "Its files go under /<version>/, so later versions sit beside it."),
        field("License", h("input", { type: "text", value: site.license, placeholder: "MIT", oninput: (e) => { site.license = e.target.value; } })),
        field("Name (optional)", nm, "Without a name it is used by its deploy id; with one, people find it by name.")) : field("Name", nm),
      ns?.bad ? h("p", { class: "red" }, ns.bad) : ns?.free ? h("p", { class: "green" }, `${site.name.trim().toLowerCase()} is free: it is claimed as the first step.`) : ns?.mine ? h("p", { class: "green" }, "You hold it: the deploy goes to the address holding it.") : ""));
    // 2. Files.
    const dirIn = h("input", { type: "file", multiple: true, hidden: true, webkitdirectory: true, onchange: (e) => addSiteFiles(Array.from(e.target.files).map((f) => ({ f, path: f.webkitRelativePath || f.name }))) });
    const drop = h("div", { class: "insc-drop", tabindex: "0", role: "button", onclick: () => dirIn.click(),
      ondragover: (e) => { e.preventDefault(); drop.classList.add("over"); }, ondragleave: () => drop.classList.remove("over"),
      ondrop: async (e) => {
        e.preventDefault(); drop.classList.remove("over");
        const out = [];
        for (const it of Array.from(e.dataTransfer.items || [])) { const en = it.webkitGetAsEntry && it.webkitGetAsEntry(); if (en) await readEntry(en, "", out); }
        addSiteFiles(out);
      } }, h("strong", {}, "2. Drop the folder here"), " or click to choose it", h("br"),
      h("span", { class: "insc-hint" }, "Pages link to each other by relative paths. Every file is looked up by its bytes: what's already on chain is used, not inscribed again."));
    const done = site.files.filter((x) => x.state === "done");
    const fresh = done.filter((x) => !x.found), reused = done.filter((x) => x.found);
    parts.push(h("div", { class: "card insc-pad" }, drop, dirIn,
      site.files.length ? h("table", { class: "insc-cost insc-map" }, ...site.files.sort((a, b) => a.path.localeCompare(b.path)).map((x) => h("tr", {},
        h("td", {}, h("code", {}, (lib && site.version ? `/${site.version}` : "") + x.path)),
        h("td", {}, x.state !== "done" ? "looking it up…" : x.found ? h("span", { class: "green" }, "on chain, used by id") : `new · ${kb(x.bytes.length)}`),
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
    // 4. Check + send.
    const rev = h("div", { class: "card insc-pad" });
    rev.hidden = true;
    const can = done.length === site.files.length && site.files.length && (lib || ns?.free || ns?.mine) && !(ns?.bad) && (!lib || site.title.trim());
    parts.push(h("div", { class: "row" }, h("button", { class: "primary", disabled: !can, onclick: async () => {
      const chain = st.chain, name = site.name.trim().toLowerCase();
      const to = ns?.mine ? ns.holder : undefined;
      const steps = [];
      // The claim's check is made again just before it is sent (first claim wins), from its name, also after a reload.
      if (name && ns?.free) steps.push({ label: `Claim ${name}`, type: "text/plain;charset=utf-8", data: b64(enc(name)), size: name.length, claimName: name, check: true });
      const pre = lib && site.version ? `/${site.version}` : "";
      const map = {}, sha = {};
      for (const x of site.files) {
        const path = pre + x.path;
        if (x.found) { map[path] = x.found; steps.push({ label: path, type: x.type, id: x.found, reused: true, size: x.bytes.length }); }
        else { steps.push({ label: path, type: x.type, data: b64(x.bytes), size: x.bytes.length }); map[path] = ref(steps.length - 1); }
        sha[path] = x.sha;
      }
      const d = { p: "deploy", v: 2, name: name || "", entry: pre + site.entry, map, sha256: sha };
      if (site.mounts.length) d.mount = Object.fromEntries(site.mounts.map((m) => [m.prefix, m.id]));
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
    } }, "4. Check the cost")), rev);
    return parts;
  }

  // ---- A token, in the chain's -20 format (arcade_ledger::tokens) ----
  const TOKP = { pep: "prc-20", peptest: "prc-20", doge: "drc-20", dgb: "dgb-20", wjk: "wjk-20", shic: "shc-20", ltc: "ltc-20", ltctest: "ltc-20" };
  const tok = { op: "deploy", tick: "", max: "", lim: "", amt: "" };
  function tokenFlow() {
    if (!CHAINS[st.chain]) return [notHere()];
    const p = TOKP[st.chain];
    if (!p) return [h("p", { class: "note" }, `${pickedName()} has no -20 token format read here yet.`)];
    const out = h("div", { class: "insc-hint" });
    const body = () => {
      const b = { p, op: tok.op, tick: tok.tick.trim() };
      if (tok.op === "deploy") { b.max = tok.max.trim(); if (tok.lim.trim()) b.lim = tok.lim.trim(); } else b.amt = tok.amt.trim();
      return JSON.stringify(b);
    };
    const num = (s) => /^[0-9]+(\.[0-9]+)?$/.test(s);
    const rev = h("div", { class: "card insc-pad" });
    rev.hidden = true;
    return [h("div", { class: "card insc-pad" }, h("div", { class: "k" }, `A ${p} token on ${pickedName()}`),
      h("div", { class: "row" }, ...["deploy", "mint", "transfer"].map((o) => h("button", { class: "insc-copy" + (tok.op === o ? " on" : ""), onclick: () => { tok.op = o; drawHelper(); } }, o))),
      h("div", { class: "insc-grid2" },
        field("Ticker", h("input", { type: "text", value: tok.tick, placeholder: "frog", oninput: (e) => { tok.tick = e.target.value; } })),
        ...(tok.op === "deploy" ? [field("Most there will be", h("input", { type: "text", value: tok.max, placeholder: "21000000", oninput: (e) => { tok.max = e.target.value; } })),
          field("Most one mint gives", h("input", { type: "text", value: tok.lim, placeholder: "1000", oninput: (e) => { tok.lim = e.target.value; } }))]
          : [field("Amount", h("input", { type: "text", value: tok.amt, placeholder: "1000", oninput: (e) => { tok.amt = e.target.value; } }))])),
      tok.op === "transfer" ? h("p", { class: "insc-hint" }, "A transfer is two steps: this inscribes the transfer note to your own wallet; then send that inscription (Wallet → NFTs) to who gets the tokens.") : "",
      out,
      h("div", { class: "row" }, h("button", { class: "primary", onclick: async () => {
        const t = tok.tick.trim().toLowerCase();
        if (!t) { say("insc-help-msg", "Give a ticker.", true); return; }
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
      } }, "Check the cost"))), rev];
  }


  function drawHelper() {
    const box = $("insc-v-helper");
    if (!box) return;
    const kind = KINDS.find((x) => x.k === hs.kind);
    const cards = h("div", { class: "insc-kinds" }, ...KINDS.map((x) => h("button", { class: "insc-kind" + (x.k === hs.kind ? " on" : ""),
      onclick: () => {
        if (x.k === "name") { show("inscribe"); setTimeout(() => $("insc-name")?.focus(), 50); return; }
        if (x.k === "post") { show("feed"); return; }
        hs.kind = x.k; drawHelper();
      } },
      h("span", { class: "insc-kind-i" }, x.icon), h("b", {}, x.t), h("span", { class: "insc-hint" }, x.d),
      "")));
    // A job in hand (or one a closed window left), on this chain: its steps first.
    if (!hs.job) { const j = loadJob(); if (j && !j.done) hs.job = j; }
    const job = hs.job && hs.job.chain === st.chain ? [jobCard(hs.job, hs.job.after)] : [];
    const flows = { collection: collectionFlow, site: () => siteFlow("site"), library: () => siteFlow("library"), token: tokenFlow };
    const body = !kind ? [] : kind.k === "file" ? fileFlow() : [guide(kind), ...(flows[kind.k] ? flows[kind.k]() : [])];
    box.replaceChildren(
      h("div", { class: "card insc-pad" }, h("div", { class: "k" }, "What do you want to put on chain?"),
        h("p", { class: "insc-hint" }, "Small on chain, used many times: every file is looked up by its bytes first, parts are inscribed once and drawn many times, and anything shared is used by its id."),
        cards),
      ...job,
      ...body,
      h("p", { id: "insc-help-msg", class: "msg" }));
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
  function nameCard() {
    const ends = endingsOf(st.chain);
    const word = h("input", { type: "text", id: "insc-name", placeholder: "yourname", autocomplete: "off", spellcheck: "false" });
    const end = h("select", { id: "insc-ending" }, ...ends.map((e) => h("option", { value: e }, "." + e)));
    const out = h("div", { class: "insc-hint", id: "insc-name-out" });
    const full = () => {
      const w = word.value.trim().toLowerCase();
      return w.includes(".") ? w : `${w}.${end.value}`;
    };
    const check = async () => {
      const n = full();
      if (!word.value.trim()) { out.replaceChildren(); return; }
      if (!nameOk(n)) { out.replaceChildren(h("span", { class: "red" }, `${n} isn't a name the names index takes: letters, digits and inner hyphens, then .${end.value}.`)); return; }
      out.replaceChildren(`Checking ${n}…`);
      const s = await nameState(st.chain, n);
      if (full() !== n) return;
      if (s.error) { out.replaceChildren(h("span", { class: "red" }, `Couldn't check ${n} here: ${s.error}`)); return; }
      if (s.taken) { out.replaceChildren(h("span", { class: "red" }, `${n} is taken`), s.owner ? ` (held by ${s.owner})` : "", ". The first claim wins, so a new one would mean nothing."); return; }
      // One claim of a name is enough: a second one in the list, in the queue or already sent would pay for nothing.
      if (claimQueued(st.chain, n)) { out.replaceChildren(`${n} is already in your list or on its way: one claim is enough.`); return; }
      const addIt = h("button", { class: "primary", onclick: () => {
        if (claimQueued(st.chain, n)) { out.replaceChildren(`${n} is already in your list or on its way: one claim is enough.`); return; }
        const bytes = new TextEncoder().encode(n);
        st.files.push({ name: n, type: "text/plain;charset=utf-8", bytes, data: b64(bytes), pic: null, claim: n, added: performance.now() + Math.random() });
        st.confirm = false; word.value = ""; out.replaceChildren(); drawFiles(); price();
      } }, `Claim ${n}`);
      out.replaceChildren(h("span", { class: "green" }, `${n} is free on ${pickedName()}.`), " ", addIt,
        h("div", {}, "It goes in the list below as a tiny text inscription; you see the cost and say yes as with any file. Claims waiting for a block elsewhere can't be seen, so it is checked again just before it is sent."));
    };
    let t = null;
    word.oninput = () => { clearTimeout(t); t = setTimeout(check, 400); };
    end.onchange = check;
    return h("div", { class: "card insc-pad" },
      h("div", { class: "insc-two" }, h("label", {}, h("span", { class: "k" }, "Claim a name"), h("span", { class: "insc-name-row" }, word, end))),
      out);
  }

  async function add(list) {
    for (const f of Array.from(list || [])) {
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
    box.replaceChildren(...ordered().map((f, i) => h("div", { class: "insc-file" },
      h("span", { class: "insc-n" }, String(i + 1)),
      f.pic ? h("img", { src: f.pic, alt: "" }) : h("span", { class: "insc-tile" }, (f.type.split("/")[1] || "file").slice(0, 5)),
      h("div", { class: "insc-fname" }, h("div", {}, f.name), h("div", { class: "insc-hint" }, `${f.bytes.length.toLocaleString()} bytes · ${f.type}`)),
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
          : h("div", { class: "row" }, h("button", { class: "primary", disabled: short || st.running, onclick: () => { st.confirm = true; price(); } }, st.running ? "Inscribing…" : "Inscribe")));
    } catch (e) { box.replaceChildren(h("p", { class: "msg bad" }, e.message)); }
  }

  // One file after another: the next once a block holds the one before's commit.
  async function go() {
    const to = st.toAddr;
    st.queue.push(...ordered().map((f) => ({ ...f, chain: st.chain, to })));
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
          // Wait for a block to hold the last file's first transaction.
          for (;;) {
            const s = await api("ord.inscribe_status", { id: last }).catch(() => null);
            if (!s || s.state === "stopped" || s.state === "refused" || Number(s.in_blocks || 0) >= 1 || s.state === "confirmed") break;
            await new Promise((r) => setTimeout(r, 20000));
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
            say("insc-msg", `${f.claim} couldn't be checked just before sending (${s.error}): not sent, nothing paid. Claim it again under Names once this arcade can read the chain's names.`, true);
            continue;
          }
        }
        try {
          const r = await api("ord.inscribe", { chain: f.chain, data: f.data, encoding: "base64", contenttype: f.type, to: f.to || undefined, name: f.name });
          last = r.id;
          if (f.claim) claimsSent.add(claimKey(f.chain, f.claim));
          if (f.pic) { st.pics.set(r.id, f.pic); keepPic(r.id, f.pic); }
          st.queue.shift();
        } catch (e) {
          say("insc-msg", `${f.name}: ${e.message} (trying again in a minute)`, true);
          await new Promise((r) => setTimeout(r, 60000));
        }
        if (st.view !== "inscribe") refresh();
      }
      say("insc-msg", "Every file has started. Each finishes on its own.");
    } finally { st.running = false; }
  }

  async function drawJobs() {
    const box = $("insc-v-jobs");
    const all = await mine();
    // waiting: going out; retrying: its last try failed and the arcade tries again on its own; refused: the network
    // refused it for good, so it only waits to be stopped (its locked coins come back); sent: all out, not all in blocks.
    const open = all.filter((j) => ["waiting", "retrying", "refused", "sent"].includes(j.state));
    const queued = st.queue.filter((f) => f.chain === st.chain);
    box.replaceChildren(
      queued.length ? h("p", { class: "note" }, `${queued.length} file${queued.length === 1 ? "" : "s"} waiting to start: ${queued.map((f) => f.name).join(", ")}`) : "",
      open.length ? "" : h("p", { class: "insc-hint" }, `Nothing is going out on ${pickedName()} now.`),
      ...open.map((j) => {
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
      }),
      h("p", { id: "insc-jmsg", class: "msg" }));
  }

  let mineSig = "";
  async function drawMine() {
    const box = $("insc-v-mine");
    const all = await mine();
    if (!all.length) { mineSig = ""; box.replaceChildren(h("p", { class: "insc-hint" }, `Nothing inscribed on ${pickedName()} from here yet. Pick another coin at the top to see its inscriptions.`)); return; }
    const badge = { confirmed: "inscribed", sent: "sent", waiting: "going out", retrying: "retrying", refused: "refused: stop it under Jobs", stopped: "stopped" };
    // A picture this arcade's own ord index doesn't hold yet (still being built, or not kept) came from an arcade keeping it.
    // The 4-second tick: drawn again only when something on the cards changed, so a card being hovered or focused
    // doesn't flicker and "Copied" stays.
    const sig = st.chain + "|" + st.mesh + "|" + all.map((j) => [j.id, j.state, j.sent, j.name, st.pics.get(j.id) ? 1 : 0].join(":")).join(",");
    if (sig === mineSig && box.querySelector(".insc-art")) return;
    mineSig = sig;
    const note = st.mesh ? h("p", { class: "insc-hint" }, "Some pictures here come from other arcades on the mesh: this arcade's own inscription index doesn't hold them yet (still being built, or not kept here).") : "";
    // Each card is the art alone, edge to edge; its details and buttons come up over it on hover (or keyboard focus):
    // the state, the name, the chain and size, the inscription id on a line of its own, then Copy and View on explorer.
    box.replaceChildren(note, h("div", { class: "insc-grid insc-art" }, ...all.map((j) => {
      const pic = st.pics.get(j.id) || own[j.id];
      const img = pic ? h("img", { src: pic, alt: j.name || "inscription" }) : h("span", { class: "insc-tile big" }, String(j.content_type || "").split("/")[1]?.slice(0, 5) || "file");
      if (!pic && j.state === "confirmed" && String(j.content_type || "").startsWith("image/")) loadPic(j);
      const copy = h("button", { class: "insc-copy", onclick: (e) => {
        e.stopPropagation();
        if (navigator.clipboard) navigator.clipboard.writeText(j.id).then(() => { copy.textContent = "Copied"; setTimeout(() => { copy.textContent = "Copy ID"; }, 1500); }, () => {});
      } }, "Copy ID");
      return h("div", { class: "insc-cardi" + (j.state === "confirmed" ? " click" : ""), tabindex: "0", title: j.name || "",
        onclick: () => j.state === "confirmed" && openExplorer("inscription", j.id, j.chain) },
        h("div", { class: "insc-pic" }, img),
        // The state always shows (a refused or stopped one needs seeing without a hover).
        h("span", { class: "pill insc-state" + (j.state === "confirmed" ? " ok" : j.state === "stopped" || j.state === "refused" ? " bad" : "") }, badge[j.state] || j.state),
        h("div", { class: "insc-over" },
          h("strong", { class: "insc-oname" }, j.name || "inscription"),
          h("div", { class: "insc-ometa" }, `${CHAINS[j.chain] || j.chain} · ${Number(j.bytes || 0).toLocaleString()} bytes`),
          h("code", { class: "insc-oid" }, j.id),
          h("div", { class: "insc-obtns" }, copy, revealed(j) ? viewOn(j) : "")));
    })));
  }

  // The inscriptions made here on the picked coin, newest first.
  async function mine() {
    const all = (await api("ord.inscribe_list", { limit: 500 })).inscriptions || [];
    return all.filter((j) => j.chain === st.chain);
  }

  // The first reveal is out (the commit and it: two sent), so the inscription has its id on the chain.
  const revealed = (j) => j.state === "confirmed" || Number(j.sent || 0) >= 2;
  // View on explorer: the Explorer tab, on the inscription's chain, at its page (until a block holds the first reveal,
  // the ord index may not know it yet).
  const viewOn = (j) => h("button", { class: "insc-copy", title: "Open this inscription in the Explorer tab", onclick: (e) => { e.stopPropagation(); openExplorer("inscription", j.id, j.chain); } }, "View on explorer");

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
        if (st.view === "mine") drawMine();
      }
    } catch { /* not readable here yet */ }
  }

  // ---- Feed (D:// / DogeFeed Protocol): Dogecoin, and DigiFeed on DigiByte ----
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
    const box = $("insc-v-feed");
    st.feedDrawn = st.chain;
    if (!box) return;
    // A coin with no feed: say so and offer the feed coins here.
    const fd = feedHere();
    if (!fd) {
      let have = [];
      try { const l = await api("chains.list"); have = (l.chains || l || []).filter((c) => FEEDS[c.key] && (c.installed || c.borrowed)).map((c) => c.key); } catch { /* none */ }
      box.replaceChildren(h("div", { class: "card insc-pad" },
        h("p", {}, `${pickedName()} has no feed. D:// feeds are DogeFeed on Dogecoin and DigiFeed on DigiByte.`),
        have.length ? h("div", { class: "row" }, ...have.map((k) => h("button", { onclick: () => switchTo(k) }, `${FEEDS[k].name} (${FEEDS[k].chain})`)))
          : h("p", { class: "note" }, "Add Dogecoin or DigiByte under Chains & Coins to use a feed.")));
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
    if (st.drawn !== st.chain) { st.drawn = st.chain; hs.files = []; drawInscribe(); drawHelper(); }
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

  return { refresh };
})();

async function refreshInscribe() { await INSC.refresh(); }
