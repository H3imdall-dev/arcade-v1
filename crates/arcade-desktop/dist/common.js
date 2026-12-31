// Shared by the main window (index.html) and app windows (appwindow.html); loaded first.
// Each tab's script is an IIFE and uses these globals; app.js is a plain script beside them.
const $ = (id) => document.getElementById(id);
// What scrolls when tab `id` is read: the page, or in the browser layout (rs.js) the tab itself.
const scroller = (id) => (document.documentElement.classList.contains("rs") && $(id)) || document.scrollingElement;
// In the desktop app the window's calls go to the app; in a browser (arcaded serves these same
// files at /ui/, docs/WEBUI.md) the same four calls go to arcaded over HTTP.
const invoke = window.__TAURI__ ? window.__TAURI__.core.invoke : webInvoke;
// In a browser: notes meant only there (class "web-only") show; in the app they stay hidden.
const IN_BROWSER = !window.__TAURI__;
document.addEventListener("DOMContentLoaded", () => document.querySelectorAll(".web-only").forEach((e) => { e.hidden = !IN_BROWSER; }));
// The arcade's own addresses (http://127.0.0.1:<port>/...) as this window reaches them: in the app,
// as they are; in a browser, at this page's origin, which is the arcade itself (through an SSH
// tunnel, or a password-protected entrance on the home network in front of it, docs/WEBUI.md).
const ARCADE_URL = /^http:\/\/127\.0\.0\.1:\d+(?=\/|$)/;
const arcadeUrl = (url) => (IN_BROWSER ? String(url || "").replace(ARCADE_URL, location.origin) : url);

// The key from `arcade web`'s link (#k=...), kept for this browser; it changes when arcaded restarts.
function webKey(ask) {
  const m = location.hash.match(/[#&]k=([0-9a-f]{16,128})/);
  if (m) {
    try { localStorage.setItem("arcade.uikey", m[1]); } catch {}
    history.replaceState(null, "", location.pathname + location.search);
    return m[1];
  }
  let k = "";
  try { k = localStorage.getItem("arcade.uikey") || ""; } catch {}
  if (!k || ask) {
    const got = (prompt("This arcade is locked. Paste its link or key (run: arcade web)") || "").trim();
    const g = got.match(/([0-9a-f]{16,128})\s*$/);
    if (g) { k = g[1]; try { localStorage.setItem("arcade.uikey", k); } catch {} }
  }
  return k;
}

const WEB_WINDOWS = {};
// An error from /rpc, as the app gets it over the socket (arcaded api.rs error_reply): the text, its code
// (error.data.code) and `starting`. While arcaded starts or stops, the answer (503) is the socket's own shape instead.
function webError(j) {
  const own = typeof j.error === "string";
  const code = own ? j.code : j.error.data && j.error.data.code;
  return { ok: false, error: own ? j.error : j.error.message || "failed", code, starting: code === "starting" };
}
async function webInvoke(name, args = {}) {
  if (name === "api") {
    // arcaded's JSON-RPC with the cookie: the same commands the app sends over the socket.
    const { cmd, ...params } = args.req || {};
    for (let tries = 0; tries < 2; tries++) {
      let r;
      try {
        r = await fetch("/rpc", { method: "POST", headers: { "Content-Type": "application/json", "Authorization": "Basic " + btoa("__cookie__:" + webKey(tries > 0)) }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: cmd, params }) });
      } catch (e) {
        return { ok: false, error: "the arcade can't be reached (is it running, and the tunnel open?)" };
      }
      if (r.status === 401 && tries === 0) continue;
      if (r.status === 401) return { ok: false, error: "locked: open the link from `arcade web` (the key changes when the arcade restarts)" };
      let j;
      try { j = await r.json(); } catch { return { ok: false, error: `the arcade answered ${r.status}` }; }
      return j.error ? webError(j) : { ok: true, result: j.result };
    }
  }
  if (name === "open_app") {
    const frame = arcadeUrl(args.frame);
    if (!String(frame || "").startsWith(location.origin + "/app/")) throw "apps run only from this arcade";
    let url = `appwindow.html?frame=${encodeURIComponent(frame)}&id=${encodeURIComponent(args.id)}&title=${encodeURIComponent(args.title)}`;
    if (args.ring && /^[0-9a-f]{16}$/.test(args.ring)) url += `&ring=${args.ring}`;
    if (args.at) url += `&at=${encodeURIComponent(args.at)}`;
    const label = "app-" + String(args.id).replace(/[^A-Za-z0-9_-]/g, "_");
    const w = WEB_WINDOWS[label];
    if (w && !w.closed && args.at) { w.location.replace(url); w.focus(); return; }
    if (w && !w.closed && !args.ring) { w.focus(); return; }
    WEB_WINDOWS[label] = window.open(url, label, "popup,width=1000,height=720");
    if (!WEB_WINDOWS[label]) throw "the browser blocked the app's window: allow pop-ups for this page";
    return;
  }
  if (name === "open_content") {
    const u = arcadeUrl(args.url);
    const path = String(u || "").startsWith(location.origin + "/") ? String(u).slice(location.origin.length) : "";
    // No "." or ".." in the path, written out or percent-encoded: the browser folds them away, and the address opened
    // would be another one than the address checked (review of PR 102).
    const dots = path.split("/").some((w) => { let d; try { d = decodeURIComponent(w); } catch { return true; } return d === "." || d === ".." || w === "." || w === ".."; });
    const ok = !!path && !dots && /^\/(content\/[A-Za-z0-9]+|(app|ord)\/[a-z]+\/[A-Za-z0-9]+|site\/[a-z0-9]+\/[A-Za-z0-9._~%\/-]+)$/.test(path);
    if (!ok) throw "only content from this arcade opens here";
    window.open(u, "_blank", "noopener,popup,width=900,height=900");
    return;
  }
  if (name === "save_file") {
    const bin = atob(args.data || "");
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    const a = document.createElement("a");
    a.href = URL.createObjectURL(new Blob([bytes]));
    a.download = String(args.name || "file").replace(/[\/\\]/g, "_");
    document.body.append(a); a.click(); a.remove();
    setTimeout(() => URL.revokeObjectURL(a.href), 60000);
    return a.download;
  }
  throw `unknown call ${name}`;
}

// Everything goes through arcaded's local API (one JSON request each). A call still out is
// never sent again: the same call (same command and arguments) shares its answer, so polls
// don't pile up behind a slow one (ARCADE #16).
// Each call has a time limit: one never answered would otherwise keep its place in API_OUT, and
// every later poll of it would wait on it too (that part of the window froze for good). The app
// (crates/arcade-desktop/src/main.rs, answer_limit) gives up a little sooner with a clearer
// message; API_SLOW is the same list as its SLOW_COMMANDS (a test there checks).
const API_OUT = new Map();
const API_SLOW = ["apps.install", "ord.inscribe", "chains.add", "chains.copy_from_dir", "chains.copy_verify", "chains.index_add", "chains.index_remove", "chains.move", "chains.remove", "inscribe", "share.install", "update.check", "wallet.import"];
function apiLimitMs(cmd, args) {
  if (cmd === "realtime.poll") return Math.min(Number(args.wait) || 0, 15000) + 45000;
  return API_SLOW.includes(cmd) ? 630000 : 135000;
}
function api(cmd, args = {}) {
  const key = cmd + " " + JSON.stringify(args);
  if (API_OUT.has(key)) return API_OUT.get(key);
  const limit = apiLimitMs(cmd, args);
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`no answer from the arcade service in ${Math.round(limit / 1000)} s (${cmd})`)), limit);
  });
  const call = invoke("api", { req: { cmd, ...args } }).then((r) => {
    if (!r.ok) { const e = new Error(r.error || "failed"); e.starting = !!r.starting; e.code = r.code; throw e; }
    return r.result;
  });
  const p = Promise.race([call, late]).finally(() => { clearTimeout(timer); API_OUT.delete(key); });
  API_OUT.set(key, p);
  return p;
}

// Element builder: h("div", { class: "x", onclick: f }, kids...). Attributes that are
// undefined, null or false are left out; strings and numbers become text nodes.
const h = (tag, attrs = {}, ...kids) => {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === "class") e.className = v; else if (k.startsWith("on")) e[k] = v; else e.setAttribute(k, v === true ? "" : v);
  }
  for (const k of kids.flat()) if (k !== null && k !== undefined && k !== false) e.append(k.nodeType ? k : document.createTextNode(String(k)));
  return e;
};

// A tab's status line (element `id`): green, or red when `bad`.
function say(id, text, bad) { const m = $(id); m.textContent = text; m.className = "msg " + (bad ? "bad" : "ok"); }

// What people call each coin (the keys underneath stay as the mesh knows them).
const TICKERS = { peptest: "PEPtest", pep: "PEP", doge: "DOGE", dgb: "DGB", dgbtest: "DGBtest", kot: "KOT", flop: "FLOP", ltc: "LTC", ltctest: "LTCtest", btc: "BTC", wjk: "WJK", bel: "BEL", lky: "LKY", shic: "SHIC", jkc: "JKC", arc: "ARCADE", arctest: "ARCADEtest" };
// A chain's colour, behind its letter when it has no icon.
const COLORS = { peptest: "#2e8b44", pep: "#3f9c55", doge: "#c2a633", dogetest: "#8a6cc8", dgb: "#0066cc", dgbtest: "#3388dd", kot: "#7a4cc2", flop: "#d0602a", ltc: "#345d9d", ltctest: "#5b7fb8", btc: "#f7931a", btctest: "#5fa65a", shic: "#e0812b", bel: "#c9a227", lky: "#2f9e5b", jkc: "#8a6d3b", arc: "#b0228c", arctest: "#c25aa6" };
// The original Dogecoin Arcade's coin icons (coins/<key>.png); others get a letter.
const COIN_ICONS = ["peptest", "pep", "doge", "dogetest", "dgb", "dgbtest", "kot", "flop", "ltc", "ltctest", "btc", "btctest", "wjk", "arc", "arctest", "bel", "lky", "shic", "jkc"];
const ICON_FILE = (k) => `coins/${k}.${k === "btc" || k === "btctest" ? "svg" : "png"}`;
// A chain's coin as an element (`tag`.`cls`): its icon, or its first letter on its colour.
// A borrowed chain's trust colour (borrow.rs): green = 2+ lenders agree, yellow = one lender's
// word, grey = no lender now, red = a problem; the note is its tooltip.
const TRUST_WORD = { green: "lenders agree", yellow: "one lender", grey: "no lender", red: "problem" };
// `hosts`: how many lender hosts vouch for the chain now, written in the dot (green: those that
// named the same blocks when last compared; yellow: one, or several not compared lately).
// `kept`: the chain is kept on this arcade (a plain green dot, no count).
function trustDot(level, note, hosts, kept) {
  const d = document.createElement("span");
  d.className = "trust " + (TRUST_WORD[level] ? level : "grey") + (kept ? " kept" : "");
  const n = kept ? null : Number.isFinite(Number(hosts)) && hosts !== null && hosts !== undefined ? Math.min(Number(hosts), 99) : (level === "grey" ? 0 : null);
  if (n !== null) d.textContent = String(n);
  const lenders = n === null ? "" : `${n} lender${n === 1 ? "" : "s"}. `;
  d.title = lenders + (note || TRUST_WORD[level] || "");
  d.setAttribute("aria-label", "Trust: " + (TRUST_WORD[level] || "unknown") + ". " + lenders + (note || ""));
  return d;
}

function coinLogo(key, name, tag, cls) {
  const e = document.createElement(tag); e.className = cls;
  if (COIN_ICONS.includes(key)) { const i = document.createElement("img"); i.src = ICON_FILE(key); i.alt = ""; e.append(i); e.classList.add("img"); }
  else { e.style.background = COLORS[key] || "#777"; e.textContent = (name || key)[0]; }
  return e;
}
// Satoshis as coins, up to 8 decimals, in `locale` (undefined: the system's).
const coinNum = (sats, locale) => (sats / 1e8).toLocaleString(locale, { maximumFractionDigits: 8 });

// A balance the arcade doesn't know is never a 0 (arcaded balknown.rs): wallet.keys, wallet.imports, wallet.links,
// borrow.status, ledger.write_chains, explorer.address and profile give it as null, with known: false, unknown_code and
// unknown_why. Shown as "not known" in grey (no source: grey, never red), with why and what to do; never summed in as 0.
const BAL_FIX = {
  paused: "resume it under Chains & Coins",
  behind: "wait for it to catch up, or turn Borrow on for it under Chains & Coins",
  lender: "wait for a lender to answer, or install the chain under Chains & Coins",
  scan: "wait a few minutes for the lender's coin scan",
  starting: "wait a minute while it reads its first blocks from a lender",
  installing: "wait for the install to finish (Chains & Coins shows how far it is)",
  index_building: "wait for the “Addresses and balances” index to be built (Chains & Coins shows how far it is)",
  no_index: "turn the “Addresses and balances” index on under Chains & Coins",
  not_kept: "install or borrow it under Chains & Coins",
};
// Whether a row's figure (`f`, default balance) is known: a number, and not said to be unknown.
const balKnown = (x, f = "balance") => !!x && x.known !== false && x[f] != null && Number.isFinite(Number(x[f]));
// Why a figure isn't known and what to do, in a sentence ("Luckycoin is paused here …; resume it under Chains & Coins.").
function balWhy(x, name) {
  const why = String((x && x.unknown_why) || `${name || "This chain"} isn't read here, so its balance isn't known`);
  const fix = BAL_FIX[x && x.unknown_code];
  return why.charAt(0).toUpperCase() + why.slice(1) + (fix ? `; ${fix}.` : ".");
}
// "not known", grey, its why and what to do on hover; with `line`, also a small line under it.
function balNotKnown(x, name, line) {
  const s = document.createElement("span"); s.className = "bal-unknown"; s.textContent = "not known"; s.title = balWhy(x, name);
  if (!line) return s;
  const w = document.createElement("span"); w.className = "bal-why"; w.textContent = balWhy(x, name);
  const d = document.createElement("span"); d.append(s, w); return d;
}
// The known part of a figure over rows (never an unknown summed in as 0): {sum, known, unknown (the rows not known)}.
function balSum(rows, f = "balance") {
  let sum = 0, known = 0; const unknown = [];
  for (const r of rows || []) { if (balKnown(r, f)) { sum += Number(r[f]); known++; } else unknown.push(r); }
  return { sum, known, unknown };
}

// The home chain (chains.list, "home"): fees, tips and posts are paid in its coin. Until the
// list is in, Pepecoin testnet (the default home).
const HOME = { key: "peptest", name: "Pepecoin testnet", known: false };
// The default coin (chains.default): the chain the window opens on and the one Activity files this
// arcade's own events under. ARCADE testnet unless the operator picked another (Options, or the startup chooser).
const DEFAULT = { key: "arctest", name: "ARCADE testnet", known: false };
async function loadDefault(again) {
  if (DEFAULT.known && !again) return DEFAULT;
  try { const d = await api("chains.default"); Object.assign(DEFAULT, { key: d.key, name: d.name, picked: d.picked, known: true }); } catch { /* an older arcade: ARCADE testnet */ }
  return DEFAULT;
}
const homeTicker = () => TICKERS[HOME.key] || HOME.key;
const homeCoins = (sats) => coinNum(sats) + " " + homeTicker();

// Where a post, act or message is written (Martin 2026-11-17, option C): ARCADE by default, Pepecoin testnet while
// ARCADE is stalled, and Pepecoin, Dogecoin or DigiByte when picked (real coins). Fills <select> `sel`; its value is the
// `chain` to send ("" = the default). Kept as the operator left it while the choices stay the same.
const SCHEME = { arctest: "a://", peptest: "p://", pep: "p://", doge: "d://", dgb: "g://" };
async function chainPicker(sel) {
  if (!sel) return;
  let list = [];
  try { list = await api("ledger.write_chains"); } catch (e) { sel.hidden = true; return; }
  const was = sel.value;
  sel.replaceChildren(...list.map((c) => {
    const o = document.createElement("option");
    o.value = c.default ? "" : c.key;
    o.dataset.unit = c.unit || "";
    o.dataset.key = c.key || "";
    // Not known (common.js balKnown): said, never left out to read as nothing there.
    const bal = c.balance != null ? ` · ${coinNum(c.balance)} ${c.unit}` : c.known === false ? " · balance not known" : "";
    o.textContent = `${SCHEME[c.key] || ""} ${c.name}${c.default ? " (default)" : ""}${c.test ? "" : " · real coins"}${bal}${c.stalled ? " · stalled" : ""}`;
    return o;
  }));
  if ([...sel.options].some((o) => o.value === was)) sel.value = was;
  sel.hidden = list.length < 2;
  sel.title = "Where it is written. ARCADE by default; Pepecoin testnet while ARCADE is stalled.";
}
// The fee in the chosen chain's coin (`chain` "" = the default chain's).
const chainFee = (sel, sats) => { const opt = sel && sel.selectedOptions[0]; const u = (opt && opt.dataset.unit) || (opt ? (opt.textContent.match(/· [\d.,]+ (\S+)/) || [])[1] : ""); return u ? coinNum(sats) + " " + u : homeCoins(sats); };
async function loadHome() {
  if (HOME.known) return HOME;
  try {
    const all = (await api("chains.list")) || [];
    // Which ARCADE network this arcade runs (its `arcade` row): mainnet wears its own colour, the testnet a TESTNET badge.
    const arc = all.find((x) => x.arcade);
    if (arc) document.documentElement.dataset.net = arc.key === "arc" ? "main" : "test";
    const c = all.find((x) => x.home);
    if (c) {
      Object.assign(HOME, { key: c.key, name: c.name, known: true });
      document.querySelectorAll(".home-ticker").forEach((e) => { e.textContent = homeTicker(); });
      window.dispatchEvent(new CustomEvent("arcade:home", { detail: HOME }));
    }
  } catch {}
  return HOME;
}
loadHome();

// "/content/<id>" in a feed post or a message (the original arcade's links): the inscription itself, from the
// home chain's arcade ledger, else its ord index. Looked up once per id.
const CONTENT_CACHE = new Map();
const CONTENT_RE = /\/content\/([0-9a-f]{64}(?:i\d+)?)/gi;
// Why a preview comes without its picture or text (crate::screening), or "".
function screenedWhy(c) {
  return !c || !c.screening ? "" : c.screening === "illegal" ? "refused by content screening" : c.screening === "checking" ? "being checked, look again in a moment"
    : c.screening === "unchecked" ? "not checked yet" : "marked sensitive";
}
function contentOf(id) {
  if (!CONTENT_CACHE.has(id)) {
    CONTENT_CACHE.set(id, api("explorer.ledger_inscription", { chain: HOME.key, id })
      .catch(() => api("explorer.inscription", { chain: HOME.key, id }))
      .then((r) => r.content || null).catch(() => null));
  }
  return CONTENT_CACHE.get(id);
}
function contentEmbeds(text) {
  const ids = [...new Set([...(text || "").matchAll(CONTENT_RE)].map((m) => m[1].toLowerCase()))].slice(0, 4);
  return ids.map((id) => {
    const box = h("div", { class: "fd-file fd-embed" });
    contentOf(id).then((c) => {
      if (!c) return;
      if (c.kind === "image" && c.data) box.append(h("img", { src: c.data, alt: "inscription " + id.slice(0, 12), loading: "lazy" }));
      else if (c.kind === "text" && c.text) box.append(h("pre", { class: "fd-embed-text" }, c.text.slice(0, 2000)));
      else box.append(h("span", { class: "s" }, `Inscription ${id.slice(0, 12)}… (${screenedWhy(c) || c.type || "file"})`));
    });
    return box;
  });
}


// How far an answer from the mesh is vouched for (arcaded vouch.rs): green = this arcade's own data or 2+ arcades
// agree, yellow = one arcade's word, grey = nobody, red = they disagree. A dot with the note as its tooltip, and the
// note as a caution line where one arcade's word is all there is.
const VOUCH_WORD = { green: "vouched for", yellow: "one arcade's word", grey: "nobody vouches for it", red: "arcades disagree" };
function vouchDot(level, note) {
  const d = document.createElement("span");
  d.className = "vouch " + (VOUCH_WORD[level] ? level : "grey");
  d.title = note || VOUCH_WORD[level] || "";
  d.setAttribute("aria-label", "Trust: " + (VOUCH_WORD[level] || "unknown") + (note ? ". " + note : ""));
  return d;
}
function vouchLine(level, note) {
  const p = document.createElement("div");
  p.className = "vouch-line " + (VOUCH_WORD[level] ? level : "grey");
  p.append(vouchDot(level, note), document.createTextNode(note || VOUCH_WORD[level] || ""));
  return p;
}

// Tags per chain: @alice on Dogecoin and @alice on ARCADE can be two people, written @alice.doge and @alice.arctest.
// A plain "@alice" (or "alice") held by different people on several chains asks which one, so the wrong @alice is
// never paid or messaged. Resolves to the chosen full tag ("@alice.doge"), the input unchanged when it isn't a plain
// tag or names one holder, or null when the person closes the picker.
async function pickTag(input) {
  const s = String(input || "").trim();
  const name = s.replace(/^@/, "");
  if (!/^[a-z0-9_]{2,24}$/i.test(name) || (!s.startsWith("@") && s.length > 24)) return s;
  let r;
  try { r = await api("tag.resolve", { tag: name }); } catch (e) { return s; }
  if (r.found !== "many") return s;
  return new Promise((resolve) => {
    const done = (v) => { box.remove(); resolve(v); };
    const box = h("div", { class: "tagpick", role: "dialog", "aria-label": `Which @${name}?` },
      h("div", { class: "tagpick-card" },
        h("h3", {}, `Which @${name}?`),
        h("p", { class: "s" }, `Different people hold @${name} on ${r.choices.length} chains. Pick the one you mean.`),
        ...r.choices.map((c) => h("button", { class: "tagpick-row", onclick: () => done("@" + c.tag) },
          h("b", {}, c.label), " ", h("span", { class: "s" }, `${c.name ? c.name + " · " : ""}${c.address}`))),
        h("button", { class: "ghost", onclick: () => done(null) }, "Cancel")));
    document.body.append(box);
  });
}
// A tag as the app shows it: "@alice · DOGE" for "alice.doge"; a plain name stays "@alice".
function tagLabel(full) {
  const s = String(full || "").replace(/^@/, "");
  const i = s.lastIndexOf(".");
  if (i < 0) return "@" + s;
  const key = s.slice(i + 1);
  return `@${s.slice(0, i)} · ${TICKERS[key] || key}`;
}

// Notices in the corner (2026-11-28: "people should know if it was successfully broadcast"): seen on every tab,
// unlike a line under a form. toast(text, {kind, actions, stay}) -> {set(text, kind), close()}; kind "", ok or bad.
function toast(text, opt = {}) {
  let stack = document.getElementById("toasts");
  if (!stack) { stack = h("div", { id: "toasts", role: "status", "aria-live": "polite" }); document.body.append(stack); }
  const words = h("span", { class: "t-text" }, text);
  const x = h("button", { class: "t-x", type: "button", "aria-label": "Close", title: "Close" }, "×");
  const row = h("div", { class: "t-acts" }, ...(opt.actions || []).map(([label, fn]) => h("button", { class: "small", type: "button", onclick: () => { fn(); close(); } }, label)));
  const box = h("div", { class: "toast " + (opt.kind || "") }, words, row, x);
  let timer = null;
  const close = () => { clearTimeout(timer); box.remove(); };
  const later = (ms) => { clearTimeout(timer); if (ms) timer = setTimeout(close, ms); };
  x.onclick = close;
  stack.append(box); later(opt.stay ? 0 : 8000);
  return { set(t, kind, stay) { words.textContent = t; box.className = "toast " + (kind || ""); later(stay ? 0 : 10000); }, close };
}
// A transaction just sent, followed until it is in a block: signed, broadcast (and to how many arcades), in block N,
// or refused, in one notice that updates (tx.status). `what` names it: "Your profile".
function followTx(chain, txid, what) {
  if (!chain || !txid) return;
  const t = toast(`${what}: signed and sent. Checking that the network has it…`, { stay: true });
  const until = Date.now() + 45 * 60 * 1000;
  let shown = "";
  const tick = async () => {
    let s;
    try { s = await api("tx.status", { chain, txid }); } catch (e) { if (Date.now() < until) setTimeout(tick, 8000); return; }
    const b = s.broadcast || {};
    if (s.state === "confirmed") { t.set(`${what}: in block ${(s.confirmed && s.confirmed.height) != null ? s.confirmed.height.toLocaleString() : ""} ✓ Every arcade shows it now.`, "ok"); return; }
    if (s.state === "broadcast_failed" || s.state === "dropped") {
      const why = (b.refusals && b.refusals[0] && (b.refusals[0].error || b.refusals[0].code)) || s.error || (s.state === "dropped" ? "it was dropped before reaching a block" : "the network refused it");
      t.set(`${what}: not sent (${why}). Nothing was spent; try again.`, "bad", true); return;
    }
    const now = s.state === "accepted_local"
      ? (b.peers_holding || b.peers_acked ? `${what}: broadcast ✓ ${b.peers_holding || b.peers_acked} arcade${(b.peers_holding || b.peers_acked) === 1 ? "" : "s"} have it. Waiting for a block…` : `${what}: in this arcade's pool, sending to the network…`)
      : `${what}: signed, sending…`;
    if (now !== shown) { shown = now; t.set(now, "", true); }
    if (Date.now() < until) setTimeout(tick, 5000);
  };
  setTimeout(tick, 1500);
}
// A system notification as well, where the person allows them (used for what needs them: a signature to approve).
// Shown only once allowed: browsers ignore (or block for good) a permission ask that no click started, so it is
// asked from a click (askNotePermission), never from a timer.
function systemNote(text) {
  try {
    if ("Notification" in window && Notification.permission === "granted") new Notification("Arcade", { body: text });
  } catch { /* the notice in the window is enough */ }
}
// Ask once whether the Arcade may show system notifications; call it from a click handler only.
function askNotePermission() {
  try { if ("Notification" in window && Notification.permission === "default") Notification.requestPermission().catch(() => {}); }
  catch { /* the notice in the window is enough */ }
}

// The picked chain's colour on the buttons of every tab (2026-12-10): primary buttons and the chosen tab or page button
// take the coin's own colour (Dogecoin yellow, Pepecoin green …), as the Inscribe tab's pill does; ARCADE (and a coin
// with no colour here) keeps the theme's accent. Only buttons: text in the accent (an "ok", an incoming amount) stays
// the theme's. --cc, --cc-ink (text on it) and --cc-rgb on <html>, with html[data-cc] naming the chain.
const CHAIN_TINT = { doge: ["#ffcc00", "#111111"], dogetest: ["#ffcc00", "#111111"], pep: ["#3fbf5a", "#08200e"], peptest: ["#5fcf75", "#08200e"],
  ltc: ["#4f8fe6", "#ffffff"], ltctest: ["#7aa7ec", "#0b1730"], dgb: ["#2f8cff", "#ffffff"], dgbtest: ["#5aa4ff", "#0b1730"],
  flop: ["#f07a3a", "#1d0d03"], wjk: ["#e0b25a", "#1c1405"], shic: ["#f29a3d", "#1d0f02"], bel: ["#c9a227", "#1c1405"],
  btc: ["#f7931a", "#1d1102"], btctest: ["#f7b25a", "#1d1102"] };
function paintChainColour() {
  let key = "";
  try { key = (window.arcadeChain && window.arcadeChain() || {}).key || ""; } catch { /* no chain picked yet */ }
  const r = document.documentElement, t = CHAIN_TINT[key];
  if (!t) { delete r.dataset.cc; for (const v of ["--cc", "--cc-ink", "--cc-rgb"]) r.style.removeProperty(v); return; }
  r.dataset.cc = key;
  r.style.setProperty("--cc", t[0]); r.style.setProperty("--cc-ink", t[1]);
  r.style.setProperty("--cc-rgb", [1, 3, 5].map((i) => parseInt(t[0].slice(i, i + 2), 16)).join(", "));
}
window.addEventListener("arcade:chain", paintChainColour);
window.addEventListener("load", paintChainColour);

// Address book on the send forms (2026-12-10): focusing an address box shows a small "Address book" button; it opens
// your contacts, then everyone holding an @tag on ARCADE (a.directory, A to Z, a page at a time), or those matching
// a search (a.search). Each shows the wallet they published for the coin being sent (proven on ARCADE, or their tag's
// own chain); a click puts that address in the box. Someone with no wallet published for that coin is shown greyed.
// The address to pay on chain k: on the card's home chain, the one whose @tag or profile that chain holds (home.address;
// card.address is always the ARCADE one), else a wallet it has proven it holds. A card from an arcade before home.address
// was sent: its ARCADE home is card.address; another chain's home is profile.a[k], which that arcade worked out from the
// same key (never a profile's own unproven list).
function bookAddr(card, k) {
  if (!card) return "";
  const home = card.home;
  if (home && home.key === k) {
    if (home.address) return home.address;
    const other = "other_tag" in card || home.via === "profile" || home.via === "DogeFeed";
    const a = other ? card.profile && card.profile.a && card.profile.a[k] : card.address;
    if (a) return a;
  }
  const w = (card.wallets || []).find((x) => x.coin === k && x.verified !== false);
  return w ? w.address : "";
}
function attachBook(input, keyOf) {
  if (!input || input.dataset.book) return;
  input.dataset.book = "1";
  const btn = h("button", { type: "button", class: "small book-btn", hidden: true, title: "Pick someone from your contacts or the ARCADE directory" }, "📒 Address book");
  input.after(btn);
  input.addEventListener("focus", () => { btn.hidden = false; });
  input.addEventListener("blur", () => setTimeout(() => { if (!document.querySelector(".book-pop")) btn.hidden = true; }, 300));
  btn.addEventListener("mousedown", (e) => e.preventDefault());
  btn.addEventListener("click", () => openBook(input, (keyOf && keyOf()) || "", () => { btn.hidden = true; }));
  attachSuggest(input, keyOf);
}

// Type-ahead under the same boxes (2026-12-17): typing "@" and a few letters lists matching people, your contacts first
// (matched here) then everyone on ARCADE (a.search, from two letters). Arrow keys move, Enter or a click picks, Escape
// closes. Picking puts that person's wallet for the coin being sent in the box (the same address the Address book
// gives, bookAddr: the send forms take addresses) and says whose it is under the box. Someone with no wallet
// published for that coin is listed greyed and can't be picked.
let suggestContacts = null;
async function suggestContactCards() {
  if (suggestContacts) return suggestContacts;
  const out = [];
  try {
    for (const x of (await api("a.contacts")).contacts || []) {
      let card = null;
      if (x.tag) { try { card = await api("a.profile", { tag: x.tag }); card.tag = card.tag || x.tag; } catch { /* not readable */ } }
      out.push(card || { tag: x.tag, address: (x.addresses || {}).arcade, wallets: [], profile: { n: x.name } });
    }
  } catch { /* no address book yet */ }
  suggestContacts = out;
  setTimeout(() => { suggestContacts = null; }, 120000);
  return out;
}
function attachSuggest(input, keyOf) {
  const box = h("div", { class: "tag-suggest", role: "listbox", hidden: true });
  const note = h("div", { class: "tag-suggest-note s", hidden: true });
  document.body.append(box);
  (input.nextElementSibling && input.nextElementSibling.classList.contains("book-btn") ? input.nextElementSibling : input).after(note);
  let rows = [], at = -1, seq = 0, timer = null, picked = "";
  const close = () => { box.hidden = true; rows = []; at = -1; };
  const place = () => {
    const r = input.getBoundingClientRect();
    Object.assign(box.style, { left: r.left + "px", top: r.bottom + 2 + "px", width: Math.max(r.width, 280) + "px" });
  };
  const mark = () => rows.forEach((b, i) => b.classList.toggle("on", i === at));
  const pick = (card, addr) => {
    picked = addr;
    input.value = addr;
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new Event("change", { bubbles: true }));
    const k = (keyOf && keyOf()) || "";
    const tick = (typeof TICKERS !== "undefined" && TICKERS[k]) || k.toUpperCase();
    note.textContent = `@${card.tag || card.other_tag} · their ${tick} wallet`;
    note.hidden = false;
    close();
  };
  const draw = (cards, q) => {
    const k = (keyOf && keyOf()) || "";
    const tick = (typeof TICKERS !== "undefined" && TICKERS[k]) || k.toUpperCase();
    rows = [];
    const els = cards.slice(0, 8).map(({ card, contact }) => {
      const a = bookAddr(card, k);
      const name = card.profile && (card.profile.n || card.profile.name);
      const tag = card.tag || card.other_tag;
      const b = h("button", { type: "button", class: "tag-suggest-row" + (a ? "" : " none"), disabled: !a, role: "option",
        title: a || `No ${tick} wallet published`, onmousedown: (e) => e.preventDefault(), onclick: () => a && pick(card, a) },
        h("b", {}, "@" + tag), contact ? h("span", { class: "pill" }, "contact") : "",
        name && name !== tag ? h("span", {}, name) : "",
        h("span", { class: "s" }, a ? `${tick} ${a.slice(0, 8)}…${a.slice(-4)}` : `no ${tick} wallet`));
      if (a) rows.push(b);
      return b;
    });
    if (!els.length) { box.replaceChildren(h("div", { class: "s tag-suggest-empty" }, `Nobody matches ${q}`)); }
    else box.replaceChildren(...els);
    at = rows.length ? 0 : -1; mark(); place(); box.hidden = false;
  };
  input.addEventListener("input", () => {
    const v = input.value.trim();
    if (v !== picked) { note.hidden = true; picked = ""; }
    clearTimeout(timer);
    const m = /^@([a-z0-9._-]+)$/i.exec(v);
    if (!m) { close(); return; }
    const q = m[1].toLowerCase(), my = ++seq;
    timer = setTimeout(async () => {
      const mine = (await suggestContactCards()).filter((c) => c.tag && c.tag.toLowerCase().includes(q))
        .sort((a, b) => a.tag.toLowerCase().indexOf(q) - b.tag.toLowerCase().indexOf(q));
      if (my !== seq) return;
      const cards = mine.map((card) => ({ card, contact: true }));
      draw(cards, v);
      if (q.length < 2) return;
      try {
        const r = await api("a.search", { q: v });
        if (my !== seq) return;
        const seen = new Set(mine.map((c) => c.tag));
        const more = (r.results || []).filter((c) => (c.tag || c.other_tag) && !seen.has(c.tag))
          .sort((a, b) => ((a.tag || a.other_tag).toLowerCase().startsWith(q) ? 0 : 1) - ((b.tag || b.other_tag).toLowerCase().startsWith(q) ? 0 : 1));
        draw(cards.concat(more.map((card) => ({ card }))), v);
      } catch { /* the directory isn't readable here: contacts only */ }
    }, 200);
  });
  input.addEventListener("keydown", (e) => {
    if (box.hidden) return;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      if (!rows.length) return;
      e.preventDefault();
      at = (at + (e.key === "ArrowDown" ? 1 : rows.length - 1)) % rows.length; mark();
      rows[at].scrollIntoView({ block: "nearest" });
    } else if (e.key === "Enter" && at >= 0) { e.preventDefault(); rows[at].click(); }
    else if (e.key === "Escape") { e.preventDefault(); close(); }
  });
  input.addEventListener("blur", () => setTimeout(close, 150));
  window.addEventListener("scroll", () => { if (!box.hidden) place(); }, true);
  window.addEventListener("resize", () => { if (!box.hidden) place(); });
}
async function openBook(input, k, closed) {
  const tick = (typeof TICKERS !== "undefined" && TICKERS[k]) || k.toUpperCase();
  const list = h("div", { class: "book-list" }, h("p", { class: "s" }, "Loading…"));
  const more = h("div", { class: "row" });
  const q = h("input", { type: "search", placeholder: "Search a name or @tag", class: "book-q" });
  const done = () => { pop.remove(); if (closed) closed(); input.focus(); };
  const pick = (addr) => {
    input.value = addr;
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new Event("change", { bubbles: true }));
    done();
  };
  const row = (card, mark) => {
    const a = bookAddr(card, k);
    const name = card.profile && (card.profile.n || card.profile.name);
    // Bold only what the chain proves: the ARCADE @tag, the @tag on the card's home ledger, or a DogeFeed handle (a
    // winning name the address holds). A profile's name is free text anyone can write, so it is shown plain beside it.
    const tag = card.tag || card.other_tag;
    const proven = tag ? "@" + tag : card.home && card.home.via === "DogeFeed" && name ? name : "";
    const plain = name && name !== proven && name !== tag ? name : "";
    return h("button", { class: "tagpick-row book-row" + (a ? "" : " none"), disabled: !a, onclick: () => a && pick(a), title: a || `No ${tick} wallet published` },
      h("b", {}, proven || (card.address || "").slice(0, 12) + "…"), mark ? h("span", { class: "pill" }, mark) : "", " ",
      plain ? h("span", {}, plain + " ") : "",
      h("span", { class: "s" }, a ? `${tick} ${a.slice(0, 10)}…${a.slice(-6)}` : `no ${tick} wallet published`));
  };
  const pop = h("div", { class: "tagpick book-pop", role: "dialog", "aria-label": "Address book",
    onclick: (e) => { if (e.target === pop) done(); }, onkeydown: (e) => { if (e.key === "Escape") done(); } },
    h("div", { class: "tagpick-card book-card" },
      h("h3", {}, "Address book"),
      h("p", { class: "s" }, `Your contacts, then everyone with an ARCADE ID. A click puts their ${tick} address in the box; greyed ones haven't published a ${tick} wallet.`),
      q, list, more,
      h("button", { class: "ghost", onclick: done }, "Close")));
  document.body.append(pop);
  q.focus();
  let off = 0, seq = 0, shown = [];
  const contacts = [];
  try {
    const c = (await api("a.contacts")).contacts || [];
    for (const x of c) {
      let card = null;
      if (x.tag) { try { card = await api("a.profile", { tag: x.tag }); card.tag = card.tag || x.tag; } catch { /* not readable */ } }
      contacts.push(card || { tag: x.tag, address: (x.addresses || {}).arcade, wallets: [], profile: { n: x.name } });
    }
  } catch { /* no address book yet */ }
  const page = async (add) => {
    const my = ++seq;
    try {
      const r = await api("a.directory", { offset: off, n: 50 });
      if (my !== seq) return;
      const cards = (r.results || []).filter((c) => !contacts.some((x) => x.tag && x.tag === c.tag));
      shown = add ? shown.concat(cards) : cards;
      list.replaceChildren(
        contacts.length ? h("div", { class: "k" }, "Your contacts") : "", ...contacts.map((c) => row(c, "contact")),
        h("div", { class: "k" }, `Everyone on ARCADE (${r.total})`), ...shown.map((c) => row(c)));
      off += 50;
      more.replaceChildren(off < r.total ? h("button", { onclick: () => page(true) }, "More") : "");
    } catch (e) { if (my === seq) list.replaceChildren(...contacts.map((c) => row(c, "contact")), h("p", { class: "s" }, `The ARCADE directory isn't readable here: ${e.message}`)); }
  };
  let t = null;
  q.oninput = () => {
    clearTimeout(t);
    t = setTimeout(async () => {
      const v = q.value.trim();
      if (v.replace(/^@/, "").length < 2) { off = 0; page(false); return; }
      const my = ++seq;
      try {
        const r = await api("a.search", { q: v });
        if (my !== seq) return;
        const res = r.results || [];
        list.replaceChildren(...(res.length ? res.map((c) => row(c)) : [h("p", { class: "s" }, `Nobody matches ${v}.`)]));
        more.replaceChildren();
      } catch (e) { if (my === seq) list.replaceChildren(h("p", { class: "s" }, e.message)); }
    }, 300);
  };
  page(false);
}

// A × at the top right of every box that opens for something to do (2026-12-10: a Send box stayed open under another
// tab): the Wallet's panels and any element with class "closable" (Inscribe's pick and review boxes). It hides the
// box and tells it ("box:closed"), so what it was about to do is dropped. Boxes refilled with replaceChildren get it
// back at once.
function addBoxX(el) {
  if (!el || el.nodeType !== 1 || el.querySelector(":scope > .box-x")) return;
  const b = document.createElement("button");
  b.type = "button"; b.className = "box-x"; b.title = "Close"; b.setAttribute("aria-label", "Close"); b.textContent = "×";
  b.addEventListener("click", (e) => { e.stopPropagation(); el.hidden = true; el.dispatchEvent(new CustomEvent("box:closed")); });
  el.prepend(b);
}
const BOX_SEL = ".wl-panel, .closable";
function scanBoxes(root) {
  if (!root || root.nodeType !== 1) return;
  if (root.matches(BOX_SEL)) addBoxX(root);
  root.querySelectorAll(BOX_SEL).forEach(addBoxX);
}
new MutationObserver((ms) => {
  for (const m of ms) {
    if (m.target.nodeType === 1 && m.target.matches(BOX_SEL)) addBoxX(m.target);
    for (const n of m.addedNodes) scanBoxes(n);
  }
}).observe(document.documentElement, { childList: true, subtree: true });
window.addEventListener("DOMContentLoaded", () => scanBoxes(document.body));

// Boxes for something private, and the frames (2026-12-27). Every frame in these windows is somebody else's page: a site,
// an inscription, an app. While a box for recovery words, a private key or a password is in sight or in use, no frame is
// in the document (put away, not only hidden; one with saves first closes, hidden and inert, see closeFrame). Each comes back (loaded again) where it was, once none is and its place is
// in sight.
// Private: every password box, and whatever is marked data-private (webui.rs checks that such boxes are).
const PRIVATE_SEL = 'input[type="password"], [data-private]';
const framesAway = new Map();   // the note in its place -> the frame
const privateSeen = new Set(), notesSeen = new Set();
const isPrivate = (e) => !!(e && e.closest && e.closest(PRIVATE_SEL));
const privateNow = () => isPrivate(document.activeElement) || [...privateSeen].some((e) => e.isConnected && e.matches(PRIVATE_SEL));
const framesClosing = new Set();
function putFramesAway() {
  for (const f of document.querySelectorAll("iframe")) {
    if (framesClosing.has(f)) continue;
    const note = document.createElement("div");
    note.className = "frame-away";
    note.textContent = "Put away while this window has a box for something private. The page loads again after.";
    if (/[?&]saves=/.test(f.getAttribute("src") || "")) { closeFrame(f, note); continue; }
    framesAway.set(note, f);
    f.replaceWith(note);
    f.dispatchEvent(new Event("frame:away"));
    boxSight.observe(note);
  }
}
// A page that saves (browse.js) may do so only as it closes, and one taken away isn't heard: it is hidden and takes no
// input from now on, a blank page takes its place (as closeSite does), and its last words are waited for, 400 ms at most.
// Nothing can be typed into a private box until it is gone (the last listener below).
function closeFrame(f, note) {
  framesClosing.add(f);
  f.before(note);
  f.hidden = true; f.inert = true;
  f.style.setProperty("display", "none", "important");
  f.blur();
  f.dispatchEvent(new Event("frame:away"));
  let done = false;
  const gone = () => {
    if (done) return;
    done = true;
    f.remove();
    f.hidden = false; f.inert = false;
    f.style.removeProperty("display");
    framesClosing.delete(f);
    if (!note.isConnected) return;   // its place went to something else meanwhile
    framesAway.set(note, f);
    boxSight.observe(note);
    if (!privateNow()) framesBack();
  };
  f.addEventListener("load", () => setTimeout(gone, 80), { once: true });
  setTimeout(gone, 400);
  try { f.contentWindow.location.replace("about:blank"); } catch { gone(); }
}
// From a page that is closing only what it saves is heard: it asks for nothing any more.
window.addEventListener("message", (e) => {
  if (e.data && e.data.arcade === "saves") return;
  for (const f of framesClosing) if (e.source && e.source === f.contentWindow) { e.stopImmediatePropagation(); return; }
}, true);
let framesTimer = 0;
function framesBack() {
  clearTimeout(framesTimer);
  // (Not at once: the eye and the scroll go back and forth over a box.)
  if (framesAway.size) framesTimer = setTimeout(() => {
    if (privateNow()) return;
    for (const [note, f] of framesAway) {
      if (note.isConnected && !notesSeen.has(note)) continue;
      framesAway.delete(note); notesSeen.delete(note); boxSight.unobserve(note);
      if (!note.isConnected) continue;   // its place went to something else meanwhile
      note.replaceWith(f);
      f.dispatchEvent(new Event("frame:back"));
    }
  }, 700);
}
const boxSight = new IntersectionObserver((es) => {
  for (const e of es) {
    const seen = framesAway.has(e.target) ? notesSeen : privateSeen;
    if (e.isIntersecting) seen.add(e.target); else seen.delete(e.target);
  }
  if (privateNow()) putFramesAway(); else framesBack();
});
function watchPrivate(n) {
  if (n.nodeType !== 1) return;
  if (n.matches(PRIVATE_SEL)) boxSight.observe(n);
  n.querySelectorAll(PRIVATE_SEL).forEach((e) => boxSight.observe(e));
}
new MutationObserver((ms) => {
  for (const m of ms) if (m.type === "attributes") watchPrivate(m.target); else m.addedNodes.forEach(watchPrivate);
  if (privateNow()) putFramesAway();   // (a frame made meanwhile too)
  else if (ms.some((m) => m.type === "attributes")) framesBack();
}).observe(document.documentElement, { childList: true, subtree: true, attributes: true, attributeFilter: ["data-private", "type"] });
watchPrivate(document.documentElement);
// Before the first key reaches such a box; and nothing is typed or pasted into one beside a frame.
window.addEventListener("focusin", (e) => { if (isPrivate(e.target)) putFramesAway(); }, true);
window.addEventListener("focusout", framesBack, true);
for (const k of ["keydown", "beforeinput", "paste"]) window.addEventListener(k, (e) => {
  if (!isPrivate(e.target) || !document.querySelector("iframe")) return;
  e.preventDefault(); e.stopImmediatePropagation();
  putFramesAway();
}, true);

// What a small text inscription is, for its card (2026-12-10): a -20 token operation ({"p":"drc-20","op":"mint",…},
// any chain's -20 format) or a name claim (one line, name.ending), else null.
function tokenOfText(text) {
  const s = String(text || "").trim();
  if (!s.startsWith("{") || s.length > 1000) return null;
  try {
    const o = JSON.parse(s);
    if (o && typeof o.p === "string" && /-20$/i.test(o.p) && typeof o.op === "string" && o.tick != null) return o;
  } catch { /* not JSON */ }
  return null;
}
function nameOfText(text) {
  const s = String(text || "").trim().toLowerCase();
  return /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(s) ? s : null;
}
const bigNum = (v) => { const s = String(v ?? ""); return /^\d+$/.test(s) && s.length < 16 ? Number(s).toLocaleString() : s; };
// A card face for a name or a token inscription, drawn over the card (My inscriptions, the Wallet's NFTs): "DNS NAME"
// and the name; "DRC-20 MINT" (the chain's own format) and the amount and ticker. null for any other text.
function textCard(text) {
  const t = tokenOfText(text);
  if (t) {
    const op = String(t.op).toLowerCase(), tick = String(t.tick);
    const big = op === "deploy" ? tick : `${bigNum(t.amt)} ${tick}`;
    const sub = op === "deploy" ? [t.max != null ? `max ${bigNum(t.max)}` : "", t.lim != null ? `${bigNum(t.lim)} a mint` : ""].filter(Boolean).join(" · ") : op === "transfer" ? "transfer note" : "";
    return h("div", { class: "tcard tcard-token" }, h("span", { class: "tcard-k" }, `${String(t.p).toUpperCase()} ${op.toUpperCase()}`),
      h("b", { class: "tcard-v" }, big), sub ? h("span", { class: "tcard-s" }, sub) : "");
  }
  const n = nameOfText(text);
  if (n) {
    const i = n.lastIndexOf(".");
    return h("div", { class: "tcard tcard-name" }, h("span", { class: "tcard-k" }, "DNS NAME"),
      h("b", { class: "tcard-v" }, n.slice(0, i), h("span", { class: "tcard-end" }, n.slice(i))));
  }
  return null;
}

// The Inscribe tab only where inscribing is (2026-12-10): the coins Inscribe writes on (inscribe.js CHAINS) and ARCADE
// (its Inscribe tab picks one of them). Picking Bitcoin or another coin hides it everywhere it shows (the tab bar and a
// theme's menus, toolbar, dock, desktop icons, start menu and windows: html[data-noinsc] in style.css); a window on
// Inscribe goes to the Wallet.
// D:// feeds by chain (arcaded dproto::FEEDS): DogeFeed is dogefeed.app's; the others are the same records written by
// arcades, named by their coin. One list for the Explore and Inscribe views.
const FEED_INFO = {
  doge: { name: "DogeFeed", coin: "DOGE", chain: "Dogecoin" },
  dgb: { name: "DigiFeed", coin: "DGB", chain: "DigiByte" }, dgbtest: { name: "DigiFeed testnet", coin: "DGB", chain: "DigiByte testnet" },
  pep: { name: "PepeFeed", coin: "PEP", chain: "Pepecoin" }, peptest: { name: "PepeFeed testnet", coin: "PEP", chain: "Pepecoin testnet" },
  flop: { name: "FlopFeed", coin: "FLOP", chain: "Flopcoin" }, wjk: { name: "WojakFeed", coin: "WJK", chain: "Wojakcoin" },
  shic: { name: "ShibaFeed", coin: "SHIC", chain: "Shibacoin" },
};
const INSC_KEYS = new Set(["doge", "dogetest", "pep", "peptest", "dgb", "dgbtest", "flop", "wjk", "shic", "ltc", "ltctest", "btc", "btctest",
  "bel", "lky", "jkc", "arc", "arctest"]);
const tabShown = (k) => !(k === "inscribe" && document.documentElement.dataset.noinsc);
function paintInscTab() {
  let key = "";
  try { key = (window.arcadeChain && window.arcadeChain() || {}).key || ""; } catch { /* none yet */ }
  const off = !!key && !INSC_KEYS.has(key);
  const r = document.documentElement;
  if (off) r.dataset.noinsc = "1"; else delete r.dataset.noinsc;
  if (off && document.querySelector("nav button[data-tab].on")?.dataset.tab === "inscribe") document.querySelector('nav button[data-tab="wallet"]')?.click();
}
window.addEventListener("arcade:chain", paintInscTab);
window.addEventListener("load", paintInscTab);
