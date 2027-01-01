// Arcade V1.0 desktop: everything goes through arcaded's local API (one JSON request each);
// $, api, h and the coin helpers are in common.js.

// The chain picked at the top (explorer.js owns the picker); every tab follows it.
const picked = () => (window.arcadeChain && window.arcadeChain()) || { key: HOME.key, name: HOME.name, home: true };
const coins = (sats, key) => coinNum(sats) + " " + (TICKERS[key || picked().key] || "");
window.addEventListener("arcade:chain", () => refresh());
const short = (s, n = 12) => (s && s.length > n ? s.slice(0, n) + "…" : s || "");
function msg(el, text, kind = "") { el.textContent = text; el.className = "msg " + kind; }
function rows(tbody, items, cells) {
  tbody.replaceChildren(...items.map((it) => {
    const tr = document.createElement("tr");
    cells(it).forEach(([text, cls]) => { const td = document.createElement("td"); td.textContent = text; if (cls) td.className = cls; tr.append(td); });
    return tr;
  }));
}

// Tabs
document.querySelectorAll("nav button").forEach((b) => b.addEventListener("click", () => {
  document.querySelectorAll("nav button").forEach((x) => x.classList.toggle("on", x === b));
  document.querySelectorAll(".tab").forEach((t) => t.classList.toggle("on", t.id === b.dataset.tab));
  refresh();
}));

// A file or a link dropped beside a place that takes it does nothing: the webview would open it in place of this page.
// (WebKitGTK lists a file only as "text/uri-list", as it does a link.)
for (const ev of ["dragenter", "dragover", "drop"]) window.addEventListener(ev, (e) => {
  const has = (t) => !!e.dataTransfer?.types.includes(t), on = (q) => !!e.target.closest?.(q);
  if (e.defaultPrevented || !(has("Files") || has("text/uri-list")) || on("input[type=file]") || (!has("Files") && on("input, textarea"))) return;
  e.preventDefault();   // (no dropEffect "none": WebKit then takes the drop as not handled here, and opens it)
});

let state = { wallet: false, keys: [], claims: [] };

async function refreshHome() {
  const s = await api("status");
  state.wallet = s.wallet;
  $("conn").textContent = "connected"; $("conn").className = "pill ok";
  $("w-loading").hidden = true;
  if (!$("home").classList.contains("on")) return;
  // Side by side: the mesh doesn't wait for the getting-started card.
  await Promise.all([drawStart(), api("mesh.overview").then(drawMesh), drawWelcome(), drawScreening()]);
}

// Home: content screening (screening.status), shown until the operator chose how pictures and text are checked, and
// again whenever the screening stops working. Off until chosen: borrowing (within a daily cap) is one click; their own model
// is encouraged.
const ARC = (u) => { const a = u / 1e8; return a >= 0.01 ? a.toFixed(2) : a >= 0.0001 ? a.toFixed(4) : a > 0 ? a.toPrecision(2) : "0"; };
// Home notices (.pp-banner.fold) fold down to their title and first line with Hide, and open again with Show
// (or a click on the title). Each remembers its choice in this window; a notice that comes back still shows its
// first line, so a problem is never hidden away completely.
function foldNotice(box) {
  const key = "arcade.fold." + box.id;
  let folded = false;
  try { folded = localStorage.getItem(key) === "1"; } catch {}
  const btn = h("button", { class: "small fold-btn", type: "button" });
  const set = (f, keep) => {
    folded = f;
    box.classList.toggle("folded", f);
    btn.textContent = f ? "Show" : "Hide";
    btn.setAttribute("aria-expanded", String(!f));
    if (keep) try { localStorage.setItem(key, f ? "1" : "0"); } catch {}
  };
  btn.addEventListener("click", () => set(!folded, true));
  box.querySelector(":scope > b")?.addEventListener("click", () => set(!folded, true));
  box.append(btn);
  set(folded, false);
}
document.querySelectorAll(".pp-banner.fold").forEach(foldNotice);

const SCR = { busy: false, sig: null };
async function drawScreening() {
  const st = await api("screening.status").catch(() => null);
  const box = $("h-screen");
  if (!st || (st.chosen && (st.working || st.mode === "off"))) { box.hidden = true; SCR.sig = null; return; }
  const cur = st.borrow && st.borrow.current;
  const top = st.borrow && st.borrow.top_up;
  const needsCredit = /credit/.test(st.why || "");
  const sig = JSON.stringify([st.chosen, st.mode, st.working, st.why, cur && [cur.model, cur.who, cur.per_text, cur.per_picture], top && top.who, SCR.busy]);
  box.hidden = false;
  if (sig === SCR.sig) return;
  SCR.sig = sig;
  $("h-screen-text").textContent = !st.chosen
    ? "Screening is off: choose whether this arcade checks pictures and text before showing them."
    : `Screening isn't working: ${st.why}.`;
  $("h-screen-warn").textContent = "This arcade shows what anyone puts on the chains it reads: pictures and text can be sexual, violent or illegal. Screening checks each one with a model first: sensitive content is covered, illegal content is never served.";
  $("h-screen-how").textContent = cur
    ? `Borrowing ${cur.model} from ${cur.who}: about ${ARC(cur.per_text)} ARCADE a text, ${ARC(cur.per_picture)} a picture. The cheapest screening model that passes the test is used; it is tested again every 6 hours and replaced if it drops. Running your own model is best: the same verdicts every day.`
    : st.mode === "borrow" ? `Borrowing: ${st.why || "looking for a screening model on the mesh"}. Running your own model is best: the same verdicts every day.`
    : `Running your own screening model is best: the same verdicts every day. Borrowing is the easy start: it pays a screening model on the mesh from this wallet, at most ${ARC(st.day_cap)} ARCADE a day (change it in Options).`;
  const set = async (body, said) => {
    SCR.busy = true; drawScreening();
    try { await api("screening.set", body); say("h-screen-msg", said); }
    catch (e) { say("h-screen-msg", e.message, true); }
    SCR.busy = false; SCR.sig = null; drawScreening();
  };
  const btns = [];
  if (!st.chosen || st.mode !== "borrow") {
    btns.push(h("button", { class: "primary", disabled: SCR.busy, onclick: () => set({ mode: "borrow" }, "Borrowing the cheapest screening model that passes the test.") }, `Borrow screening (up to ${ARC(st.day_cap)} ARCADE a day)`));
  }
  if (needsCredit && top) {
    btns.push(h("button", { class: st.chosen ? "primary" : "", disabled: SCR.busy, onclick: async () => {
      SCR.busy = true;
      try { const r = await api("screening.topup", { amount: 10000000 }); say("h-screen-msg", `Paid 0.1 ARCADE of screening credit to ${r.to}. It counts once in a block (about 2.5 minutes); screening starts by itself.`); }
      catch (e) { say("h-screen-msg", e.message, true); }
      SCR.busy = false; SCR.sig = null; drawScreening();
    } }, `Top up 0.1 ARCADE at ${top.who}`));
  }
  btns.push(h("button", { onclick: () => { goTab("options"); setTimeout(() => $("o-screen").scrollIntoView({ block: "start" }), 50); } }, st.chosen ? "Screening settings…" : "Use my own model…"));
  if (!st.chosen) {
    btns.push(h("button", { disabled: SCR.busy, onclick: () => {
      if (!confirm("Keep screening off? Pictures and text from the chains are then shown unchecked, here and to anyone who can reach this arcade's pages, including content that may be illegal.")) return;
      set({ mode: "off" }, "Screening is off. You can turn it on again in Options.");
    } }, "Keep it off"));
  }
  $("h-screen-btns").replaceChildren(...btns);
}

// Home: new arcades waiting for their welcome (faucet.newcomers), each with a "Welcome to the arcade" button, and the
// welcomers high scores. The first arcade whose payment lands welcomes it; the notice goes away on every arcade once
// one has (a payment notice heard over the mesh, or the coins seen on the chain).
const WEL = { busy: null, sig: null };
async function drawWelcome() {
  const w = await api("faucet.newcomers").catch(() => null);
  const box = $("h-welcome");
  if (!w) { box.hidden = true; $("h-welcomers").hidden = true; return; }
  box.hidden = !w.open.length;
  const amt = w.amount / 1e8;
  const sig = JSON.stringify([w.open.map((n) => n.node), w.can_send, w.amount, w.auto, WEL.busy]);
  if (sig !== WEL.sig) {
    WEL.sig = sig;
    $("h-welcome-text").textContent = w.open.length === 1
      ? `One new arcade joined. Welcome it with ${amt} ARCADE so it can claim its @handle now: the first arcade to do it gets a point.`
      : `${w.open.length} new arcades joined. Welcome them with ${amt} ARCADE each so they can claim their @handles now: the first arcade to welcome each gets a point.`;
    $("h-welcome-list").replaceChildren(...w.open.map((n) => {
      const who = n.name ? `${n.name} (${n.node.slice(0, 12)}…)` : `Arcade ${n.node.slice(0, 12)}…`;
      const b = h("button", { class: "primary" }, WEL.busy === n.node ? "Sending…" : "Welcome to the arcade");
      b.disabled = !w.can_send || !!WEL.busy;
      if (!w.can_send) b.title = "This arcade needs a wallet and its own caught-up copy of the ARCADE chain to send a welcome.";
      b.addEventListener("click", () => welcomeArcade(n.node));
      return h("li", {}, h("span", { class: "who" }, who), " ", h("span", { class: "when", "data-auto": n.auto_after }, ""), " ", b);
    }));
  }
  // The automatic welcomes' countdown, updated in place.
  document.querySelectorAll("#h-welcome-list .when").forEach((el) => {
    const left = Number(el.dataset.auto) - Date.now() / 1000;
    el.textContent = left > 0 ? `people first: ${Math.ceil(left / 60)} min before automatic welcomes` : "automatic welcomes may go any moment";
  });
  const sc = w.scores || { top: [] };
  $("h-welcomers").hidden = !sc.top.length;
  $("h-welcomers-list").replaceChildren(...sc.top.map((t) =>
    h("li", {}, h("b", {}, t.tag ? `@${t.tag}` : `${t.address.slice(0, 10)}…`), ` ${t.welcomes === 1 ? "1 welcome" : `${t.welcomes} welcomes`}`)));
}

async function welcomeArcade(id) {
  WEL.busy = id;
  drawWelcome();
  try {
    const r = await api("faucet.welcome", { node: id });
    say("h-welcome-msg", `Sent ${r.amount / 1e8} ARCADE (transaction ${String(r.txid).slice(0, 12)}…). If it is the first payment in a block, the point is yours.`);
  } catch (e) {
    say("h-welcome-msg", e.message, true);
  }
  WEL.busy = null;
  WEL.sig = null;
  drawWelcome();
}

// Home: a getting-started guide until this arcade's owner has a handle.
const goTab = (t) => { const b = document.querySelector(`nav button[data-tab="${t}"]`); if (b) b.click(); };
// Getting started, all on Home (Martin): make the wallet here (its 12 words shown here, with
// "I wrote them down"), wait for 1 test coin (asked for by itself), claim the @handle here.
// The card goes away once the handle is confirmed.
const START = { phrase: null, pathsNote: "", saved: false, tag: "", checked: null, busy: false, msg: "", waiting: null };
// How often a claim that waits for the wallet's proofs (code proofs_wait) is asked again by itself.
const CLAIM_RETRY_MS = 15000;
// Claim @tag on the first-run screen. A new wallet's claim waits until its wallet proofs are in a block (they need a
// little ARCADE first): the answer says what it waits for; that is shown as a status and the claim is asked again by
// itself (drawStart, every CLAIM_RETRY_MS) instead of failing. Any other answer is shown as it is.
async function claimHandle(tag) {
  START.busy = true; drawStart.sig = null; drawStart();
  try { await api("tag.claim", { tag }); START.msg = ""; START.checked = null; START.waiting = null; }
  catch (e) {
    if (e.code === "proofs_wait") {
      START.waiting = { tag, at: Date.now() };
      START.msg = `${e.message.replace(/^proofs_wait:\s*/, "")}. Keep this window open: @${tag} is asked for again by itself (last asked ${new Date().toLocaleTimeString()}).`;
    } else { START.waiting = null; START.msg = e.message; }
  }
  START.busy = false; drawStart.sig = null; refresh();
}

// What a restore of another wallet's words reads: one address of each kind (docs/WALLET.md), so a wallet that used a new
// address each time shows only a part of its coins here, or none.
const FIRST_ONLY = "Words from another wallet: only the first address of each kind is read on each coin, not the later ones or the change. Coins on those don't show here, but they aren't lost: keep the old wallet and its words until you have moved them.";
// Address paths (docs/WALLET.md): which coin types a wallet's words use. The words for a restore's answer.
function pathsText(r) {
  if (!r || !r.paths) return "";
  const which = r.paths === "shared" ? "ARCADE's shared paths (coin type 3 for every coin but Bitcoin)" : "standard paths (each coin's own coin type, as other wallets use)";
  const why = r.detected && r.detected.why && r.detected.why !== "chosen" ? ` Found: ${r.detected.why}.` : "";
  return ` Addresses: ${which}.${why}${r.paths === "standard" ? " " + FIRST_ONLY : ""}`;
}
// The arcade can't tell yet where restored words come from (code paths_unknown): it never guesses, so ask here, then
// do the same again with the answer. False when `e` is another error (the caller shows it).
function askPaths(box, e, again) {
  if (!e || e.code !== "paths_unknown") return false;
  const old = box.nextElementSibling;
  if (old && old.classList.contains("paths-ask")) old.remove();
  const go = (paths) => async () => {
    row.remove(); msg(box, "Working…");
    try { await again(paths); } catch (x) { if (!askPaths(box, x, again)) msg(box, x.message, "bad"); }
  };
  const row = h("div", { class: "row paths-ask" },
    h("button", { class: "primary", onclick: go("shared") }, "Words from ARCADE"),
    h("button", { onclick: go("standard") }, "Words from another wallet"));
  msg(box, e.message.replace(/^paths_unknown:\s*/, "") + " " + FIRST_ONLY, "bad");
  box.insertAdjacentElement("afterend", row);
  return true;
}
// "Words from": let the arcade find out, or say ARCADE (shared paths) or another wallet (standard paths).
function pathsPick() {
  return h("select", { class: "paths-pick", title: "Which addresses these words use: found from the chains, or say where they come from" },
    h("option", { value: "" }, "Words from: find out"), h("option", { value: "shared" }, "Words from ARCADE"), h("option", { value: "standard" }, "Words from another wallet"));
}
async function drawStart() {
  const st = await api("start.status").catch(() => null);
  const box = $("h-start");
  if (!st || (st.tag && !START.phrase)) { box.hidden = true; drawStart.sig = null; return; }
  box.hidden = false;
  const c = st.claim && st.claim.status !== "failed" ? st.claim : null;
  const failed = st.claim && st.claim.status === "failed" ? st.claim : null;
  // A claim waiting for the wallet's proofs: asked again by itself until it is taken (or refused for another reason).
  if (c) START.waiting = null;
  else if (START.waiting && !START.busy && st.wallet && !START.phrase && Date.now() - START.waiting.at >= CLAIM_RETRY_MS) { claimHandle(START.waiting.tag); return; }
  // The chain the @handle is claimed on (ARCADE when it runs here; docs/HOMECHAIN.md phase 3) and its coin.
  const coin = (st.chain && st.chain.unit) || homeTicker();
  const chainName = (st.chain && st.chain.name) || HOME.name;
  const onArcade = !!st.chain && st.chain.key !== HOME.key;
  const need = onArcade ? "0.01" : "1";
  const walletDone = st.wallet && !START.phrase;
  const coinsHere = st.balance > 0;
  // It came once (kept by the arcade): the new wallet's own records spend it at once, so the balance is 0 again until
  // the change is in a block. That is not "waiting for it".
  const arrived = coinsHere || st.arrived === true;
  // Redrawn only when something a step shows changes (typing must survive the 4 s refresh);
  // the "asked … ago" line is updated in place.
  const sig = JSON.stringify([coin, st.waiting_for_chain, st.wallet, !!START.phrase, START.saved, coinsHere, arrived, !!st.faucet, st.faucet && st.faucet.status, c && [c.tag, c.status, c.note], failed && failed.tag, START.checked, START.busy, START.msg]);
  // A fresh install reads the chain first; a coin paid in a recent block shows once it's there.
  const catchUp = () => st.height != null && st.best != null && st.best > st.height + 2
    ? `Your arcade is still reading the ${chainName} chain (block ${num(st.height)} of ${num(st.best)}, ${Math.floor(st.height * 100 / st.best)}%); the coin shows once it gets there.`
    : "";
  const used = !!c && (c.status === "sent" || c.status === "confirmed");
  // A fresh install reaching the ARCADE chain the first time (step 3 of no home chain): it waits, nothing to do.
  const reaching = onArcade && st.waiting_for_chain === true;
  const askedText = () => !st.wallet ? `It's asked for by itself as soon as your wallet exists.`
    : reaching && !arrived ? `Finding arcades on the mesh that keep the ${chainName} chain (usually under a minute). The coin is asked for as soon as one is reached.`
    : used ? `Received, and used to publish your @handle.`
    : coinsHere ? `Here: ${coinNum(st.balance)} ${coin}. That pays for publishing your @handle.`
    : arrived ? `Received. A new wallet publishes its own records with it first; what is left shows here again after the next block.`
    : st.faucet && st.faucet.status === "paid" ? `Another arcade says it sent it${st.faucet.txid ? ` (transaction ${st.faucet.txid.slice(0, 12)}…)` : ""}. ${catchUp() || "It shows here once that payment arrives; if it doesn't, your arcade asks again by itself."}`
    : st.faucet ? `Asked the arcade mesh for it ${ago(st.faucet.at) === "just now" ? "just now" : ago(st.faucet.at) + " ago"}; another arcade sends it, usually within a minute or two. Nothing to do: it's used as soon as it arrives, even before a block confirms it.${catchUp() ? " " + catchUp() : ""}`
    : `It's asked for by itself in a moment.`;
  if (sig === drawStart.sig) {
    const el = $("h-asked");
    if (el) el.textContent = askedText();
    return;
  }
  drawStart.sig = sig;

  // 1. The wallet.
  let s1;
  if (START.phrase) {
    const done = h("button", { class: "primary", disabled: !START.saved, onclick: () => { START.phrase = null; START.saved = false; drawStart.sig = null; refresh(); } }, "Done");
    s1 = [h("div", { class: "hint" }, "Write these 12 words down, in order, and keep them somewhere safe. They are shown once, and they're the only way to get your wallet and @handle back."),
      h("div", { class: "phrase start-phrase", "data-private": "" }, START.phrase),
      START.pathsNote ? h("div", { class: "hint" }, START.pathsNote) : null,
      h("label", { class: "start-check" }, h("input", { type: "checkbox", checked: START.saved, onchange: (e) => { START.saved = e.target.checked; done.disabled = !START.saved; } }), " I wrote them down"),
      h("div", { class: "row" }, done)];
  } else if (st.wallet) {
    s1 = [h("div", { class: "hint" }, "Done. Your wallet is kept on this PC; its 12 words are the only backup.")];
  } else {
    const make = h("button", { class: "primary", onclick: async () => {
      make.disabled = true;
      try { const r = await api("wallet.create"); START.phrase = r.phrase; START.pathsNote = r.paths_note || ""; START.saved = false; drawStart.sig = null; refresh(); }
      catch (e) { make.disabled = false; alert(e.message); }
    } }, "Create a new wallet");
    s1 = [h("div", { class: "hint" }, "New here: create a wallet; you'll get 12 words to write down. Had one before: type its 12 words below instead to restore it, your @handle and coins included."),
      h("div", { class: "row" }, make), restoreBox()];
  }

  // 2. One test coin.
  const s2 = [h("div", { class: "hint", id: "h-asked" }, askedText()),
    !arrived && !used ? h("div", { class: "hint" }, `Why: your @handle is published on the ${chainName} chain, and publishing pays a small network fee. ${coin} is the test coin of that chain; it has no money value.`) : null];

  // 3. The @handle, claimed here.
  let s3;
  if (c) {
    const step = c.status === "sent" ? "published; it's yours once the next block confirms it (about a minute)" : c.status === "funding" ? (arrived ? `waiting until your test coin is free again, then it's published by itself` : `waiting for the test coin, then it's published by itself`) : c.note || c.status;
    s3 = [h("div", { class: "hint" }, `@${c.tag}: ${step}.`)];
  } else if (!st.wallet || START.phrase) {
    s3 = [h("div", { class: "hint" }, "Your name on the arcade (2–24 characters: a–z, 0–9 and _), seen by every arcade. Pick it here once your wallet is made.")];
  } else {
    const input = h("input", { placeholder: "yourname", maxlength: "24", autocomplete: "off", value: START.tag, oninput: (e) => { START.tag = e.target.value.toLowerCase(); if (START.checked || START.waiting) { START.checked = null; START.waiting = null; START.msg = ""; drawStart.sig = null; drawStart(); } } });
    const check = h("button", { disabled: START.busy, onclick: async () => {
      START.busy = true; START.waiting = null;
      try { const r = await api("tag.check", { tag: START.tag }); START.checked = r.available ? r.tag : null; START.msg = r.available ? `@${r.tag} is free.` : `@${r.tag} isn't available: ${r.reason}`; }
      catch (e) { START.checked = null; START.msg = e.message; }
      START.busy = false; drawStart.sig = null; drawStart();
    } }, "Check");
    const claim = h("button", { class: "primary", disabled: !START.checked || START.busy || reaching || !!START.waiting, onclick: () => claimHandle(START.checked) }, START.waiting ? "Waiting…" : "Claim");
    s3 = [h("div", { class: "hint" }, failed ? `@${failed.tag} didn't work (${failed.note}); pick another.` : "Your name on the arcade (2–24 characters: a–z, 0–9 and _). It's published on the chain, so every arcade sees it."),
      h("div", { class: "row start-claim" }, h("span", { class: "at" }, "@"), input, check, claim),
      START.msg ? h("p", { class: "msg " + (START.waiting ? "" : START.checked ? "ok" : "bad") }, START.msg) : null,
      catchUp() ? h("div", { class: "hint" }, "Restored a wallet that already has a name? It comes back here by itself once it's found on the chain; no need to claim a new one.") : null];
  }

  const steps = [
    { done: walletDone, title: START.phrase ? "Your 12 words" : st.wallet ? "Your wallet" : "Make your wallet, or restore yours", body: s1 },
    { done: arrived || used, title: arrived || used ? `${need} ${coin} for your @handle` : `Waiting for ${need} ${coin}`, body: s2 },
    { done: false, title: "Claim your @handle", body: s3 },
  ];
  $("h-steps").replaceChildren(...steps.map((x, i) => h("li", { class: x.done ? "done" : "" },
    h("span", { class: "n" }, x.done ? "✓" : String(i + 1)),
    h("div", { class: "start-body" }, h("b", {}, x.title), ...x.body))));
}

// Restore a wallet from its words right on Home (the same as the Wallet tab's Restore).
let restoring = false;
function restoreBox() {
  const ta = h("textarea", { rows: "2", "data-private": "", placeholder: "or: your 12 words, separated by spaces", autocomplete: "off", spellcheck: "false", autocapitalize: "off", autocorrect: "off", class: "start-words" });
  const m = h("p", { class: "msg" });
  const pick = pathsPick();
  const b = h("button", { onclick: async () => {
    if (restoring) return;
    restoring = true; b.disabled = true; msg(m, "Restoring…");
    const run = async (paths) => {
      const r = await api("wallet.create", { phrase: ta.value.trim().toLowerCase().split(/\s+/).join(" "), paths });
      ta.value = "";
      msg(m, "Restored. Your addresses, @handle and coins show up as the chain is read." + pathsText(r), "ok");
      drawStart.sig = null;
      refresh();
    };
    try { await run(pick.value); } catch (e) { if (!askPaths(m, e, run)) msg(m, e.message, "bad"); }
    finally { restoring = false; b.disabled = false; }
  } }, "Restore my wallet");
  const web = IN_BROWSER ? h("p", { class: "hint" }, "In a browser, your words go through your tunnel to this arcade only. Do it on a computer you trust: browser extensions can read what a page shows.") : null;
  return h("div", { class: "start-restore" }, ta, web, h("div", { class: "row" }, b, pick), h("p", { class: "hint" }, FIRST_ONLY), m);
}

// Home: every arcade linked or heard lately, who runs it, and what it offers per chain.
const ago = (t) => { const d = Math.max(0, Date.now() / 1000 - t); return d < 90 ? "just now" : d < 5400 ? `${Math.round(d / 60)} min` : d < 172800 ? `${Math.round(d / 3600)} h` : `${Math.round(d / 86400)} days`; };
const num = (n) => (n == null ? "?" : Number(n).toLocaleString());
const gb = (b) => (b ? `${(b / 1e9).toFixed(b < 1e10 ? 1 : 0)} GB` : "");
function chip(text, kind = "", tip) { return h("span", { class: "chip " + kind, title: tip }, text); }
function chainChips(c) {
  const out = [];
  if (c.holds) out.push(chip(`block ${num(c.holds.h)}`), ...(c.holds.ix || []).map((x) => chip(IX_NAMES[x] || x, "on")));
  if (c.lends != null) out.push(chip(`lends its Core · block ${num(c.lends)}`, "on"));
  if (c.blocks != null) out.push(chip(`serves blocks to ${num(c.blocks)}`));
  const cc = c.chain_copy;
  if (cc && cc.ready) out.push(chip(`chain copy ready · block ${num(cc.ready.h)}${cc.ready.bytes ? " · " + gb(cc.ready.bytes) : ""}`, "on"));
  else if (cc && cc.can) out.push(chip("can make a chain copy", "on"));
  else if (cc) out.push(chip("no chain copies", "off", cc.why || "not offered"));
  const o = c.ord;
  if (o && o.mode === "walk") out.push(chip(`walks ord to ${num(o.walk)}`));
  else if (o && o.mode === "help") out.push(chip("helps walk ord"));
  if (o && o.snapshot) out.push(chip(`ord snapshot · block ${num(o.snapshot.h)}${o.snapshot.whole ? "" : " (partial)"}`, "on"));
  const l = c.ledger;
  if (l && l.copy) out.push(chip(`ledger copy · block ${num(l.copy.h)}${l.copy.whole ? "" : " (partial)"}`, "on"));
  const x = c.ledger_check;
  if (x) out.push(x.same === true ? chip(`ledger matches ours to ${num(x.at)}`, "on") : x.same === false ? chip(`ledger differs from ours at ${num(x.at)}`, "bad") : chip(`ledger at ${num(x.h)}`));
  return out;
}
const IX_NAMES = { addresses: "addresses", ord: "inscriptions", tokens: "tokens", names: "DNS names", maps: "maps", hdplay: "HDPlay games", ledger: "arcade ledger", profiles: "profiles", messages: "messages" };
// An arcade's round trip (mesh.overview ping_ms, the least of its link's last pings): "—" when not linked or not
// timed yet; marked when the link goes through a relay.
function pingPill(a) {
  const tip = "Round trip over the mesh link: the fastest of its last pings";
  if (!a.linked || a.ping_ms == null) return h("span", { class: "pill ping", title: tip }, "—");
  const ms = a.ping_ms < 10 ? a.ping_ms.toFixed(1) : Math.round(a.ping_ms);
  return h("span", { class: "pill ping", title: tip }, a.ping_via === "relay" ? `${ms} ms relayed` : `${ms} ms`);
}
// What an arcade runs on, when its operator shares it (mesh.overview machine, from its signed record): one short
// line, each figure as reported by it; the seal speed is measured from its own seals.
const sig2 = (x) => Number(x.toPrecision(2)).toString();
function machineLine(m) {
  if (!m) return null;
  const parts = [];
  if (m.cores) parts.push(`${m.cores} cores`);
  if (m.ram_gb) parts.push(`${m.ram_gb} GB`);
  const names = new Map();
  for (const g of m.gpus || []) {
    const n = String(g.name || "").replace(/^NVIDIA\s+/, "").replace(/^GeForce\s+/, "") + (g.unified ? " (unified)" : "");
    names.set(n, (names.get(n) || 0) + 1);
  }
  for (const [n, c] of names) parts.push(h("span", { translate: "no" }, c > 1 ? `${c}× ${n}` : n));
  if (m.disk_free_gb != null) parts.push(m.disk_free_gb >= 1000 ? `${(m.disk_free_gb / 1000).toFixed(1)} TB free` : `${m.disk_free_gb} GB free`);
  parts.push("reported");
  if (m.seal) parts.push(`seals ${sig2(m.seal / 3600)} core-h/GiB, measured`);
  const tip = [m.cpu, m.threads ? `${m.threads} threads` : null, m.os && m.arch ? `${m.os} ${m.arch}` : null].filter(Boolean).join(" · ");
  const kids = [];
  parts.forEach((p, i) => { if (i) kids.push(" · "); kids.push(typeof p === "string" ? h("span", {}, p) : p); });
  return h("div", { class: "meta machine", title: tip || null }, ...kids);
}

// The mesh on the Home tab (mesh.overview): this arcade, then a small panel per arcade or browser. A click on a panel
// opens its details under its row. Searched, narrowed to a chain, sorted, and shown a part at a time, so it stays
// readable however many there are.
const MESH_PAGE = 24;
const MESHV = { ov: null, tab: "arcades", open: null, me: false, q: "", chain: "", sort: "chains", shown: MESH_PAGE, fresh: false, down: false, late: false };
const arcadeName = (a) => (a.tag ? "@" + a.tag : a.name || "arcade " + short(a.node, 8));
const arcadeVersion = (a) => a.release || a.version || "older version";
const arcadeChains = (a) => (a.chains || []).filter((c) => chainChips(c).length);
// Coins of a panel, as small pictures: the first few and how many more.
function coinRow(chains, most = 7) {
  return h("span", { class: "mt-coins" }, ...chains.slice(0, most).map((c) => { const l = coinLogo(c.key, c.name, "span", "logo"); l.title = c.name; return l; }),
    chains.length > most ? h("span", {}, `+${chains.length - most}`) : null);
}
function chainLine(c, ...chips) {
  return h("div", { class: "line" }, coinLogo(c.key, c.name, "span", "logo"), h("span", { class: "cn" }, c.name), h("span", { class: "chips" }, ...chips));
}
function meshPanel(id, kids, off) {
  const on = MESHV.open === id;
  return h("button", { class: "mt" + (on ? " on" : "") + (off ? " heard" : ""), type: "button", "data-mesh": id, "aria-expanded": on ? "true" : "false" }, ...kids);
}
function meshDetail(...kids) {
  return h("div", { class: "arcade mt-detail" + (MESHV.fresh ? " fresh" : "") }, ...kids);
}
const closeMesh = () => h("button", { class: "small mt-close", type: "button", "data-mesh-close": "1" }, "Close");

// One arcade: its panel, and its details when open.
function arcadePanel(a) {
  const chains = arcadeChains(a), dot = !a.linked ? "off" : a.ping_ms > 150 ? "slow" : "";
  return meshPanel(a.node, [
    h("span", { class: "mt-name" }, h("i", { class: "mt-dot " + dot }), h("b", { translate: a.tag || a.name ? "no" : null }, arcadeName(a))),
    h("span", { class: "mt-sub" }, h("span", { translate: a.release || a.version ? "no" : null }, arcadeVersion(a)), " · ",
      h("span", {}, !a.linked ? "heard, not linked" : a.ping_ms == null ? "—" : `${a.ping_ms < 10 ? a.ping_ms.toFixed(1) : Math.round(a.ping_ms)} ms`)),
    coinRow(chains)], !a.linked);
}
// Browsers an arcade only counts (no proven @handle, or asked not to be listed): "N new users".
const newUsersOf = (node) => (MESHV.ov.new_users || []).filter((x) => x.node === node).reduce((n, x) => n + (Number(x.count) || 0), 0);
const newUsersText = (n) => `${num(n)} new user${n === 1 ? "" : "s"}`;
function arcadeDetail(a) {
  const chains = arcadeChains(a), fresh = newUsersOf(a.node);
  const browsers = (MESHV.ov.browsers || []).filter((b) => (b.via || []).includes(a.node));
  return meshDetail(
    h("div", { class: "top" },
      h("span", { class: "who", translate: a.tag || a.name ? "no" : null }, arcadeName(a)),
      h("span", { class: "pill" }, arcadeVersion(a)),
      h("span", { class: "pill " + (a.linked ? "ok" : "") }, a.linked ? `linked ${ago(a.since)}` : "heard, not linked"),
      pingPill(a), closeMesh()),
    h("div", { class: "meta" }, `node ${short(a.node, 16)}${a.addr ? " · " + a.addr : ""}`),
    machineLine(a.machine),
    browsers.length ? h("div", { class: "meta" }, h("span", {}, "Browsers linked to it:"), " ", h("span", { translate: "no" }, browsers.map(browserName).join(", "))) : null,
    fresh ? h("div", { class: "meta" }, `${newUsersText(fresh)} linked to it`) : null,
    chains.length ? h("div", { class: "lines" }, ...chains.map((c) => chainLine(c, ...chainChips(c))))
      : h("div", { class: "meta" }, "offers nothing to other arcades"));
}

// One browser: who uses it (its proven @handle: only those with one are listed; the rest are "new users", counted per
// arcade), and the arcades it links to.
const browserName = (b) => (b.tag ? "@" + b.tag : "browser " + String(b.id || "").slice(0, 8));
function browserVia(b) {
  const ov = MESHV.ov, me = ov.me || {};
  return (b.via || []).map((n) => {
    if (n === me.node) return me.tag ? "@" + me.tag : "this arcade";
    const a = (ov.arcades || []).find((x) => x.node === n);
    return a ? arcadeName(a) : "arcade " + short(n, 8);
  });
}
function browserPanel(b) {
  const via = browserVia(b);
  return meshPanel("b:" + b.id, [
    h("span", { class: "mt-name" }, h("i", { class: "mt-dot" }), h("b", { translate: "no" }, browserName(b))),
    h("span", { class: "mt-sub", translate: "no" }, b.app || "browser"),
    h("span", { class: "mt-sub" }, h("span", {}, "through"), " ", h("span", { translate: "no" }, via[0] + (via.length > 1 ? ` +${via.length - 1}` : "")))]);
}
function browserDetail(b) {
  return meshDetail(
    h("div", { class: "top" },
      h("span", { class: "who", translate: "no" }, browserName(b)),
      h("span", { class: "pill", translate: "no" }, b.app || "browser"),
      h("span", { class: "pill ok" }, `linked ${ago(b.since)}`), closeMesh()),
    h("div", { class: "meta" }, h("span", {}, "Today's id"), " ", h("code", { translate: "no" }, b.id)),
    h("div", { class: "meta" }, h("span", {}, "Linked through:"), " ", h("span", { translate: "no" }, browserVia(b).join(", "))),
    h("div", { class: "meta" }, "Its @handle is registered, as the arcade it links to checked."));
}

function meOwnCard(me) {
  return h("div", { class: "arcade mt-detail" },
    h("div", { class: "top" },
      h("span", { class: "who" }, me.tag ? "@" + me.tag : "This arcade"), h("span", { class: "pill ok" }, "this arcade"),
      me.version ? h("span", { class: "pill" }, me.version) : null),
    h("div", { class: "meta" }, `node ${short(me.node || "", 16)} · ${me.links ?? 0} link${me.links === 1 ? "" : "s"}`),
    (me.chains || []).length
      ? h("div", { class: "lines" }, ...me.chains.map((c) => chainLine(c,
          c.home ? chip("built in") : null,
          c.borrowed ? chip("syncing; borrowed meanwhile", "off") : chip(`block ${num(c.tip)}`),
          c.mode === "shared" ? chip("shared storage") : null,
          ...ixChips(c.indexes),
          ...(c.copies || []).map((k) => chip(`copy: ${k.fam} · block ${num(k.cp)}${k.bytes ? " · " + gb(k.bytes) : ""}`, "on")))))
      : h("div", { class: "meta" }, "No chains yet."));
}
const ixChips = (ix) => (ix || []).map((x) => chip(IX_NAMES[x] || x, "on"));
// The chain picked on the Home tab's mesh: what the arcades offering it answer for, each with how many of them do
// (not every arcade that keeps a chain keeps every index, or lends its blocks). Counted as mesh.overview's own
// mesh.chains is: an index from each arcade's "holds", lending from its "lends" or "blocks".
function pickedChips(key, arcades) {
  const with_ = arcades.map((a) => (a.chains || []).find((c) => c.key === key)).filter((c) => c && chainChips(c).length);
  const total = with_.length, ix = new Map();
  let lends = 0;
  for (const c of with_) {
    if (c.lends != null || c.blocks != null) lends++;
    for (const x of new Set(c.holds?.ix || [])) ix.set(x, (ix.get(x) || 0) + 1);
  }
  const tip = (n, what) => `${num(n)} of the ${num(total)} arcade${total === 1 ? "" : "s"} offering this chain ${what}`;
  const rows = [...ix].map(([x, n]) => [IX_NAMES[x] || x, n]).sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
  return [
    lends ? chip(`lends blocks · ${num(lends)}`, "", tip(lends, "lend its blocks")) : null,
    ...rows.map(([name, n]) => chip(`${name} · ${num(n)}`, "on", tip(n, `answer from ${name}`))),
  ].filter(Boolean);
}

// The panels that pass the search, the chain picked and the sort.
function meshList(ov) {
  const q = MESHV.q.trim().toLowerCase().replace(/^@/, ""), has = (...t) => !q || t.some((s) => String(s || "").toLowerCase().includes(q));
  if (MESHV.tab === "browsers") return (ov.browsers || []).filter((b) => has(browserName(b), b.id, b.app, ...browserVia(b)));
  const l = (ov.arcades || []).filter((a) => has(a.tag, a.name, a.node, a.release, a.version) && (!MESHV.chain || arcadeChains(a).some((c) => c.key === MESHV.chain)));
  // (Linked ones first, as the arcade gives them; those with the most chains is its own order.)
  if (MESHV.sort === "ping") l.sort((x, y) => (x.ping_ms ?? 1e9) - (y.ping_ms ?? 1e9));
  if (MESHV.sort === "name") l.sort((x, y) => (y.tag || y.name ? 1 : 0) - (x.tag || x.name ? 1 : 0) || arcadeName(x).localeCompare(arcadeName(y)));
  return l;
}

function drawMesh(ov) {
  // Not while a panel is being pressed or text in it is selected: the page under the pointer would change.
  const sel = document.getSelection();
  if (MESHV.down || (sel && !sel.isCollapsed && $("h-mesh").contains(sel.anchorNode))) { MESHV.ov = ov; MESHV.late = true; return; }
  MESHV.ov = ov; MESHV.late = false;
  const held = document.activeElement && document.activeElement.closest("#h-mesh [data-mesh], #h-mesh [data-chain], #h-mesh [data-mesh-me]");
  const me = ov.me || {}, arcades = ov.arcades || [], browsers = ov.browsers || [], mesh = ov.mesh || {};
  const fresh = (ov.new_users || []).filter((x) => Number(x.count) > 0), freshAll = fresh.reduce((n, x) => n + Number(x.count), 0);
  const linked = arcades.filter((a) => a.linked).length;
  const kept = (mesh.chains || []).map((c) => ({ ...c, n: arcades.filter((a) => arcadeChains(a).some((x) => x.key === c.key)).length })).filter((c) => c.n).sort((a, b) => b.n - a.n);
  const box = (k, v, sub) => h("div", { class: "mt-box" }, h("span", { class: "k" }, k), h("b", {}, v), sub ? h("span", { class: "mt-sub" }, sub) : null);
  $("h-top").replaceChildren(
    h("button", { class: "mt-box me", type: "button", "data-mesh-me": "1", "aria-expanded": MESHV.me ? "true" : "false" },
      h("span", { class: "k" }, me.tag ? h("span", {}, "This arcade") : "Your arcade", me.version ? h("span", { translate: "no" }, " · " + me.version) : null),
      h("b", { translate: me.tag ? "no" : null }, me.tag ? "@" + me.tag : "This arcade"), coinRow(me.chains || [], 9)),
    box("Arcades", num(arcades.length), `${linked} linked`),
    box("Browsers", num(browsers.length + freshAll), freshAll ? newUsersText(freshAll) : null),
    box("Chains", num(kept.length), null));
  $("h-me").replaceChildren(...(MESHV.me ? [meOwnCard(me)] : []));
  document.querySelectorAll("#h-tabs button").forEach((b) => {
    const t = b.dataset.meshTab;
    b.classList.toggle("on", t === MESHV.tab); b.setAttribute("aria-pressed", t === MESHV.tab ? "true" : "false");
    b.querySelector("i").textContent = num(t === "browsers" ? browsers.length + freshAll : arcades.length);
  });
  const onArcades = MESHV.tab === "arcades";
  $("h-sort").hidden = !onArcades;
  // The chains on the mesh, most kept first; the one picked says what it can be read for.
  if (MESHV.chain && !kept.some((c) => c.key === MESHV.chain)) MESHV.chain = "";
  $("h-chains").hidden = !onArcades || !kept.length;
  $("h-chains").replaceChildren(
    h("button", { class: "chip-btn" + (MESHV.chain ? "" : " on"), type: "button", "data-chain": "" }, "All"),
    ...kept.map((c) => h("button", { class: "chip-btn mt-chain" + (MESHV.chain === c.key ? " on" : ""), type: "button", "data-chain": c.key }, coinLogo(c.key, c.name, "span", "logo"), h("span", {}, c.name), h("span", {}, num(c.n)))));
  const picked = kept.find((c) => c.key === MESHV.chain);
  $("h-picked").hidden = !onArcades || !picked;
  $("h-picked").replaceChildren(...(picked ? pickedChips(picked.key, arcades) : []));
  const list = meshList(ov), id = (x) => (onArcades ? x.node : "b:" + x.id);
  const show = list.slice(0, MESHV.shown);
  $("h-arcades").replaceChildren(...show.flatMap((x) => {
    const p = onArcades ? arcadePanel(x) : browserPanel(x);
    return MESHV.open === id(x) ? [p, onArcades ? arcadeDetail(x) : browserDetail(x)] : [p];
  }));
  // Browsers only counted: a line per arcade, not a row each.
  const arcadeLabel = (n) => { if (n === me.node) return me.tag ? "@" + me.tag : "this arcade"; const a = arcades.find((x) => x.node === n); return a ? arcadeName(a) : "arcade " + short(n, 8); };
  const freshShown = !onArcades && !MESHV.q && fresh.length > 0;
  $("h-anon").hidden = !freshShown;
  $("h-anon").replaceChildren(...(freshShown ? fresh.map((x) => h("span", { class: "mt-anon" }, newUsersText(Number(x.count)), " ", h("span", {}, "through"), " ", h("span", { translate: "no" }, arcadeLabel(x.node)))) : []));
  $("h-none").hidden = list.length > 0 || freshShown;
  $("h-none").textContent = MESHV.q || MESHV.chain ? "Nothing matches." : onArcades ? "No other arcades yet." : "No browsers yet. They show here as the arcades they link to run a version that tells the mesh about them.";
  $("h-more").hidden = list.length <= show.length;
  $("h-more").textContent = `Show more (${num(list.length - show.length)} left)`;
  MESHV.fresh = false;
  if (held && !held.isConnected) {
    const d = held.dataset, same = [...$("h-mesh").querySelectorAll("[data-mesh], [data-chain], [data-mesh-me]")].find((b) => b.dataset.mesh === d.mesh && b.dataset.chain === d.chain && b.dataset.meshMe === d.meshMe);
    if (same) same.focus({ preventScroll: true });
  }
}
{
  const box = $("h-mesh"), again = () => { if (MESHV.ov) drawMesh(MESHV.ov); };
  box.addEventListener("pointerdown", () => { MESHV.down = true; });
  // (After the click that a release makes.)
  for (const e of ["pointerup", "pointercancel"]) window.addEventListener(e, () => setTimeout(() => { MESHV.down = false; if (MESHV.late) again(); }, 0));
  box.addEventListener("click", (e) => {
    const b = e.target.closest("button");
    if (!b) return;
    const d = b.dataset;
    MESHV.down = false;
    if (d.meshMe) MESHV.me = !MESHV.me;
    else if (d.meshTab) Object.assign(MESHV, { tab: d.meshTab, open: null, shown: MESH_PAGE });
    else if (d.chain !== undefined) Object.assign(MESHV, { chain: d.chain, shown: MESH_PAGE });
    else if (d.mesh) { MESHV.open = MESHV.open === d.mesh ? null : d.mesh; MESHV.fresh = true; }
    else if (d.meshClose) MESHV.open = null;
    else if (b.id === "h-more") MESHV.shown += MESH_PAGE * 2;
    else return;
    again();
  });
  $("h-find").addEventListener("input", (e) => { MESHV.q = e.target.value; MESHV.shown = MESH_PAGE; again(); });
  $("h-sort").addEventListener("change", (e) => { MESHV.sort = e.target.value; again(); });
}

// The accounts table (Wallet → Accounts, and Options); redrawn only when the list changes.
// Options → Your arcade account → Back up: the account in use's 12 words, behind a box to click, with Copy and Close.
// The words are asked of the arcade (wallet.phrase, local only) only when the box is clicked, kept nowhere but on the
// screen, and cleared on Close or when another tab opens.
function closeBackup() {
  const p = $("o-backup");
  if (!p) return;
  p.replaceChildren();
  p.hidden = true;
}
function openBackup() {
  const p = $("o-backup");
  if (!p) return;
  const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text !== undefined) e.textContent = text; return e; };
  const close = el("button", "", "Close");
  close.addEventListener("click", closeBackup);
  const warn = el("p", "warn", "");
  warn.append(el("b", "", "Your 12 words are your whole account. "), "Anyone who sees them can take every coin and your @handle, on every chain. Write them down on paper, in order, and keep it somewhere safe. Never type them into a website or send them to anyone: no one from Arcade will ever ask for them. Make sure nobody can see your screen.");
  const box = el("button", "o-bk-cover", "Click to reveal your 12 words");
  const words = el("div", "o-bk-words");
  words.hidden = true;
  const note = el("p", "opt", "");
  const msgP = el("p", "msg", "");
  const copy = el("button", "", "Copy");
  copy.hidden = true;
  let phrase = "";
  box.addEventListener("click", async () => {
    box.disabled = true;
    try {
      const r = await api("wallet.phrase");
      phrase = String(r.phrase || "").trim();
      const list = phrase.split(/\s+/).filter(Boolean);
      words.replaceChildren(...list.map((w, i) => { const c = el("span", "o-bk-word"); c.append(el("i", "", String(i + 1)), w); return c; }));
      words.hidden = false; box.hidden = true; copy.hidden = false;
      if (r.paths_note) note.textContent = r.paths_note;
    } catch (e) { box.disabled = false; msg(msgP, e.message, "bad"); }
  });
  copy.addEventListener("click", () => { if (phrase) copyText(phrase, copy); });
  const row = el("div", "row");
  row.append(copy, close);
  p.replaceChildren(el("div", "k", "Back up this account"), warn, box, words, note, row, msgP);
  p.hidden = false;
  p.scrollIntoView({ block: "nearest" });
}
// Leaving Options clears the words from the screen.
document.addEventListener("click", (e) => { const b = e.target.closest && e.target.closest("nav button[data-tab]"); if (b && b.dataset.tab !== "options") closeBackup(); });

async function drawAccounts(tb = $("w-accs"), m = $("w-msg"), force = true) {
  const accs = await api("account.list").catch(() => []);
  const sig = JSON.stringify(accs);
  if (!force && tb.dataset.sig === sig) return;
  tb.dataset.sig = sig;
  tb.replaceChildren(...accs.map((a) => {
    const tr = document.createElement("tr");
    const name = (a.tag ? "@" + a.tag : (a.own ? "This arcade's wallet" : "Another account")) + (a.active ? " (in use)" : "");
    for (const t of [name, a.address || (a.own ? "this PC" : ""), a.own ? "" : (a.from || "")]) {
      const td = document.createElement("td"); td.textContent = t; tr.append(td);
    }
    const td = document.createElement("td");
    // Options, the account in use: Back up shows its 12 words, in the desktop app only (wallet.phrase is a local
    // command: the web API never answers it, so a browser or another computer can't ask for them).
    if (a.active && tb.id === "o-accs" && !IN_BROWSER) {
      const k = document.createElement("button"); k.textContent = "Back up"; k.className = "o-bk-btn";
      k.title = "See this account's 12 words, to write them down";
      k.addEventListener("click", () => openBackup());
      td.append(k);
    }
    if (!a.active) {
      const u = document.createElement("button"); u.textContent = "Use";
      u.addEventListener("click", async () => {
        try { await api("account.switch", { id: a.id }); W.opDone = false; W.ptDone = false; msg(m, `Now using ${name.replace(" (in use)", "")}.`, "ok"); refresh(); }
        catch (e) { msg(m, e.message, "bad"); }
      });
      td.append(u);
    }
    if (!a.own) {
      const b = document.createElement("button"); b.textContent = "Sign out";
      b.addEventListener("click", async () => {
        if (b.dataset.sure !== "1") { b.dataset.sure = "1"; b.textContent = "Sign out: sure?"; return; }
        try { await api("account.signout", { id: a.id }); msg(m, `Signed out; its words, keys and messages are gone from this arcade.`, "ok"); refresh(); }
        catch (e) { msg(m, e.message, "bad"); }
      });
      td.append(b);
    }
    tr.append(td); return tr;
  }));
}

async function drawLinks(ch) {
  if (!$("w-ltag").value) {
    const home = await api("wallet.keys", { chain: HOME.key }).catch(() => []);
    const t = home.find((k) => k.tag);
    if (t) $("w-ltag").value = t.tag;
  }
  const links = await api("wallet.links", { chain: ch.key }).catch(() => []);
  $("w-links").replaceChildren(...(links.length ? links : [null]).map((l) => {
    const tr = document.createElement("tr");
    if (!l) { const td = document.createElement("td"); td.colSpan = 4; td.className = "note"; td.textContent = "None on this chain yet."; tr.append(td); return tr; }
    for (const [text, cls] of [[l.address], ["@" + l.tag], [balKnown(l) ? coins(l.balance) : balNotKnown(l, ch.name), "num"]]) {
      const td = document.createElement("td"); td.append(text); if (cls) td.className = cls; tr.append(td);
    }
    const td = document.createElement("td"); const b = document.createElement("button"); b.textContent = "Remove";
    b.addEventListener("click", async () => {
      try { await api("wallet.unlink", { chain: ch.key, address: l.address, tag: l.tag }); msg($("w-msg"), `Removed ${l.address}; other arcades are told too.`, "ok"); refreshWallet(); }
      catch (e) { msg($("w-msg"), e.message, "bad"); }
    });
    td.append(b); tr.append(td); return tr;
  }));
}

// The Wallet tab, as Dogecoin Arcade's: one card for the wallet picked (this arcade's own
// addresses, then imported wallets, then "+ Import a wallet"), Send and Receive, and the
// wallet's Activity, Tokens and NFTs underneath.
const usd = (c) => "$" + (c / 100).toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 });
const isDD = (k) => k === "dgb" || k === "dgbtest";
const W = { chain: null, sel: null, list: [], pickSig: "", tab: "activity", view: null, viewKey: "", viewAt: 0, dd: null, ddAt: 0, insN: 60 };
const cur = () => W.list.find((w) => w.id === W.sel) || W.list[0];
const shortAddr = (a) => (a && a.length > 20 ? a.slice(0, 10) + "…" + a.slice(-6) : a || "");
// Base units ("1234500", 3 decimals) as "1,234.5".
function units(s, dec) {
  s = String(s || "0").replace(/^0+(?=\d)/, "");
  // Not a number (an answer from the mesh can say anything): shown as unknown, never thrown (BigInt would, and the
  // whole pane failed to draw).
  if (!/^\d+$/.test(s)) return "?";
  dec = Number(dec);
  dec = Number.isInteger(dec) && dec > 0 && dec <= 40 ? dec : 0;
  if (!dec) return BigInt(s).toLocaleString();
  const p = s.padStart(dec + 1, "0");
  const whole = BigInt(p.slice(0, -dec)).toLocaleString(), frac = p.slice(-dec).replace(/0+$/, "");
  return frac ? `${whole}.${frac}` : whole;
}
// A dune's symbol, as decoration only (docs/DUNES.md): one character its etcher chose, the same for as many dunes as
// like ("$" is anyone's). An amount is always said with the dune's name. Shown only when it is one plain visible
// sign: not a control or format character (U+202E turns the text after it around), not a digit or other number
// character (it would read as part of the amount), not a space or a combining mark.
function duneSym(s) {
  const c = typeof s === "string" ? [...s] : [];
  return c.length === 1 && !/[\p{C}\p{Z}\p{M}\p{N}]/u.test(c[0]) ? c[0] : "";
}
// A dune row an answer gave (this arcade's index, or the mesh's): an id, and an amount that is a number.
const duneOk = (d) => !!d && typeof d.id === "string" && /^\d+$/.test(String(d.amount));
// The sign in a dune's round icon: its symbol when plain, else its name's first letter.
const duneIcon = (d) => duneSym(d.symbol) || String(d.spaced_name || "?")[0];
// The Explorer tab at a page; with `chain`, on that chain (the Inscribe tab's View on explorer). Its Back returns to
// the tab it was opened from (the Wallet's inscriptions, say), scrolled where it was.
function openExplorer(page, id, chain) {
  const b = document.querySelector('nav button[data-tab="explorer"]');
  if (!b || !window.arcadeExplorer) return;
  const tab = document.querySelector("nav button[data-tab].on")?.dataset.tab;
  // (From the browser layout's wallet panel with the Explorer already beside it: Back is to the Explorer's own page.)
  const beside = tab === "wallet" && document.documentElement.classList.contains("rs") && document.documentElement.dataset.rsUse === "explorer";
  const from = tab && tab !== "explorer" && !beside ? { tab, y: scroller(tab).scrollTop } : null;
  b.click();
  if (window.arcadeExplorer.open) window.arcadeExplorer.open(chain || null, page, id, from);
  else window.arcadeExplorer.go(page, id);
}

async function refreshWallet() {
  const ch = picked();
  $("w-none").hidden = state.wallet; $("w-main").hidden = !state.wallet;
  if (W.tab === "functions") {
    drawAccounts(); drawLinks(ch);
    // Once per window (again after a switch): the path scheme looked at again, and coins at the other paths looked for.
    if (!W.opDone) { W.opDone = true; drawPathScheme(); drawOtherPaths(); }
  }
  if (!state.wallet) return;
  if (!W.ptDone) { W.ptDone = true; drawPathsBadge(); }
  if (W.chain !== ch.key) {
    Object.assign(W, { chain: ch.key, sel: null, view: null, viewKey: "", dd: null, ddAt: 0 });
    for (const p of ["w-send-panel", "w-recv-panel", "w-imp-panel"]) $(p).hidden = true;
    $("w-confirm").hidden = true; msg($("w-send-msg"), "");
  }
  const [keys, imps, st] = await Promise.all([api("wallet.keys", { chain: ch.key }), api("wallet.imports").catch(() => []), api("chains.status", { key: ch.key }).catch(() => null)]);
  state.keys = keys;
  // The chain's status, for its trust dot (drawCard runs again without asking for it).
  W.st = st; W.stKey = ch.key;
  W.list = [
    ...keys.map((k) => {
      // Address types (SegWit chains): the one picked (remembered per chain) is the address shown, received at and sent from.
      const kinds = k.kinds || [], ak = kinds.find((x) => x.id === k.kind) || kinds[0];
      return { id: "own:" + k.index, own: true, index: k.index, address: ak ? ak.address : k.address, legacy: ak ? ak.legacy : k.legacy, tag: k.tag,
        balance: k.balance, pending: k.pending || 0, kinds, akind: ak || null,
        confirmed: k.confirmed, free: k.free, pendingCoins: k.pending_coins || 0, waiting: k.waiting || [], dropped: k.dropped || [],
        // Not known (common.js balNotKnown): why, what to do, and what this arcade's own copy last read.
        known: k.known, unknown_why: k.unknown_why, unknown_code: k.unknown_code, last_known: k.last_known, as_of: k.as_of, behind_by: k.behind_by,
        label: k.tag ? "@" + k.tag : k.index ? `This arcade's wallet · address ${k.index}` : "This arcade's wallet" };
    }),
    ...imps.filter((w) => w.chain === ch.key).map((w) => ({ id: "imp:" + w.address, own: false, address: w.address, balance: w.balance, name: w.name,
      known: w.known, unknown_why: w.unknown_why, unknown_code: w.unknown_code,
      kind: w.kind, addr_kind: w.addr_kind, spendable: w.spendable_here !== false, kinds: [],
      label: `${w.name || "Imported"} · ${shortAddr(w.address)}` })),
  ];
  if (!W.list.some((w) => w.id === W.sel)) W.sel = W.list[0] && W.list[0].id;
  // The picker is rebuilt only when its wallets change, so an open list isn't closed under you.
  const sig = JSON.stringify(W.list.map((w) => [w.id, w.label]));
  if (sig !== W.pickSig) {
    W.pickSig = sig;
    const own = W.list.filter((w) => w.own), imp = W.list.filter((w) => !w.own);
    $("w-pick").replaceChildren(
      ...own.map((w) => h("option", { value: w.id }, w.label)),
      imp.length ? h("optgroup", { label: "Imported" }, ...imp.map((w) => h("option", { value: w.id }, w.label))) : null,
      h("option", { value: "+import" }, "+ Import a wallet…"));
  }
  $("w-pick").value = W.sel;
  // DigiDollar: this arcade's DigiByte key (address 0) only.
  if (isDD(ch.key) && Date.now() - W.ddAt > 20000) {
    W.ddAt = Date.now();
    W.dd = await api("dd.wallet", { chain: ch.key }).catch((e) => ({ error: e.message }));
  }
  drawCard(ch);
  const w = cur();
  const key = `${ch.key}|${w && w.address}`;
  // Waiting transactions changed: Activity shows them now, and one that left the pool (into a
  // block, or dropped) has its block row read again.
  const wsig = key + JSON.stringify((w && w.waiting) || []) + JSON.stringify((w && w.dropped) || []);
  if (wsig !== W.waitSig) {
    const left = W.waitSig && W.waitSig.startsWith(key + "[") && (W.waitList || []).some((t) => !((w && w.waiting) || []).some((x) => x.txid === t.txid));
    W.waitSig = wsig; W.waitList = (w && w.waiting) || [];
    if (left) W.viewAt = 0; else if (key === W.viewKey) drawPane(ch);
  }
  if (w && (key !== W.viewKey || Date.now() - W.viewAt > 30000)) {
    if (key !== W.viewKey) { W.view = null; W.insN = 60; drawPane(ch); }
    W.viewKey = key; W.viewAt = Date.now();
    const links = window.arcadeExplorer?.links ? await window.arcadeExplorer.links() : {};
    const addrs = [w.address, ...(w.own ? w.kinds.filter((k) => k.address !== w.address).map((k) => k.address) : [])];
    // Block maps (4200000.dogemap and the like) the wallet's addresses hold: read beside the address (explorer.maps_held,
    // the maps index), and never waited for: the rest of the wallet shows first. Their claims look like names, so the NFTs and Other lists leave them out, and DNS names lists names only.
    const mapsOf = Promise.all(addrs.map((a) => api("explorer.maps_held", { chain: ch.key, address: a, n: 500 }).catch((e) => ({ error: e.message }))));
    const [view, ...others] = await Promise.all(addrs
      .map((a) => api("explorer.address", { chain: ch.key, address: a, ...links, split: true, ins_limit: W.insN }).catch((e) => ({ error: e.message }))));
    if (view && !view.error) {
      // Until they're read: the maps shown before (the same wallet's), or a note.
      const was = W.view;
      if (was && was.maps) { view.maps = was.maps; view.maps_total = was.maps_total; view.maps_filling = was.maps_filling; } else view.maps_wait = true;
      mapsOf.then((got) => {
        const ok = got.filter((m) => m && !m.error);
        // Onto the view shown now too: an answer slower than the next look (30 s) is still this wallet's.
        for (const v of new Set([view, W.viewKey === key && W.view ? W.view : view])) {
          v.maps_wait = false;
          v.maps = ok.length ? ok.flatMap((m) => m.items || []) : null;
          v.maps_total = ok.reduce((t, m) => t + (m.total || 0), 0);
          v.maps_filling = ok.some((m) => m.complete === false);
          v.maps_error = ok.length ? "" : (got.find((m) => m && m.error) || {}).error || "";
        }
        if (W.view && W.viewKey === key && W.tab === "maps") drawPane(ch);
      });
    }
    // Activity and NFTs of every address type of this wallet, in one list (tokens: the address shown).
    for (const o of others) {
      if (!o || o.error) continue;
      if (o.history) view.history = (view.history || []).concat(o.history);
      if (o.inscriptions) {
        const seen = new Set((view.inscriptions || []).map((i) => i.id));
        view.inscriptions = (view.inscriptions || []).concat(o.inscriptions.filter((i) => !seen.has(i.id)).map((i) => ({ ...i, other: true })));
        view.inscription_count = (view.inscription_count || 0) + (o.inscription_count || 0);
      }
      if (o.other_inscriptions) {
        const seen = new Set((view.other_inscriptions || []).map((i) => i.id));
        view.other_inscriptions = (view.other_inscriptions || []).concat(o.other_inscriptions.filter((i) => !seen.has(i.id)).map((i) => ({ ...i, other: true })));
        view.other_count = (view.other_count || 0) + (o.other_count || 0);
      }
      if (o.names) {
        const seen = new Set((view.names || []).map((i) => i.id));
        view.names = (view.names || []).concat(o.names.filter((i) => !seen.has(i.id)));
      }
      if (o.arcade_items) {
        const seen = new Set((view.arcade_items || []).map((i) => i.id));
        view.arcade_items = (view.arcade_items || []).concat(o.arcade_items.filter((i) => !seen.has(i.id)));
      }
      if (o.ledger_inscriptions) {
        const seen = new Set((view.ledger_inscriptions || []).map((i) => i.txid));
        view.ledger_inscriptions = (view.ledger_inscriptions || []).concat(o.ledger_inscriptions.filter((i) => !seen.has(i.txid)));
        view.ledger_inscription_count = (view.ledger_inscription_count || 0) + (o.ledger_inscription_count || 0);
      }
    }
    if (view && view.history && others.length) view.history.sort((a, b) => (b.height || 1e12) - (a.height || 1e12));
    // (Another wallet or chain picked meanwhile: its own view is on its way.)
    if (W.viewKey === key) { W.view = view; drawPane(ch); drawCard(ch); }
  }
  drawTokenSends(ch);
}

// PRC-20 / DRC-20 sends under way (tokensend.rs): each one's note, then its send.
async function drawTokenSends(ch) {
  const jobs = (await api("token20.sends").catch(() => [])).filter((j) => j.chain === ch.key && (j.step !== "done" || Date.now() / 1000 - j.at < 3600));
  const says = { noted: "transfer note inscribed; sending once a block holds it", sent: "sent; waiting for a block", done: "done" };
  // Dune sends (dunes.sends, docs/DUNES.md): pending, and confirmed in the last hour.
  const dsends = ch.key === "doge" ? (await api("dunes.sends", { chain: ch.key }).catch(() => [])).filter((s) => s.state !== "confirmed" || Date.now() / 1000 - s.at < 3600) : [];
  $("w-tsends").replaceChildren(...jobs.map((j) => h("div", { class: "wl-row" }, h("span", { class: "ic" }, (j.tick || "?")[0].toUpperCase()),
    h("div", { class: "mid" }, h("div", {}, `${j.amount} ${j.tick} to ${shortAddr(j.to)}`), h("div", { class: "s" }, says[j.step] || j.step, j.last ? ` · ${j.last}` : "")),
    h("span", { class: "amt" }, j.step === "done" ? "✓" : "…"))),
    ...dsends.map((s) => h("div", { class: "wl-row" }, h("span", { class: "ic" }, duneIcon(s)),
      h("div", { class: "mid" }, h("div", {}, `${s.total} ${s.spaced_name || s.dune} to ${(s.recipients || []).map((r) => shortAddr(r.to)).join(", ")}`),
        h("div", { class: "s" }, s.state === "confirmed" ? `confirmed in block ${num(s.height)}` : s.state === "pending" ? "sent; waiting for a block" : "not seen in the pool or a block")),
      h("span", { class: "amt" }, s.state === "confirmed" ? "✓" : "…"))));
  $("w-tsends").hidden = !jobs.length && !dsends.length;
}

function drawCard(ch) {
  const w = cur(); if (!w) return;
  const tk = TICKERS[ch.key] || ch.name;
  $("w-logo").replaceChildren(coinLogo(ch.key, ch.name, "span", "wl-logo"));
  $("w-who").textContent = w.own ? (w.tag ? "@" + w.tag : "This arcade's wallet") : `${w.name || "Imported wallet"} · imported ${w.kind === "phrase" ? "from words" : "key"}`;
  // Not known: "not known" in grey with why and what to do, never a 0 or a dash read as one.
  const unknown = !balKnown(w);
  if (unknown) $("w-bal").replaceChildren(balNotKnown(w, ch.name));
  else $("w-bal").textContent = coinNum(w.balance);
  $("w-unit").textContent = unknown ? "" : tk;
  // A borrowed chain: its trust colour beside the balance (red adds its note below), from the
  // status refreshWallet loaded. Kept here: a plain green dot; borrowed: its colour and count.
  const st = W.stKey === ch.key ? W.st : null;
  $("w-trust").replaceChildren();
  if (st && !st.borrowed && (st.installed || st.home)) $("w-trust").replaceChildren(trustDot("green", `${ch.name} is kept on this arcade: every block is checked here.`, null, true));
  else if (st && st.borrowed && st.trust) $("w-trust").replaceChildren(trustDot(st.trust, st.trust_note, st.trust_hosts));
  const ddOn = w.own && w.index === 0 && isDD(ch.key) && W.dd && !W.dd.error && !W.dd.note;
  const sub = [];
  if (st && st.borrowed && st.trust === "red" && st.trust_note) sub.push(st.trust_note);
  if (unknown) {
    sub.push(balWhy(w, ch.name));
    if (w.last_known && w.last_known.balance != null) sub.push(`last read ${coinNum(w.last_known.balance)} ${tk} at block ${num(w.last_known.as_of)}`);
  } else if (w.behind_by > 2) sub.push(`as of block ${num(w.as_of)} (${num(w.behind_by)} behind the network)`);
  // The balance follows the mempool (wallet.keys): the blocks' figure beside it when they differ.
  if (w.confirmed != null && w.confirmed !== w.balance) sub.push(`${coinNum(w.confirmed)} ${tk} confirmed`);
  if (w.pending > 0) sub.push(`${coinNum(w.pending)} ${tk} of it arriving (in the mempool)`);
  if (w.own && w.free === 0 && w.pendingCoins > 0)
    sub.push(`every confirmed coin is spent by a waiting transaction: waiting for ${w.pendingCoins} coin${w.pendingCoins === 1 ? "" : "s"} to confirm before you can post`);
  if (ddOn) sub.push(`${usd(W.dd.cents)} DigiDollar`);
  else if (w.own && w.index === 0 && isDD(ch.key) && W.dd && W.dd.note) sub.push("DigiDollar: balance not readable yet");
  if (!w.own && !w.spendable) sub.push("This key can't send from here (an uncompressed key's SegWit address).");
  // Address types: the balance counts them all; say what the type picked holds when that's different.
  const ak = w.own && w.kinds.length > 1 ? w.akind : null;
  if (ak && ak.balance != null && w.balance != null && ak.balance !== w.balance) sub.push(`${ak.label}: ${coinNum(ak.balance)} ${tk} of it`);
  $("w-sub").textContent = sub.join(" · ");
  $("w-kind-row").hidden = !ak;
  if (ak) {
    const ksig = JSON.stringify(w.kinds.map((k) => [k.id, k.label, k.balance]));
    if (ksig !== W.kindSig) {
      W.kindSig = ksig;
      $("w-kind").replaceChildren(...w.kinds.map((k) => h("option", { value: k.id }, k.balance ? `${k.label} · ${coinNum(k.balance)}` : k.label)));
    }
    $("w-kind").value = ak.id;
  }
  // Send says which address type it spends from; the other types' coins only when asked.
  const others = ak ? w.kinds.filter((k) => k.id !== ak.id && k.balance > 0) : [];
  $("w-from").hidden = !ak;
  if (ak) $("w-from").textContent = `Sends from your ${ak.label} address ${shortAddr(ak.address)} (${ak.balance == null ? "not known" : coinNum(ak.balance) + " " + tk}); change comes back to it.`;
  $("w-allkinds-row").hidden = !others.length;
  if (!others.length) $("w-allkinds").checked = false;
  // Coin control's list of coins follows the wallet, address type and chain picked (coinctl.js).
  if (typeof ccRefresh === "function") ccRefresh();
  $("w-addr").textContent = w.address;
  $("w-forget").hidden = w.own;
  $("w-btn-send").disabled = !w.own && !w.spendable;
  // The Send panel's assets: the chain's coin, DigiDollar on DigiByte, and the wallet's tokens: arcade tokens on the
  // home chain or the ARCADE chain (any of this arcade's addresses holding them), PRC-20 / DRC-20 / DGB-20 / WJK-20 /
  // SHC-20 from its address 0. (LTC-20 needs a Taproot transfer inscription, not written here yet: not offered.)
  const assets = [[ch.key, tk]].concat(ddOn ? [["dd", "DigiDollar ($)"]] : []);
  const v = W.viewKey === `${ch.key}|${w.address}` ? W.view : null;
  if (v && w.own) {
    if (ledgerChain(ch.key)) for (const t of v.ledger_tokens || []) if (Number(t.units) > 0) assets.push([`lt:${t.propertyid}`, `${t.name || "Arcade token #" + t.propertyid} (arcade token)`]);
    if (T20_NAMES[ch.key]) for (const t of v.tokens || []) if (t.overall !== "0") assets.push([`t20:${t.tick}`, `${t.tick} (${T20_NAMES[ch.key]})`]);
    // Dunes (Dogecoin, docs/DUNES.md): from address 0, by dunes.send.
    if (w.index === 0) for (const d of (v.dunes || []).filter(duneOk)) if (d.amount !== "0") assets.push([`dune:${d.id}`, `${d.spaced_name || d.id} (Dunes)`]);
  }
  // An arcade inscription (a game item) picked with its Send button (pickLins): sent on its own.
  if (W.linsPick && W.linsPick.chain === ch.key && v && w.own) assets.push([`li:${W.linsPick.txid}`, `Arcade inscription #${num(W.linsPick.n)}`]);
  // An inscription picked with its Send button (pickOrd): sent on its own.
  if (W.ordPick && W.ordPick.chain === ch.key && v && w.own) assets.push([`ord:${W.ordPick.id}`, W.ordPick.label || `Inscription #${num(W.ordPick.n)}`]);
  W.tokens = v || {};
  const was = $("w-asset").value;
  const asig = JSON.stringify(assets);
  if (asig !== W.assetSig) {
    W.assetSig = asig;
    $("w-asset").replaceChildren(...assets.map(([v, t]) => h("option", { value: v }, t)));
    if (assets.some((a) => a[0] === was)) $("w-asset").value = was;
  }
  $("w-asset").hidden = assets.length < 2;
  assetChanged();
  // Receive: the address, and on DigiByte the DigiDollar one and the older D... form.
  const rows = [[ak ? `${tk} address · ${ak.label} (${ak.path})` : `${tk} address`, w.address]];
  // The DigiDollar address is this arcade's first DigiByte key's, and comes from the key alone: shown on every wallet
  // of this arcade's own, whether or not the coins could be read (issue #88).
  const ddAddr = w.own && isDD(ch.key) && W.dd && W.dd.address;
  if (ddAddr) rows.push([w.index === 0 ? "DigiDollar address" : "DigiDollar address · this arcade's first DigiByte wallet", ddAddr]);
  const recvRow = ([l, a]) => h("div", { class: "wl-recv" }, h("span", { class: "lbl" }, l),
      h("div", {}, h("code", {}, a), " ", h("button", { class: "small", onclick: (e) => copyText(a, e.target) }, "Copy")), qrImg(a));
  // The other form of the same key: SegWit (dgb1.../dgbt1...) when the address shown is the older one, or the older one
  // (D... on mainnet) when it is SegWit. Said under the coin's own address, not under DigiDollar's (issue #88).
  const legacyIsSegwit = /^[a-z]+1/.test(w.legacy || "");
  const mainD = ch.key === "dgb";
  $("w-recv-list").replaceChildren(...[recvRow(rows[0]),
    // DigiByte's Legacy address is the D... form, the very same string as on Dogecoin (same key, same version byte).
    /^D/.test(w.address || "") && mainD ? h("p", { class: "note warn" }, "This address is the same on Dogecoin and DigiByte. Check the chain before sending.") : null,
    w.legacy ? h("p", { class: "note" }, legacyIsSegwit
      ? `Coins sent to ${w.legacy} (the SegWit form of the same key) are counted too.`
      : `Coins sent to ${w.legacy} (the older form of the same key) are counted too.${mainD ? " Give people the dgb1... address: D... addresses look the same on Dogecoin." : ""}`) : null,
    ...rows.slice(1).map(recvRow),
    ddAddr && W.dd.note ? h("p", { class: "note warn" }, `DigiDollar can be received at this address, but its balance can't be shown yet: ${W.dd.note}.`) : null,
    ddOn && !W.dd.whole ? h("p", { class: "note" }, "DigiByte is borrowed here, so DigiDollar coins received before this arcade began following it aren't seen. Installing DigiByte finds them all.") : null].filter(Boolean));
  // Faucets for this coin (other arcades offering it), under the address; paid to the address shown here.
  W.recvAddr = w.own ? w.address : null; W.recvCoin = ch.name; W.recvChain = ch.key; refreshFaucets();
}

/* Receive's QR code: the address alone (what every wallet's scanner reads), drawn here as a picture (qrcode.js, MIT,
 * loaded the first time it's needed), dark on white in every theme and colour scheme so a phone can read it. Kept per
 * address: the panel is drawn again on every wallet refresh. */
let qrLib = null;
const QR_CACHE = new Map();
function loadQr() {
  return qrLib || (qrLib = new Promise((ok, no) => { const s = document.createElement("script"); s.src = "qrcode.js"; s.onload = () => (window.qrcode ? ok(window.qrcode) : no(new Error("no QR maker"))); s.onerror = () => { qrLib = null; no(new Error("the QR maker didn't load")); }; document.head.append(s); }));
}
function qrImg(text) {
  if (!text) return null;
  const img = h("img", { class: "wl-qr", alt: "QR code of the address", title: text });
  const put = (url) => { img.src = url; };
  if (QR_CACHE.has(text)) put(QR_CACHE.get(text));
  else loadQr().then((make) => {
    const q = make(0, "M"); q.addData(text); q.make();
    const url = q.createDataURL(6, 3);
    QR_CACHE.set(text, url); put(url);
  }).catch(() => img.remove());
  return img;
}

/** Dunes (docs/DUNES.md): one recipient (To and Amount), or several as "address amount" pairs separated by
 * commas or new lines in To. Built and checked by dunes.send, shown, then sent from the confirm step. */
async function reviewDune(ch, sm) {
  const asset = $("w-asset").value, id = asset.slice(5);
  const d = (W.tokens.dunes || []).find((x) => x.id === id) || { id, spaced_name: id };
  const raw = $("w-to").value.trim(), amount = $("w-amt").value.trim();
  let recipients;
  if (DM.on()) {
    // Several wallets: one row each (DM), an address or @tag and its amount.
    recipients = DM.get();
    if (!recipients.length || recipients.some((r) => !r.to)) { msg(sm, "Enter an address (or @tag) in every wallet row", "bad"); return; }
  } else {
    // One wallet; "address amount" pairs split by commas still work, as before.
    const pairs = raw.split(/[\n,;]+/).map((s) => s.trim()).filter(Boolean).map((s) => s.split(/\s+/));
    recipients = pairs.length > 1 || (pairs[0] && pairs[0].length > 1) ? pairs.map(([to, n]) => ({ to, amount: n || "" })) : [{ to: raw, amount }];
    if (!raw) { msg(sm, "Enter the address to send to", "bad"); return; }
  }
  if (recipients.some((r) => !r.amount)) { msg(sm, "Enter an amount for each recipient, for example 12.5", "bad"); return; }
  try {
    const args = { chain: ch.key, dune: id, recipients };
    const r = await api("dunes.send", { ...args, send: false });
    // client_ref: pressing Send again after a timeout answers the first send; nothing is signed twice (receipts.rs).
    pendingSend = { cmd: "dunes.send", args: { ...args, client_ref: `ui-dune-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}` } };
    // The amount is said with the dune's name and id, never its symbol alone: a symbol is one character anyone may
    // pick ("Send 100 $ to ..." named no dune at all).
    const unit = `${r.spaced_name || r.dune} (${r.dune})`;
    const back = (r.back_to_wallet || []).map((b) => `${b.amount} ${b.spaced_name || b.id}`).join(", ");
    const left = r.left_out || [];
    $("w-confirm-text").replaceChildren(
      ...r.recipients.map((x) => h("div", {}, `Send ${x.amount} ${unit} to ${x.to}`)),
      h("div", { class: "s" }, `${r.recipients.length} output${r.recipients.length === 1 ? "" : "s"} of ${coins(r.postage, ch.key)} each · network fee ${coins(r.fee, ch.key)}`),
      h("div", { class: "s" }, back ? `Back to this wallet: ${back}` : "Nothing of it comes back: every unit is sent"),
      left.length ? h("div", { class: "s" }, `Not spent: ${left.map((l) => `${l.amount} on a coin ${l.why}`).join("; ")}`) : null);
    $("w-confirm").hidden = false; msg(sm, "");
  } catch (e) { msg(sm, e.message, "bad"); }
}

/** A dune's Send (Tokens → Dunes): the Send panel with it picked. */
async function pickDune(d) {
  W.assetSig = "";
  await refreshWallet().catch(() => {});
  $("w-asset").value = `dune:${d.id}`;
  assetChanged();
  if ($("w-send-panel").hidden) showPanel("w-send-panel");
  $("w-to").focus();
}

/** An inscription's Send: the Send panel with it picked; the amount is the inscription itself. */
// The token kind each chain's inscription tokens are, as the tokens index reads them (arcade-ledger tokens.rs
// protocol()); Litecoin's LTC-20 is left out until a Taproot transfer note can be written here.
const T20_NAMES = { pep: "PRC-20", peptest: "PRC-20", pepregtest: "PRC-20", doge: "DRC-20", dgb: "DGB-20", wjk: "WJK-20", shic: "SHC-20" };

// The chains whose arcade ledger (arcade tokens and inscriptions) the wallet sends on: the home chain and ARCADE.
function ledgerChain(key) {
  return key === HOME.key || key === "arc" || key === "arctest";
}

async function pickLins(i) {
  W.linsPick = { chain: picked().key, txid: i.txid, n: i.number };
  W.assetSig = "";
  await refreshWallet().catch(() => {});
  $("w-asset").value = `li:${i.txid}`;
  assetChanged();
  if ($("w-send-panel").hidden) showPanel("w-send-panel");
  $("w-to").focus();
}

async function pickOrd(i) {
  W.ordPick = { chain: picked().key, id: i.id, n: i.n, label: i.label };
  W.assetSig = "";
  await refreshWallet().catch(() => {});
  $("w-asset").value = `ord:${i.id}`;
  assetChanged();
  if ($("w-send-panel").hidden) showPanel("w-send-panel");
  $("w-to").focus();
}

// A dune sent to several wallets at once (2026-12-10): "Send to several wallets", how many, and a row per wallet (an
// address or @tag, with the address book, and its amount); rows can be added and removed. One transaction carries
// them all: at most 20 (dunesend::MOST), fewer with long amounts (the 83-byte OP_RETURN; the review says how many fit).
const DM = (() => {
  const MOST = 20;
  const on = h("input", { type: "checkbox" });
  const count = h("input", { type: "number", min: "1", max: String(MOST), value: "2", class: "dm-n" });
  const rows = h("div", { class: "dm-rows" });
  const add = h("button", { type: "button", class: "small" }, "+ Add a wallet");
  const body = h("div", { class: "dm-body", hidden: true },
    h("label", { class: "wl-hint" }, "How many wallets? ", count), rows, add,
    h("p", { class: "wl-hint" }, `One transaction for all of them: up to ${MOST} wallets, fewer with long amounts (the review says how many fit).`));
  const box = h("div", { class: "dm", hidden: true }, h("label", { class: "wl-hint" }, on, " Send to several wallets"), body);
  const mk = (a = "", n = "") => {
    const to = h("input", { placeholder: "address or @tag", autocomplete: "off", class: "dm-to" });
    const amt = h("input", { placeholder: "amount", inputmode: "decimal", autocomplete: "off", class: "dm-amt" });
    to.value = a; amt.value = n;
    const x = h("button", { type: "button", class: "small", title: "Remove this wallet" }, "×");
    const r = h("div", { class: "row dm-row" }, h("div", { class: "dm-tow" }, to), amt, x);
    x.onclick = () => { r.remove(); count.value = String(rows.children.length); };
    attachBook(to, () => picked().key);
    return r;
  };
  const draw = () => {
    const n = Math.max(1, Math.min(MOST, Math.floor(Number(count.value) || 1)));
    while (rows.children.length < n) rows.append(mk());
    while (rows.children.length > n) rows.lastElementChild.remove();
  };
  count.oninput = draw;
  add.onclick = () => { if (rows.children.length >= MOST) return; rows.append(mk()); count.value = String(rows.children.length); };
  const sync = () => {
    body.hidden = !on.checked;
    $("w-to").hidden = on.checked;
    $("w-amt").hidden = $("w-amt-unit").hidden = on.checked;
    if (on.checked && !rows.children.length) { rows.append(mk($("w-to").value.trim(), $("w-amt").value.trim())); draw(); }
  };
  on.onchange = sync;
  return {
    box,
    show(v) { box.hidden = !v; if (!v && on.checked) { on.checked = false; sync(); } },
    on: () => on.checked && !box.hidden,
    get: () => [...rows.children].map((r) => ({ to: r.querySelector(".dm-to").value.trim(), amount: r.querySelector(".dm-amt").value.trim() })),
    reset() { rows.replaceChildren(); count.value = "2"; if (on.checked) { on.checked = false; sync(); } },
  };
})();
$("w-send-panel").querySelector(".row").after(DM.box);

function assetChanged() {
  const a = $("w-asset").value, dd = a === "dd";
  // An inscription goes whole: no amount.
  $("w-amt").hidden = $("w-amt-unit").hidden = a.startsWith("ord:") || a.startsWith("li:");
  const lt = a.startsWith("lt:") && (W.tokens.ledger_tokens || []).find((t) => `lt:${t.propertyid}` === a);
  const du = a.startsWith("dune:") && (W.tokens.dunes || []).find((d) => `dune:${d.id}` === a);
  $("w-amt-unit").textContent = dd ? "USD" : a.startsWith("t20:") ? a.slice(4) : lt ? (lt.name || "units") : du ? (du.spaced_name || du.id) : TICKERS[picked().key] || "";
  // (A dune's hint for several recipients was written here and then overwritten by the next line.)
  DM.show(!!du);
  $("w-to").placeholder = du ? `${picked().name} address or @tag`
    : dd ? (picked().key === "dgbtest" ? "TD... address" : "DD... address") : `${picked().name} address`;
}

function drawPane(ch) {
  document.querySelectorAll(".wl-tabs button").forEach((b) => b.classList.toggle("on", b.dataset.wt === W.tab));
  // Functions: ARCADE ID, accounts, sign-in and linked wallets (not a list of this wallet's rows).
  // MWEB (mweb.js): a tab on Litecoin chains only.
  document.querySelector('.wl-tabs button[data-wt="mweb"]').hidden = !mwChain(ch);
  if (W.tab === "mweb" && !mwChain(ch)) W.tab = "activity";
  // DigiDollar (ddmint.js): mint, vaults and redeem, on DigiByte and its test chain for this wallet's own key.
  const ddTab = ddmChain(ch) && !!cur()?.own;
  document.querySelector('.wl-tabs button[data-wt="digidollar"]').hidden = !ddTab;
  if (W.tab === "digidollar" && !ddTab) W.tab = "activity";
  const fn = W.tab === "functions", vt = W.tab === "vaults", mw = W.tab === "mweb", dt = W.tab === "digidollar";
  $("w-functions").hidden = !fn; $("w-vaults").hidden = !vt; $("w-mweb").hidden = !mw; $("w-dd").hidden = !dt; $("w-pane").hidden = fn || vt || mw || dt;
  document.querySelectorAll(".wl-tabs button").forEach((b) => b.classList.toggle("on", b.dataset.wt === W.tab));
  if (vt) { $("w-note").hidden = true; drawVaults(ch); return; }
  if (mw) { $("w-note").hidden = true; drawMweb(ch); return; }
  if (dt) { $("w-note").hidden = true; drawDigiDollar(ch); return; }
  if (fn) { $("w-note").hidden = true; drawAccounts(); drawLinks(ch); aidSites(); return; }
  const v = W.view, w = cur();
  const pane = $("w-pane");
  $("w-note").textContent = (v && v.note) || ""; $("w-note").hidden = !(v && v.note);
  if (!v) { pane.replaceChildren(h("div", { class: "x-empty" }, "Loading…")); return; }
  if (v.error) { pane.replaceChildren(h("div", { class: "x-empty bad" }, v.error)); return; }
  if (W.tab === "activity") {
    // One row per transaction: what it did to this address in all.
    const by = new Map();
    for (const r of v.history || []) {
      const t = by.get(r.txid) || { txid: r.txid, height: r.height, time: r.time, net: 0 };
      if (t.time == null && r.time != null) t.time = r.time;
      t.net += (r.received || 0) - (r.sent || 0); by.set(r.txid, t);
    }
    // This wallet's waiting transactions first (wallet.keys), unconfirmed until a block has them.
    const waiting = ((w && w.own && w.waiting) || []).filter((x) => !by.has(x.txid))
      .map((x) => ({ txid: x.txid, net: (x.received || 0) - (x.spent || 0), waiting: true }));
    // Own ones that left the mempool without a block (ownwait.rs): they didn't go through.
    const dropped = ((w && w.own && w.dropped) || []).filter((x) => !by.has(x.txid))
      .map((x) => ({ txid: x.txid, net: (x.received || 0) - (x.spent || 0), dropped: true }));
    const txs = [...waiting, ...dropped, ...by.values()];
    const where = (t) => t.waiting ? "unconfirmed (in the mempool)" : t.dropped ? "didn't go through: it left the mempool without a block, and its coins are free again" : "block " + num(t.height);
    pane.replaceChildren(txs.length ? h("div", { class: "wl-rows" }, txs.map((t) => h("div", { class: "wl-row" + (t.dropped ? "" : " click"), onclick: t.dropped ? null : () => openExplorer("tx", t.txid) },
      h("span", { class: "ic " + (t.dropped ? "" : t.net >= 0 ? "in" : "out") }, t.dropped ? "×" : t.net >= 0 ? "↓" : "↑"),
      h("div", { class: "mid" }, h("div", {}, (t.net >= 0 ? "Received" : "Sent") + (t.dropped ? " (didn't go through)" : "")), h("div", { class: "s" }, `${t.time ? new Date(t.time * 1000).toLocaleString() + " · " : ""}${where(t)} · ${t.txid}`)),
      h("span", { class: "amt " + (t.net >= 0 && !t.dropped ? "in" : "") }, t.dropped ? h("s", {}, (t.net >= 0 ? "+" : "−") + coins(Math.abs(t.net), ch.key)) : (t.net >= 0 ? "+" : "−") + coins(Math.abs(t.net), ch.key)))))
      // Nothing read, and the address not known (a lender not answering, an index still being built): not "no activity".
      : v.known === false ? h("div", { class: "x-empty" }, h("span", { class: "bal-unknown" }, "Activity not known yet"), h("span", { class: "bal-why" }, balWhy(v, ch.name)))
      : h("div", { class: "x-empty" }, v.history ? "No activity yet." : "Activity needs the “Addresses and balances” index for this chain (Chains & Coins)."));
  } else if (W.tab === "tokens" && (ch.key === "bch" || ch.key === "bchtest")) {
    // Bitcoin Cash: CashTokens, read from this wallet's own coins (cashtokens.balances) and sent from here.
    drawCashTokens(ch, w, pane);
  } else if (W.tab === "tokens") {
    // Dogecoin: DRC-20 | Dunes (docs/DUNES.md), the choice kept while the app runs.
    const subs = ch.key === "doge";
    const subBar = () => h("div", { class: "x-types" }, [["drc20", "DRC-20"], ["dunes", "Dunes"]].map(([k, l]) =>
      h("button", { type: "button", class: "chip-btn" + ((W.tokSub || "drc20") === k ? " on" : ""), onclick: () => { W.tokSub = k; drawPane(ch); } }, l)));
    if (subs && W.tokSub === "dunes") {
      // The amount stands beside the dune's name and id; its symbol is only the icon (duneSym).
      const rows = (v.dunes || []).filter(duneOk).filter((d) => d.amount !== "0").map((d) => h("div", { class: "wl-row click", onclick: () => openExplorer("dune", d.id) },
        h("span", { class: "ic" }, duneIcon(d)),
        h("div", { class: "mid" }, h("div", {}, d.spaced_name || d.id), h("div", { class: "s" }, `${d.id} · on ${num(Number(d.coins) || 0)} coin${Number(d.coins) === 1 ? "" : "s"}`)),
        h("span", { class: "amt" }, units(d.amount, d.divisibility)),
        w && w.own && w.index === 0 ? h("button", { class: "small", onclick: (e) => { e.stopPropagation(); pickDune(d); } }, "Send") : ""));
      const lagging = v.dunes && v.dunes_tip != null && (v.dunes_indexed_to == null || v.dunes_tip - v.dunes_indexed_to > 6);
      // From the mesh (docs/DUNES.md): no Dunes index here, or this arcade's still catching up.
      const dm = v.mesh_parts && v.mesh_parts.dunes;
      const note = !v.dunes ? `Dunes aren't shown: no arcade keeping the Dunes index answered (add the Dunes index for ${ch.name} in Chains & Coins to keep it here).`
        : dm && v.dunes_mesh ? `${ch.name}'s Dunes index here is still catching up (block ${num(v.dunes_indexed_to || v.dunes_start || 0)} of ${num(v.dunes_tip)}), so your dunes are shown via the mesh (indexed to block ${num(v.dunes_mesh.indexed_to)}).`
        : dm ? `Your dunes are shown via the mesh: this arcade doesn't keep the Dunes index for ${ch.name}.`
        : lagging && v.dunes_mesh_pending ? `${ch.name}'s Dunes index is still catching up (block ${num(v.dunes_indexed_to || v.dunes_start || 0)} of ${num(v.dunes_tip)}): asking the mesh for your dune balances…`
        : lagging ? `${ch.name}'s Dunes index is still catching up (block ${num(v.dunes_indexed_to || v.dunes_start || 0)} of ${num(v.dunes_tip)}), so dunes you hold may not show yet.` : "";
      const sendBox = h("div", { class: "wl-rows" });
      pane.replaceChildren(subBar(), note && v.dunes ? h("p", { class: "note" }, note) : "",
        rows.length ? h("div", { class: "wl-rows" }, rows) : h("div", { class: "x-empty" }, !v.dunes ? note : "No dunes in this wallet."), sendBox);
      // This wallet's dune sends: pending, then confirmed (dunes.sends).
      api("dunes.sends", { chain: ch.key }).then((list) => {
        const recent = (list || []).filter((s) => s.state !== "confirmed" || Date.now() / 1000 - s.at < 7 * 86400).slice(0, 10);
        if (!recent.length) return;
        sendBox.replaceChildren(h("h3", {}, "Your dune sends"), ...recent.map((s) => h("div", { class: "wl-row click", onclick: () => openExplorer("tx", s.txid) },
          h("span", { class: "ic" }, duneIcon(s)),
          h("div", { class: "mid" }, h("div", {}, `${s.total} ${s.spaced_name || s.dune} to ${(s.recipients || []).map((r) => shortAddr(r.to)).join(", ")}`),
            h("div", { class: "s" }, s.state === "confirmed" ? `confirmed in block ${num(s.height)} · ${num(s.confirmations || 1)} confirmation${s.confirmations === 1 ? "" : "s"}` : s.state === "pending" ? "pending: waiting for a block" : "not seen in the pool or a block (dropped or replaced?)")),
          h("span", { class: "amt" }, s.state === "confirmed" ? "✓" : "…"))));
      }).catch(() => {});
      return;
    }
    const list = [];
    if (w && w.own && w.index === 0 && isDD(ch.key) && W.dd && !W.dd.error && !W.dd.note)
      list.push(h("div", { class: "wl-row" }, h("span", { class: "ic in" }, "$"), h("div", { class: "mid" }, h("div", {}, "DigiDollar"), h("div", { class: "s" }, `${W.dd.coins.length} coin${W.dd.coins.length === 1 ? "" : "s"} · ${W.dd.address}`)), h("span", { class: "amt" }, usd(W.dd.cents))));
    for (const t of v.tokens || [])
      list.push(h("div", { class: "wl-row click", onclick: () => openExplorer("token", t.tick) }, h("span", { class: "ic" }, (t.tick || "?")[0].toUpperCase()),
        h("div", { class: "mid" }, h("div", {}, t.tick), h("div", { class: "s" }, t.transferable !== "0" ? `${units(t.transferable, t.dec)} transferable` : "")),
        h("span", { class: "amt" }, units(t.overall, t.dec))));
    // Arcade tokens (the arcade ledger): kept here, or from an arcade on the mesh that keeps it.
    for (const t of v.ledger_tokens || [])
      list.push(h("div", { class: "wl-row click", onclick: () => openExplorer("ltoken", String(t.propertyid)) }, h("span", { class: "ic" }, (t.name || "#")[0].toUpperCase()),
        h("div", { class: "mid" }, h("div", {}, t.name || `Arcade token #${t.propertyid}`), h("div", { class: "s" }, `arcade token #${t.propertyid}`)),
        h("span", { class: "amt" }, t.balance)));
    // Chain tokens (PRC-20, DRC-20...): from the tokens index here, else from an arcade keeping it.
    const none = !v.tokens && !v.ledger_tokens;
    const lag = ordLag(v);
    const note = !v.tokens ? `${ch.name}'s chain tokens aren't shown: no arcade keeping its tokens index answered (add the index in Chains & Coins to keep it here).`
      : v.mesh_parts && v.mesh_parts.tokens && !lag ? `Your ${ch.name} tokens are shown via the mesh, from an arcade keeping the whole tokens index.`
      : lag ? `${ch.name}'s token index is still catching up (block ${num(lag.to)} of ${num(lag.tip)}), so tokens you hold may not show yet.` : "";
    // The notice once, above the list (or above "No tokens").
    pane.replaceChildren(subs ? subBar() : "", note && !none ? h("p", { class: "note" }, note) : "",
      list.length ? h("div", { class: "wl-rows" }, list) : h("div", { class: "x-empty" }, none || lag ? note : "No tokens in this wallet."));
  } else if (W.tab === "names") {
    // Names (name.doge and the like) whose claim inscription this wallet holds: "Yours" when it is the first claim of
    // the name (the one that counts), else who claimed it first.
    const list = (v.names || []).slice().sort((a, b) => (b.first === true) - (a.first === true) || String(a.name).localeCompare(String(b.name)));
    const note = !v.names ? `DNS names aren't shown: no arcade keeping ${ch.name}'s DNS names index answered (add it in Chains & Coins).`
      : v.mesh_parts && v.mesh_parts.names ? `Your ${ch.name} DNS names are shown via the mesh, from an arcade keeping the DNS names index.` : "";
    pane.replaceChildren(note && v.names ? h("p", { class: "note" }, note) : "",
      list.length ? h("div", { class: "wl-rows" }, list.map((n) => h("div", { class: "wl-row click", onclick: () => openExplorer("inscription", n.id) },
        h("span", { class: "ic" }, "🌐"),
        h("div", { class: "mid" }, h("div", {}, n.name), h("div", { class: "s" }, n.first ? `Yours: the first claim of ${n.name}` : `Claimed earlier by someone else${n.held_by ? ` (${n.held_by.slice(0, 12)}…)` : ""}: this claim doesn't count`)),
        h("span", { class: "pill" + (n.first ? " ok" : " bad") }, n.first ? "Yours" : "Not first"),
        // Send: the inscription that holds the name, through the Send box (an address, an @tag or the address book).
        w && w.own ? h("button", { class: "small", onclick: (e) => { e.stopPropagation(); pickOrd({ id: n.id, n: n.number, label: `Name ${n.name}` }); } }, "Send") : "")))
      : h("div", { class: "x-empty" }, !v.names ? note : "No DNS names in this wallet. Claim one under Inscribe → DNS names."));
  } else if (W.tab === "maps") {
    // Block maps this wallet holds, each the first claim of its block (explorer.maps_held), with its picture (its
    // block's transactions as squares: explorer.map_picture, drawn by the arcade from the block, read as they're shown).
    const list = (v.maps || []).slice().sort((a, b) => (b.n || 0) - (a.n || 0));
    const note = v.maps_wait ? "Looking for block maps…" : v.maps == null ? `Maps aren't shown: no arcade keeping ${ch.name}'s maps index answered (add it in Chains & Coins).${v.maps_error ? ` (${v.maps_error})` : ""}`
      : v.maps_filling ? `${ch.name}'s maps index is still filling in: maps you hold may not all show yet.` : "";
    const shown = list.slice(0, 500);
    pane.replaceChildren(note && v.maps != null ? h("p", { class: "note" }, note) : "",
      v.maps_total > shown.length ? h("p", { class: "note" }, `Showing ${shown.length} of ${num(v.maps_total)}.`) : "",
      shown.length ? h("div", { class: "x-grid" }, shown.map((m) => {
        const pic = h("div", { class: "x-thumb wl-mappic" }, h("div", { class: "x-ph" }, m.claim));
        mapPicture(ch.key, m.claim).then((svg) => { if (svg) pic.replaceChildren(h("img", { src: "data:image/svg+xml;charset=utf-8," + encodeURIComponent(svg), alt: `The picture of block ${m.n}`, loading: "lazy" })); });
        // Send: the inscription that holds the map, through the Send box (an address, an @tag or the address book).
        const send = w && w.own ? h("button", { class: "small", onclick: (e) => { e.stopPropagation(); pickOrd({ id: m.id, n: m.number, label: `Map ${m.claim}` }); } }, "Send") : "";
        return h("div", { class: "x-ins", title: `${m.claim}: yours, the first claim of block ${num(m.n)}`, onclick: () => openExplorer("map", m.claim) },
          pic, h("div", { class: "cap" }, h("b", {}, m.claim), " ", h("span", { class: "faint" }, `#${num(m.number)}`), " ", send));
      }))
      : h("div", { class: "x-empty" }, v.maps == null ? note : "No block maps in this wallet."));
  } else {
    // Token operations (DRC-20 and the other -20 formats) are left out: their balances are under Tokens.
    // Name claims too: they are under DNS names, with their own Send.
    // NFTs are pictures and HTML pages; everything else (JSON, code, text, media) is under Other inscriptions
    // (2026-12-13). The arcade sorts them (split); an older arcade's mixed list is sorted here by its content.
    const otherTab = W.tab === "other";
    const isNft = (i) => { const c = i.content || {}; return !c.kind || c.kind === "image" || c.kind === "html" || /^(image\/|text\/html)/i.test(c.type || i.ct || ""); };
    const raw = v.inscriptions && v.inscriptions.filter((i) => !tokenOfText(i.content && i.content.text) && !nameOfText(i.content && i.content.text));
    const ins = raw && (otherTab ? [...(v.other_inscriptions || []), ...raw.filter((i) => !isNft(i))] : raw.filter(isNft));
    const insTotal = v.split ? (otherTab ? v.other_count : v.inscription_count) : null;
    const lins = otherTab ? [] : v.ledger_inscriptions || [], its = otherTab ? [] : v.arcade_items || [];
    if (!ins && !lins.length && !its.length) { pane.replaceChildren(h("div", { class: "x-empty" }, `No NFTs shown: ${ch.name} needs its ord index here (Chains & Coins).`)); return; }
    const lag = ins ? ordLag(v) : null;
    const lagNote = !lag && v.mesh_parts && v.mesh_parts.ord ? `Your ${ch.name} NFTs are shown via the mesh, from an arcade keeping the whole NFT index.`
      : lag ? `${ch.name}'s NFT index is still catching up (block ${num(lag.to)} of ${num(lag.tip)}), so NFTs you hold may not show yet.` : "";
    if (!(ins || []).length && !lins.length && !its.length) { pane.replaceChildren(h("div", { class: "x-empty" }, lagNote || (otherTab ? "No other inscriptions in this wallet: pictures and HTML pages are under NFTs, token operations under Tokens, names under DNS names." : "No NFTs in this wallet."))); return; }
    const thumb = (c, n) => {
      const t = h("div", { class: "x-thumb" });
      if (c.kind === "image") t.append(h("img", { src: c.data, alt: `inscription ${n}`, loading: "lazy" }));
      // A name claim or a token operation: its card face (common.js textCard); other text as it is.
      else if (c.kind === "text") t.append(textCard(c.text) || h("pre", {}, c.text.slice(0, 400)));
      else t.append(h("div", { class: "x-ph" }, c.kind === "html" ? "HTML" : c.kind === "missing" ? "content not stored" : screenedWhy(c) || (c.type || "binary")));
      return t;
    };
    // Categories the viewer hides (the Explorer's: window.arcadeExplorer.kindOf / hideRow), over everything listed here.
    const X = window.arcadeExplorer;
    const linsAs = (i) => ({ content: i.content || {}, ct: i.content_type });
    const every = [...(ins || []), ...lins.map(linsAs), ...its.map(() => ({ item: true }))];
    const keep = (i) => !X?.shown || X.shown(i);
    const hideRow = X?.hideRow ? X.hideRow(every, () => drawPane(ch)) : "";
    const ins0 = ins;
    {
      const vis = (ins0 || []).filter(keep), lv = lins.filter((i) => keep(linsAs(i))), iv = its.filter(() => keep({ item: true }));
      if (every.length && !vis.length && !lv.length && !iv.length) {
        pane.replaceChildren(lagNote ? h("p", { class: "note" }, lagNote) : "", hideRow, h("div", { class: "x-empty" }, "Everything here is in a hidden category."));
        return;
      }
    }
    const both = [(ins || []).filter(keep).length, lins.filter((i) => keep(linsAs(i))).length, its.length && keep({ item: true }) ? its.length : 0].filter(Boolean).length > 1;
    pane.replaceChildren(
      lagNote ? h("p", { class: "note" }, lagNote) : "",
      hideRow,
      // Collection items minted from launches (ARCADE chain): each drawn from its collection's sheet, as the Browser's
      // Mint panel draws them.
      its.length && keep({ item: true }) ? h("div", {},
        both ? h("h3", {}, "Collection items") : "",
        h("div", { class: "x-grid" }, its.map((i) => {
          const pic = h("div", { class: "x-thumb b-mint-pic" });
          if (i.items && window.arcadeBrowse?.drawItem) window.arcadeBrowse.drawItem(pic, i.items, i.n);
          return h("div", { class: "x-ins", title: `${i.id} · launch ${i.l}` }, pic, h("div", { class: "cap" }, h("b", {}, `#${num(i.n)}`), " ", h("span", { class: "faint" }, "collection")));
        }))) : "",
      ins && ins.filter(keep).length ? h("div", {},
        both ? h("h3", {}, "Inscriptions") : "",
        insTotal > ins.length ? h("p", { class: "note" }, `Showing ${ins.length} of ${num(insTotal)}. `,
          h("button", { class: "small", onclick: () => { W.insN = Math.min(500, W.insN + 60); W.viewAt = 0; refreshWallet(); } }, "Show more")) : "",
        h("div", { class: "x-grid" }, ins.filter(keep).map((i) => {
          // Send (2026-11-12, ord.send): the coin whole to the recipient, signed by whichever of this wallet's
          // addresses holds it (any address type, any slot: 2026-12-05).
          const sendable = w && w.own;
          const send = sendable ? h("button", { class: "small", onclick: (e) => { e.stopPropagation(); pickOrd(i); } }, "Send") : "";
          const pic = window.arcadeExplorer?.preview ? window.arcadeExplorer.preview(i) : thumb(i.content || {}, i.n);
          return h("div", { class: "x-ins", onclick: () => openExplorer("inscription", i.id) }, pic, h("div", { class: "cap" }, h("b", {}, `#${num(i.n)}`), " ", send));
        }))) : "",
      // Arcade inscriptions (the arcade ledger's own, e.g. game items): kept here, or from an arcade keeping the ledger.
      lins.filter((i) => keep(linsAs(i))).length ? h("div", {},
        both ? h("h3", {}, "Arcade inscriptions") : "",
        v.ledger_inscription_count > lins.length ? h("p", { class: "note" }, `Showing ${lins.length} of ${num(v.ledger_inscription_count)} arcade inscriptions.`) : "",
        h("div", { class: "x-grid" }, lins.filter((i) => keep(linsAs(i))).map((i) => {
          // Send (2026-12-04, linsc.send): an INSC transfer from whichever of this wallet's keys holds it.
          const send = w && w.own && ledgerChain(picked().key) ? h("button", { class: "small", onclick: (e) => { e.stopPropagation(); pickLins(i); } }, "Send") : "";
          return h("div", { class: "x-ins", onclick: () => openExplorer("linsc", i.txid) },
            thumb(i.content || { type: i.content_type }, i.number), h("div", { class: "cap" }, h("b", {}, `#${num(i.number)}`), " ", h("span", { class: "faint" }, "arcade"), " ", send));
        }))) : "");
  }
}

// A block map's picture (explorer.map_picture: an SVG of its block's transactions), kept for this run; null when the
// arcade can't draw it (then it is asked again the next time it shows). One at a time, newest asked first, so a wallet of many maps doesn't flood the arcade.
const MAP_PICS = new Map();
let mapPicLine = Promise.resolve();
function mapPicture(chain, claim) {
  const k = chain + "|" + claim;
  if (!MAP_PICS.has(k)) {
    const p = mapPicLine.then(() => api("explorer.map_picture", { chain, map: claim })).then((r) => (r && r.svg) || null, () => null);
    if (MAP_PICS.size > 2000) MAP_PICS.clear();
    MAP_PICS.set(k, p);
    mapPicLine = p.then((svg) => { if (!svg && MAP_PICS.get(k) === p) MAP_PICS.delete(k); });
  }
  return MAP_PICS.get(k);
}

// How far behind the ord index that answered (inscriptions and chain tokens) is, when more than a few blocks: an empty
// list from an index still catching up isn't "none in this wallet". Null when caught up or not told (older arcades).
function ordLag(v) {
  if (!v || v.ord_tip == null) return null;
  const to = v.ord_indexed_to || 0, tip = v.ord_tip;
  return tip - to > 6 ? { to, tip } : null;
}

/* CashTokens (Bitcoin Cash) in the Wallet's Tokens tab: what this wallet holds per category (fungible amount and
 * NFTs), the token-aware address to be paid at, and a send: built and checked with send false (cashtokens.send: the
 * chain's token rules, the signatures, nothing burned), shown, then sent from the confirm step. From address 0. */
async function drawCashTokens(ch, w, pane) {
  if (!(w && w.own && w.index === 0)) {
    pane.replaceChildren(h("div", { class: "x-empty" }, "CashTokens are read and sent from this wallet's first address (address 0)."));
    return;
  }
  pane.replaceChildren(h("div", { class: "x-empty" }, "Reading CashTokens…"));
  let b;
  try { b = await api("cashtokens.balances", { chain: ch.key }); } catch (e) { pane.replaceChildren(h("div", { class: "x-empty bad" }, e.message)); return; }
  const recv = b.token_address ? h("div", { class: "wl-row" }, h("span", { class: "ic in" }, "↓"),
    h("div", { class: "mid" }, h("div", {}, "Receive tokens at"), h("div", { class: "s mono" }, b.token_address)),
    h("button", { class: "small", onclick: (e) => copyText(b.token_address, e.target) }, "Copy")) : "";
  const msg = h("p", { class: "msg" });
  const cat = h("select", { "aria-label": "Token category" }, ...b.tokens.map((t) => h("option", { value: t.category }, `${t.category.slice(0, 10)}…${t.category.slice(-6)}${t.amount !== "0" ? ` · ${units(t.amount, 0)} FT` : ""}${t.nfts.length ? ` · ${t.nfts.length} NFT` : ""}`)));
  const kind = h("select", { "aria-label": "What to send" }, h("option", { value: "ft" }, "Fungible tokens"), h("option", { value: "nft" }, "An NFT"));
  const nft = h("select", { "aria-label": "Which NFT" });
  const to = h("input", { type: "text", placeholder: "to: a token address (z…), any CashAddr or @tag", "aria-label": "Send to" });
  const amt = h("input", { type: "text", inputmode: "numeric", placeholder: "amount (whole tokens)", "aria-label": "Amount" });
  const fillNft = () => {
    const t = b.tokens.find((x) => x.category === cat.value);
    nft.replaceChildren(...((t && t.nfts) || []).map((n) => h("option", { value: n.coin }, `${n.capability}${n.commitment ? " · " + n.commitment.slice(0, 16) + (n.commitment.length > 16 ? "…" : "") : " · no commitment"}`)));
    const isNft = kind.value === "nft";
    nft.hidden = !isNft; amt.hidden = isNft;
  };
  cat.onchange = fillNft; kind.onchange = fillNft;
  let pending = null;
  const sendBtn = h("button", { class: "primary", hidden: true }, "Send");
  const args = () => {
    const a = { chain: ch.key, category_id: cat.value, to: to.value.trim() };
    if (kind.value === "nft") {
      const t = b.tokens.find((x) => x.category === cat.value);
      const n = ((t && t.nfts) || []).find((x) => x.coin === nft.value);
      if (!n) throw new Error("pick an NFT");
      a.commitment = n.commitment; a.nft_coin = n.coin;
    } else a.amount = amt.value.trim();
    return a;
  };
  const review = h("button", {}, "Review");
  review.onclick = async () => {
    msg.textContent = ""; msg.className = "msg"; sendBtn.hidden = true; pending = null;
    try {
      const a = args();
      const r = await api("cashtokens.send", { ...a, send: false });
      const gives = r.outputs.filter((o) => o.token).map((o) => `${o.token.amount !== "0" ? units(o.token.amount, 0) + " FT" : ""}${o.token.nft ? " NFT " + o.token.nft.capability : ""} to ${shortAddr(o.address)}`);
      msg.textContent = `${gives.join(" · ")} · fee ${coins(r.fee, ch.key)} · ${r.size} bytes${r.change_ft !== "0" ? ` · ${units(r.change_ft, 0)} FT back to you` : ""}${r.change_nfts ? ` · ${r.change_nfts} NFT back to you` : ""}${(r.cautions || []).length ? " · " + r.cautions.join("; ") : ""}`;
      pending = { ...a, client_ref: `ui-ctok-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}` };
      sendBtn.hidden = false;
    } catch (e) { msg.textContent = e.message; msg.className = "msg bad"; }
  };
  sendBtn.onclick = async () => {
    if (!pending) return;
    sendBtn.disabled = true;
    try {
      const r = await api("cashtokens.send", { ...pending, send: true });
      msg.textContent = `Sent: ${r.txid}`; msg.className = "msg ok"; sendBtn.hidden = true; pending = null;
    } catch (e) { msg.textContent = e.message; msg.className = "msg bad"; }
    sendBtn.disabled = false;
  };
  const rows = b.tokens.map((t) => h("div", { class: "wl-row click", onclick: () => openExplorer("ctok", t.category) },
    h("span", { class: "ic" }, t.nfts.length && t.amount === "0" ? "◆" : "T"),
    h("div", { class: "mid" }, h("div", { class: "mono" }, `${t.category.slice(0, 14)}…${t.category.slice(-8)}`),
      h("div", { class: "s" }, [t.nfts.length ? `${t.nfts.length} NFT${t.nfts.length === 1 ? "" : "s"} (${[...new Set(t.nfts.map((n) => n.capability))].join(", ")})` : "", `on ${num(t.coins)} coin${t.coins === 1 ? "" : "s"}`, t.ft_minted ? `supply ${units(t.ft_minted, 0)}` : ""].filter(Boolean).join(" · "))),
    h("span", { class: "amt" }, t.amount !== "0" ? units(t.amount, 0) : "")));
  const form = b.tokens.length ? h("div", { class: "wl-rows" }, h("h3", {}, "Send CashTokens"), h("div", { class: "row" }, cat, kind, nft, amt), h("div", { class: "row" }, to, review, sendBtn), msg,
    h("p", { class: "note" }, "Tokens not sent come back to this wallet; the fee is paid in plain BCH. Nothing is burned. Scripts aren't checked on Bitcoin Cash yet, so the arcade checks the token rules and its own signatures, not every script.")) : "";
  pane.replaceChildren(recv && h("div", { class: "wl-rows" }, recv),
    rows.length ? h("div", { class: "wl-rows" }, rows) : h("div", { class: "x-empty" }, "No CashTokens in this wallet."), form);
  fillNft();
}

function copyText(text, btn) {
  navigator.clipboard.writeText(text).then(() => { const o = btn.textContent; btn.textContent = "Copied"; setTimeout(() => { btn.textContent = o; }, 1200); }).catch(() => {});
}

// Mine, under Options (2026-12-19: moved from its own tab): the ARCADE block race switch (arc.race), Pepecoin testnet
// mining and Kotia staking, each read on its own so one that fails doesn't hide the others.
async function refreshMine() {
  refreshRace();
  refreshParent().catch(() => {});
  refreshStake().catch(() => {});
  const m = await api("mine.status");
  $("m-state").textContent = m.running ? `mining (${m.threads} threads)` : "stopped";
  $("m-rate").textContent = m.hash_rate ? Math.round(m.hash_rate).toLocaleString() + " H/s" : "—";
  $("m-found").textContent = m.found;
}
// Pay a parent arcade (arc.parent) and the arcades paying this one (arc.children).
async function refreshParent() {
  let r;
  try { r = await api("arc.parent"); } catch (e) { $("o-parent-state").textContent = e.message; return; }
  const p = r.parent;
  const pname = (x) => (x.tag ? "@" + x.tag : x.address);
  if (document.activeElement !== $("o-parent-tag")) $("o-parent-tag").value = p ? pname(p) : "";
  $("o-parent-clear").hidden = !p;
  $("o-parent-state").textContent = (p ? `Parent: ${pname(p)}${p.tag ? ` (${p.address})` : ""}. ` : "") + (r.note || "");
  let c;
  try { c = await api("arc.children"); } catch { $("o-children-box").hidden = true; return; }
  const rows = c.children || [];
  $("o-children-box").hidden = rows.length === 0;
  const tb = $("o-children");
  tb.textContent = "";
  for (const k of rows) {
    const tr = document.createElement("tr");
    const cell = (t, cls) => { const td = document.createElement("td"); td.textContent = t; if (cls) td.className = cls; tr.appendChild(td); };
    cell(k.tag ? "@" + k.tag : k.node + "…");
    cell((k.bytes / 1e9).toLocaleString(undefined, { maximumFractionDigits: 1 }) + " GB", "num");
    cell(ARC(k.accrued || 0) + " ARCADE", "num");
    cell(k.next_turn != null ? "block " + Number(k.next_turn).toLocaleString() : "—");
    cell(k.account && k.account.tag ? "@" + k.account.tag : k.paid_to);
    tb.appendChild(tr);
  }
}
async function setParent(t) {
  const btns = [$("o-parent-save"), $("o-parent-clear")];
  btns.forEach((b) => (b.disabled = true));
  // An ARCADE address as it is, else an @tag.
  const req = !t.startsWith("@") && /^[1-9A-HJ-NP-Za-km-z]{30,40}$/.test(t) ? { address: t } : { tag: t };
  try {
    const r = await api("arc.parent", req);
    const p = r.parent;
    msg($("o-parent-msg"), p ? `Saved: storage pay goes to ${p.tag ? "@" + p.tag + " (" + p.address + ")" : p.address} from the next registration.` : "Saved: storage pay goes to this arcade's own wallet from the next registration.", "ok");
    await refreshParent();
  } catch (e) { msg($("o-parent-msg"), e.message, "bad"); }
  btns.forEach((b) => (b.disabled = false));
}
$("o-parent-save").addEventListener("click", () => {
  const t = $("o-parent-tag").value.trim();
  if (!t) { msg($("o-parent-msg"), "Type the parent arcade's @tag first.", "bad"); return; }
  setParent(t);
});
$("o-parent-clear").addEventListener("click", () => setParent(""));
async function refreshRace() {
  let r;
  try { r = await api("arc.race"); } catch (e) { msg($("o-race-msg"), e.message, "bad"); return; }
  if (document.activeElement !== $("o-race")) $("o-race").checked = !!r.on;
  if (!$("o-race-msg").dataset.kept) msg($("o-race-msg"), "");
}
let raceKept = 0;
$("o-race").addEventListener("change", async (e) => {
  const on = e.target.checked;
  try {
    const r = await api("arc.race", { on });
    $("o-race-msg").dataset.kept = "1";
    msg($("o-race-msg"), r.on ? "On: racing from the next block." : "Off: no proofs of time here from the next block.", "ok");
  } catch (err) { e.target.checked = !on; msg($("o-race-msg"), err.message, "bad"); }
  clearTimeout(raceKept);
  raceKept = setTimeout(() => { delete $("o-race-msg").dataset.kept; refreshRace(); }, 4000);
});

async function refreshStake() {
  const k = await api("stake.status");
  const kot = (v) => (v / 1e8).toLocaleString(undefined, { maximumFractionDigits: 4 }) + " KOT";
  $("k-state").textContent = !k.installed ? "Kotia not installed" : k.on ? "on" : "off";
  $("k-coins").textContent = k.coins ? `${kot(k.coins.mature)} ready` : "—";
  $("k-found").textContent = String((k.staked || []).length);
  $("k-addr").textContent = k.address ? `Staking address: ${k.address}${k.coins && k.coins.total > k.coins.mature ? ` · ${kot(k.coins.total - k.coins.mature)} still maturing (20 confirmations)` : ""}. Send KOT here to stake it.` : "";
  const c = k.self_check;
  $("k-check").textContent = !k.installed ? "Install Kotia in full (Chains & Coins) to stake: staking needs the whole chain on this PC."
    : (k.state ? k.state + ". " : "") + (c ? (c.ok ? `Stake rules checked against the newest ${c.checked} blocks: all match.` : c.why ? c.why : `Stake rules: ${c.passed} of ${c.checked} newest blocks match; staking waits until all do.`) : "");
  $("k-start").disabled = !k.installed || k.on; $("k-stop").disabled = !k.on;
  $("k-list").replaceChildren(...(k.staked || []).slice().reverse().map((b) => h("li", {}, `Block ${num(b.height)} · ${new Date(b.at * 1000).toLocaleString()} · ${b.block.slice(0, 16)}…`)));
}

async function refreshActivity() {
  const ch = picked();
  const all = await api("events", { n: 300 });
  // This chain's events: those naming it; on the default coin (ARCADE testnet unless picked) also this arcade's own,
  // naming no chain: the wallet, tags, faucet, welcomes and mesh (2026-11-28: they went to Pepecoin testnet, the old home).
  await loadDefault();
  const names = ["ARCADE testnet", "Pepecoin testnet", "Pepecoin", "Dogecoin", "DigiByte testnet", "DigiByte", "Kotia", "Flopcoin", "Litecoin testnet", "Litecoin", "Bitcoin", "Wojak", "Luckycoin", "Shibacoin", "Junkcoin"];
  const mentions = (t) => { const m = names.filter((n) => t.includes(n)); return m.filter((n) => !m.some((o) => o !== n && o.startsWith(n))); };
  const mine = (n) => n === ch.name || (ch.name.startsWith(n) && !names.some((o) => o !== n && o.startsWith(n) && ch.name.startsWith(o)));
  const ev = all.filter((e) => {
    const m = mentions(e.text);
    if (m.length === 0) return ch.key === DEFAULT.key;
    return m.some(mine);
  }).slice(0, 60);
  if (!ev.length) { $("a-list").replaceChildren(Object.assign(document.createElement("li"), { textContent: `Nothing about ${ch.name} yet.` })); return; }
  $("a-list").replaceChildren(...ev.map((e) => {
    const li = document.createElement("li");
    const t = document.createElement("time"); t.textContent = new Date(e.at * 1000).toLocaleTimeString();
    const k = document.createElement("span"); k.className = "kind"; k.textContent = e.kind;
    li.append(t, k, document.createTextNode(e.text));
    return li;
  }));
}

// One refresh at a time: a tick while one is out runs once after it instead of piling up.
let refreshing = null, refreshAgain = false;
function refresh() {
  if (refreshing) { refreshAgain = true; return refreshing; }
  refreshing = refreshOnce().finally(() => {
    refreshing = null;
    if (refreshAgain) { refreshAgain = false; refresh(); }
  });
  return refreshing;
}

async function refreshOnce() {
  loadHome();
  try {
    await refreshHome();
    const tab = document.querySelector(".tab.on").id;
    if (tab === "wallet" || $("wallet").classList.contains("rs-shown")) await refreshWallet();   // (or in the browser layout's side panel)
    if (tab === "inscribe") await refreshInscribe();
    if (tab === "activity") await refreshActivity();
    if (tab === "options") { refreshWebUi(); refreshMine().catch(() => {}); await refreshOptions(); drawAccounts($("o-accs"), $("o-acc-msg"), false); }
  } catch (e) {
    $("conn").textContent = e && e.starting ? "starting the service…" : "service not running"; $("conn").className = "pill bad";
  }
}

// Wallet actions
$("w-create").addEventListener("click", async () => {
  try {
    const r = await api("wallet.create");
    $("w-phrase-words").textContent = r.phrase;
    $("w-phrase-paths").textContent = r.paths_note || "";
    $("w-none").hidden = true; $("w-phrase").hidden = false;
  } catch (e) { msg($("w-msg"), e.message, "bad"); }
});
$("w-saved").addEventListener("change", (e) => { $("w-done").disabled = !e.target.checked; });
$("w-done").addEventListener("click", () => { $("w-phrase-words").textContent = ""; $("w-phrase").hidden = true; refresh(); });
$("w-restore").addEventListener("click", async () => {
  const run = async (paths) => { const r = await api("wallet.create", { phrase: $("w-words").value, paths }); $("w-words").value = ""; msg($("w-msg"), (r && r.tag ? `Wallet restored: you're @${r.tag} again.` : "Wallet restored. If it had a name, it shows here once this arcade or another can read it from the chain.") + pathsText(r), "ok"); refresh(); };
  try { await run($("w-paths").value); }
  catch (e) { if (!askPaths($("w-msg"), e, run)) msg($("w-msg"), e.message, "bad"); }
});
$("o-add").addEventListener("click", async () => {
  const b = $("o-add"), m = $("o-acc-msg");
  if (b.disabled) return;
  b.disabled = true; msg(m, "Bringing in the account…");
  const run = async (paths) => {
    const r = await api("account.add", { phrase: $("o-words").value.trim().toLowerCase().split(/\s+/).join(" "), paths });
    $("o-words").value = "";
    const who = r.account.tag ? `@${r.account.tag}` : r.own ? "this arcade's wallet" : r.account.address;
    msg(m, (!r.added ? `That account is already here: now using ${who}.`
      : r.own ? `Restored as this arcade's wallet${r.account.tag ? `: you're @${r.account.tag} again` : ""}. Addresses and coins show up on every chain as it is read.`
      : `Added ${who} and using it now. Its addresses and coins show up on every chain as it is read${r.account.tag ? "" : "; its @handle too, once found on the chain"}.`) + (r.added ? pathsText(r) : ""), "ok");
    drawStart.sig = null;
    await drawAccounts($("o-accs"), m);
    refresh();
  };
  try { await run($("o-paths").value); } catch (e) { if (!askPaths(m, e, run)) msg(m, e.message, "bad"); }
  finally { b.disabled = false; }
});
$("w-link").addEventListener("click", async () => {
  try {
    const r = await api("wallet.link", { chain: picked().key, wif: $("w-wif").value, tag: $("w-ltag").value });
    $("w-wif").value = "";
    msg($("w-msg"), `Linked ${r.a} to @${r.tag}, signed by both keys and sent to the mesh.`, "ok");
    drawLinks(picked());
  } catch (e) { msg($("w-msg"), e.message, "bad"); }
});
// Your own addresses on your @tag's profile (profile.publish_addresses): shown with the fee first, sent on "Publish now".
$("w-pubaddr").addEventListener("click", async () => {
  const b = $("w-pubaddr"); b.disabled = true;
  try {
    const r = await api("profile.publish_addresses", { send: false });
    $("w-pubaddr-text").replaceChildren(
      h("div", {}, `List these on @${r.tag}'s profile:`),
      ...r.addresses.map((a) => h("div", { class: "s" }, `${a.name}: ${a.address}${a.listed ? " (already listed)" : ""}`)),
      h("div", { class: "s" }, `fee ${coins(r.fee, r.chain)} · costs ${coins(r.total, r.chain)} in all · ${r.size} bytes · from ${r.address}`),
      r.new ? null : h("p", { class: "msg" }, "Your profile already lists all of these."));
    $("w-pubaddr-send").disabled = !r.new;
    $("w-pubaddr-confirm").hidden = false;
    msg($("w-msg"), "");
  } catch (e) { msg($("w-msg"), e.message, "bad"); }
  finally { b.disabled = false; }
});
$("w-pubaddr-cancel").addEventListener("click", () => { $("w-pubaddr-confirm").hidden = true; });
// Coins at the account's other addresses (wallet.other_paths): the same words' addresses under the other address type
// (and a standard account's home key on each coin), with coins. Move sends one address's coins to this wallet's own
// address; Move all does every one, after one look at the totals and fees.
const OP = { found: [] };
const opWhat = (f) => {
  const bits = [], c = f.carried || [], t = f.tokens || {};
  const ins = c.reduce((n, x) => n + (x.inscriptions || []).length, 0);
  if (c.length) bits.push(ins ? `${ins} inscription${ins === 1 ? "" : "s"} on ${c.length} coin${c.length === 1 ? "" : "s"}` : `${c.length} coin${c.length === 1 ? "" : "s"} that may carry an inscription`);
  if (c.some((x) => x.dunes_held)) bits.push("dunes");
  const toks = [...(t.ticks || []).map((x) => x.tick), ...(t.ledger || []).map((x) => `token #${x.propertyid}`), ...(t.omni || []).map((x) => `Omni #${x.propertyid}`)];
  if (toks.length) bits.push(`tokens: ${toks.join(", ")}`);
  if (f.frozen && f.frozen.coins) bits.push(`${f.frozen.coins} frozen`);
  return bits.join(" · ") || "plain coins";
};
const opPreview = (p) => {
  const c = p.carried || [];
  const lines = [`From ${p.from} to ${p.to}:`];
  if (c.length) lines.push(`• ${c.length} coin${c.length === 1 ? "" : "s"} carrying ${c.map((x) => (x.inscriptions || []).length ? x.inscriptions.join(", ") : "maybe an inscription").join("; ")}: each moved whole, so what is on it goes along`);
  lines.push(`• ${coins(p.amount, p.chain)} lands on your address (fee ${coins(p.fee, p.chain)}${p.fee_from_wallet ? ", paid partly from your wallet's own coins" : ""})`);
  for (const s of p.stays || []) lines.push(`• Stays at the old address: ${s}`);
  return lines.join("\n");
};
async function drawOtherPaths() {
  const m = $("w-op-msg"), b = $("w-op-look");
  b.disabled = true; $("w-op-allbox").hidden = true; msg(m, "Looking on every chain read here…");
  try {
    const r = await api("wallet.other_paths");
    OP.found = r.found;
    $("w-op-rows").replaceChildren(...r.found.map((f) => {
      const mv = h("button", { class: "small", onclick: async () => {
        mv.disabled = true;
        try {
          const p = await api("wallet.other_paths_move", { chain: f.chain, address: f.address, send: false });
          if (!confirm(`Move this?\n\n${opPreview(p)}`)) { mv.disabled = false; return; }
          const s = await api("wallet.other_paths_move", { chain: f.chain, address: f.address, send: true });
          msg(m, `Moved: ${s.txid}. It shows in your balance once the chain has it.`, "ok");
        } catch (e) { msg(m, e.message, "bad"); mv.disabled = false; }
      } }, "Move");
      return h("tr", {}, h("td", {}, TICKERS[f.chain] || f.chain), h("td", { class: "s" }, f.address),
        h("td", { class: "s", title: f.why === "home_key" ? "your home key's address on this coin: where a payment by the old same-key rule lands" : f.path }, f.why === "home_key" ? "home key" : (OP.otherName || "other type")),
        h("td", { class: "num" }, coins(f.balance, f.chain)), h("td", { class: "s" }, opWhat(f)), h("td", {}, mv));
    }));
    $("w-op-table").hidden = !r.found.length;
    $("w-op-box").hidden = !r.found.length;
    // A standard account with coins still at its old shared addresses: the badge says so too.
    const pb = $("w-paths-badge");
    if (r.found.length && OP.otherName === "old shared" && pb.classList.contains("ok")) {
      pb.className = "pill paths-pill todo"; pb.textContent = "Standard · coins left at shared addresses";
      pb.title = "Coins are still at this account's old shared addresses: open to move them to your standard addresses.";
    }
    $("w-op-all").hidden = r.found.length < 2;
    const unread = r.unread && r.unread.length ? ` Not read here (install or borrow them to look): ${r.unread.join(", ")}.` : "";
    msg(m, (r.found.length ? `Found coins or tokens at ${r.found.length} address${r.found.length === 1 ? "" : "es"}.` : `No coins or tokens at your other addresses (${r.looked} looked at).`) + unread, r.found.length ? "ok" : "");
  } catch (e) { msg(m, e.message, "bad"); }
  finally { b.disabled = false; }
}
$("w-op-look").addEventListener("click", drawOtherPaths);
// Move all: every found address's move asked for first (nothing sent), the totals per coin shown, then sent one by one.
$("w-op-all").addEventListener("click", async () => {
  const b = $("w-op-all"), m = $("w-op-msg");
  b.disabled = true; msg(m, "Working out each move…");
  try {
    const plans = [], per = new Map(), skipped = [], notes = [];
    for (const f of OP.found) {
      try {
        const p = await api("wallet.other_paths_move", { chain: f.chain, address: f.address, send: false });
        plans.push(f);
        if ((p.carried || []).length || (p.stays || []).length) notes.push(`${TICKERS[f.chain] || f.chain}: ${opPreview(p)}`);
        const t = per.get(f.chain) || { amount: 0, fee: 0, n: 0 };
        t.amount += p.amount; t.fee += p.fee; t.n++; per.set(f.chain, t);
      } catch (e) { skipped.push(`${f.chain} ${f.address}: ${e.message}`); }
    }
    OP.plans = plans;
    $("w-op-alltext").replaceChildren(
      h("p", {}, plans.length ? `Move ${plans.length} address${plans.length === 1 ? "" : "es"} to this wallet's own addresses:` : "Nothing can be moved now."),
      h("ul", {}, ...[...per].map(([c, t]) => h("li", {}, `${coins(t.amount, c)} from ${t.n} address${t.n === 1 ? "" : "es"}, fees ${coins(t.fee, c)}`))),
      ...notes.map((n) => h("p", { class: "note", style: "white-space:pre-line" }, n)),
      ...(skipped.length ? [h("p", { class: "note" }, `Left out: ${skipped.join("; ")}`)] : []));
    $("w-op-allgo").disabled = !plans.length;
    $("w-op-allbox").hidden = false; msg(m, "");
  } catch (e) { msg(m, e.message, "bad"); }
  finally { b.disabled = false; }
});
$("w-op-allcancel").addEventListener("click", () => { $("w-op-allbox").hidden = true; });
$("w-op-allgo").addEventListener("click", async () => {
  const b = $("w-op-allgo"), m = $("w-op-msg");
  b.disabled = true;
  const sent = [], failed = [];
  for (const f of OP.plans || []) {
    msg(m, `Moving ${sent.length + failed.length + 1} of ${OP.plans.length}…`);
    try { const s = await api("wallet.other_paths_move", { chain: f.chain, address: f.address, send: true }); sent.push(s.txid); }
    catch (e) { failed.push(`${f.chain} ${f.address}: ${e.message}`); }
  }
  $("w-op-allbox").hidden = true; b.disabled = false;
  msg(m, `Moved ${sent.length} of ${(OP.plans || []).length}; they show in your balance once the chains have them.` + (failed.length ? ` Not moved: ${failed.join("; ")}` : ""), failed.length ? "bad" : "ok");
});

// The account's address type (wallet.paths {check}): what it is in plain words, each coin's address under both types,
// a proof conflict with another arcade on the same words (and the two ways out), and the switch: first a plan (what
// is in the way, what changes and what stays), then one Switch now.
const PATHS_NAME = { shared: "ARCADE addresses (shared)", standard: "standard addresses" };
const PATHS_SAYS = {
  shared: "One key for most coins, as ARCADE accounts were made before. Other wallets find these coins only when set to coin type 3 (Dogecoin's) for every coin except Bitcoin.",
  standard: "Each coin's own address, as most other wallets make them from the same 12 words: restore the words there and the coins are found.",
};
// The type, by the wallet picker, for every account without being asked: standard is shown as done; shared (or two
// arcades on these words that disagree) as something to look at, and a click opens the switch under Functions.
async function drawPathsBadge() {
  const b = $("w-paths-badge");
  try {
    const r = await api("wallet.paths");
    if (!r.has_wallet) { b.hidden = true; return; }
    const std = r.paths === "standard", odd = !!r.proofs_conflict;
    b.className = "pill paths-pill " + (odd || !std ? "todo" : "ok");
    b.textContent = odd ? "Address types disagree" : std ? "Standard addresses ✓" : "Shared addresses · switch to standard";
    b.title = odd ? "Another arcade with these words uses the other type: open to settle it"
      : std ? `${PATHS_SAYS.standard} Nothing to switch.` : `${PATHS_SAYS.shared} Open to see what switching to standard changes.`;
    b.onclick = () => {
      document.querySelector('.wl-tabs button[data-wt="functions"]')?.click();
      setTimeout(() => $("w-at-h").scrollIntoView({ block: "start", behavior: "smooth" }), 50);
    };
    b.hidden = false;
  } catch { b.hidden = true; }
}
// The panel under Functions (wallet.paths {check}). Switching goes one way only, shared → standard:
// - standard: shown as done, nothing to press; coins left at old shared addresses show below with Move all, and a
//   proof conflict (another arcade with these words still on shared) offers only "show this arcade's standard";
// - shared: each coin's address now and under standard, then the switch plan (what is in the way, what changes,
//   what stays) and one Switch now; a conflict (another arcade already on standard) offers only "switch here too".
async function drawPathScheme() {
  const m = $("w-at-msg"), open = $("w-at-open");
  $("w-at-plan").hidden = true;
  try {
    const r = await api("wallet.paths", { check: true });
    if (!r.has_wallet) { $("w-at-now").textContent = "No wallet in this account yet."; open.hidden = true; $("w-at-coins-box").hidden = true; return; }
    const std = r.paths === "standard";
    OP.otherName = std ? "old shared" : "standard";
    $("w-op-h").textContent = std ? "Coins left at your old shared addresses" : "Coins at your standard addresses";
    $("w-op-note").textContent = std
      ? "Coins sent to this account's shared addresses (from before the switch, or by someone using an old address) are found here. Move all brings them to your standard addresses."
      : "Coins sent to this account's standard addresses are found here. After you switch to standard they are already yours; until then Move brings them to your current address.";
    $("w-at-now").replaceChildren(
      ...(std ? [h("b", {}, "✓ This account uses standard addresses."), ` ${PATHS_SAYS.standard} Nothing to switch.`]
        : [h("b", {}, "This account uses ARCADE addresses (shared)."), ` ${PATHS_SAYS.shared} Switching to standard lets other wallets find your coins with their usual settings.`]),
      ...(r.differs && !std ? [h("br"), `The chains already show standard addresses for these words (${r.detected.why}).`] : []));
    // Proof conflict: another arcade with these words proved its addresses under the other type. Only the way
    // towards standard is offered.
    $("w-at-conflict").hidden = !r.proofs_conflict;
    $("w-at-follow").hidden = std; $("w-at-replace").hidden = !std;
    if (r.proofs_conflict) {
      $("w-at-conflict-text").replaceChildren(h("b", {}, "Two arcades with these words use different address types. "),
        std ? "The ARCADE chain still shows your shared addresses, from another arcade. Show this arcade's standard addresses instead, and switch that arcade to standard too (Wallet → Functions there), so people paying your @handle reach the wallet you use."
          : "Another arcade with these words already switched to standard addresses, and the ARCADE chain shows those. Switch this arcade to standard too, so both agree.",
        h("p", { class: "note" }, r.proofs_conflict));
      $("w-at-follow").textContent = "Switch this arcade to standard too";
      $("w-at-follow").onclick = () => showPlan(r);
      $("w-at-replace").textContent = "Show this arcade's standard addresses";
      $("w-at-replace").onclick = async () => {
        const b = $("w-at-replace"); b.disabled = true;
        try { await api("a.wallets_publish", { replace: true }); msg(m, "Sent: the chain will show this arcade's standard addresses once a block holds it. Switch the other arcade to standard too, or it keeps asking.", "ok"); $("w-at-conflict").hidden = true; W.ptDone = false; }
        catch (e) { msg(m, e.message, "bad"); }
        finally { b.disabled = false; }
      };
    }
    // Shared only: each coin's address now and under standard, coins that change first.
    const rows = std ? [] : (r.coins || []).slice().sort((a, b) => (b.changes - a.changes) || a.name.localeCompare(b.name));
    $("w-at-coins").replaceChildren(...rows.map((c) => h("tr", {}, h("td", {}, c.name), h("td", { class: "s" }, c.now || "—"),
      h("td", { class: "s" }, c.changes ? (c.other || "—") : "the same"), h("td", {}, c.changes ? "changes" : ""))));
    $("w-at-coins-box").hidden = !rows.length;
    open.textContent = "Switch to standard addresses…";
    open.hidden = std;
    open.onclick = () => showPlan(r);
    msg(m, "");
  } catch (e) { msg(m, e.message, "bad"); }
}
// The switch plan (shared → standard): what is in the way (each with what to do), what changes, what stays, then Switch now.
function showPlan(r) {
  const box = $("w-at-plan"), go = $("w-at-go"), blk = r.blockers || [];
  const changes = (r.coins || []).filter((c) => c.changes).map((c) => c.name);
  const same = (r.coins || []).filter((c) => !c.changes).map((c) => c.name);
  const goDd = h("button", { class: "small", onclick: () => document.querySelector('.wl-tabs button[data-wt="digidollar"]')?.click() }, "Open DigiDollar");
  $("w-at-plan-text").replaceChildren(
    h("p", {}, h("b", {}, "Switch this account to standard addresses"), `: ${PATHS_SAYS.standard}`),
    ...(blk.length ? [h("p", {}, h("b", {}, "First, finish these:")),
      h("ul", {}, ...blk.map((b) => h("li", {}, `✗ ${b.what}: ${b.todo}. `, ...(b.kind === "dd_order" ? [goDd] : []))))] : []),
    h("ul", {},
      h("li", {}, changes.length ? `New addresses on ${changes.join(", ")}.` : "No coin's address changes."),
      ...(same.length ? [h("li", {}, `The same addresses on ${same.join(", ")}.`)] : []),
      h("li", {}, "Your @handles on ARCADE, Dogecoin and the test chains keep working: their key is the same under both types."),
      h("li", {}, "Coins already at your shared addresses stay there. After the switch they show here, under Coins left at your old shared addresses, and Move all brings them over (one small fee per address)."),
      h("li", {}, "Plan to claim a handle on Pepecoin or DigiByte mainnet? Switch first: a handle there stays with the type it was claimed under.")));
  go.disabled = blk.length > 0;
  go.textContent = blk.length ? "Switch now (finish the above first)" : "Switch now";
  go.onclick = async () => {
    go.disabled = true;
    try {
      await api("wallet.paths_set", { paths: "standard" });
      box.hidden = true;
      msg($("w-at-msg"), "Switched to standard addresses. Coins at your old shared addresses show below; Move all brings them over.", "ok");
      W.opDone = false; W.ptDone = false; refresh();
    } catch (e) { msg($("w-at-msg"), e.message, "bad"); go.disabled = false; }
  };
  box.hidden = false;
  box.scrollIntoView({ block: "nearest" });
}
$("w-at-cancel").addEventListener("click", () => { $("w-at-plan").hidden = true; });
$("w-pubaddr-send").addEventListener("click", async () => {
  const b = $("w-pubaddr-send"); b.disabled = true;
  try {
    const r = await api("profile.publish_addresses", { send: true });
    $("w-pubaddr-confirm").hidden = true;
    msg($("w-msg"), `Published your addresses on @${r.tag}'s profile (${r.txid}); the Explorer lists them once a block holds it.`, "ok");
  } catch (e) { msg($("w-msg"), e.message, "bad"); }
  finally { b.disabled = false; }
});
// ARCADE ID (Functions tab, and the ARCADE ID button by the wallet picker, which shows the same panel over the page).
// A code pasted or scanned: digiid:// signs in to that site (id.answer), arcadelink:// opens this account in a new
// browser (id.link_answer), arcadesign:// pairs a site that will ask this app to sign (id.sign_pair). Each shows what
// it would do first (no send), and goes on only on a second click. Paired sites' requests wait in id.sign_pending,
// each shown with what it does, signed or refused with id.sign_decide.
const aidKind = () => { const c = $("w-aid-code").value.trim(); return c.startsWith("arcadelink://") ? "link" : c.startsWith("arcadesign://") ? "sign" : "digiid"; };
// Amounts in the unit of the chain a request is on (Dogecoin, or the home chain when it names the home key).
const aidAmt = (k, unit) => (k == null ? "?" : (Number(k) / 1e8).toLocaleString(undefined, { maximumFractionDigits: 8 })) + " " + (unit || "DOGE");
$("w-aid-code").addEventListener("input", () => { $("w-aid-chain").hidden = aidKind() !== "digiid"; $("w-aid-confirm").hidden = true; });
$("w-aid-check").addEventListener("click", async () => {
  const b = $("w-aid-check");
  b.disabled = true; $("w-aid-confirm").hidden = true; msg($("w-aid-msg"), "");
  try {
    const kind = aidKind(), code = $("w-aid-code").value;
    if (kind === "link") {
      const r = await api("id.link_answer", { qr: code });
      $("w-aid-text").textContent = `This sends the 12 words of ${r.tag ? "@" + r.tag : "this account"} to a browser page of ${r.send_host}. Whoever has them owns everything in this account, on every chain, for good. Only go on if it is your own browser, you opened ${r.host} yourself and trust it with the whole account, and its screen shows ${r.number}. To sign in to a site you never need this.`;
      $("w-aid-send").textContent = `The number is ${r.number}: send my 12 words`;
    } else if (kind === "sign") {
      const r = await api("id.sign_pair", { qr: code });
      const home = r.home && r.home.address ? `${r.home.name || r.home.chain} ${r.home.address} and ` : "";
      // The chains the site asked for at pairing (each chain's own wallet address, the Wallet tab's).
      const more = (r.chains || []).length ? ` It also gets your address on ${(r.chains || []).map((c) => `${c.name} (${c.address})`).join(", ")}.` : "";
      const odd = (r.unknown_chains || []).length ? ` It asked for chains this app doesn't know (${r.unknown_chains.join(", ")}): those are left out.` : "";
      $("w-aid-text").textContent = `Let ${r.host} ask this app to sign, as ${r.tag ? "@" + r.tag : "this account"} (${home}Dogecoin ${r.address})?${more}${odd} Only if that screen shows ${r.number}. Your words stay here: the site only gets your addresses, and you approve every signature in this app.`;
      $("w-aid-send").textContent = `The number is ${r.number}: pair`;
    } else {
      const r = await api("id.answer", { code, chain: $("w-aid-chain").value });
      $("w-aid-text").textContent = `Sign in to ${r.host} as ${r.address}${r.plain_http ? " (a test address over plain http)" : ""}? Only go on if ${r.host} is the site you're signing in to.`;
      $("w-aid-send").textContent = `Sign in to ${r.host}`;
    }
    $("w-aid-confirm").hidden = false;
  } catch (e) { msg($("w-aid-msg"), e.message, "bad"); }
  finally { b.disabled = false; }
});
$("w-aid-cancel").addEventListener("click", () => { $("w-aid-confirm").hidden = true; });
$("w-aid-send").addEventListener("click", async () => {
  const b = $("w-aid-send");
  const kind = aidKind();
  b.disabled = true; msg($("w-aid-msg"), kind === "link" ? "Sending…" : kind === "sign" ? "Pairing…" : "Signing in…");
  try {
    const code = $("w-aid-code").value;
    if (kind === "link") {
      const r = await api("id.link_answer", { qr: code, send: true });
      msg($("w-aid-msg"), `Sent: ${r.tag ? "@" + r.tag : "your account"} opens in the browser on ${r.host}.`, "ok");
    } else if (kind === "sign") {
      askNotePermission(); // from this click: its requests can then show as system notifications
      const r = await api("id.sign_pair", { qr: code, send: true });
      msg($("w-aid-msg"), `Paired with ${r.host}. When it asks you to sign, the request shows up here.`, "ok");
      aidSites();
    } else {
      const r = await api("id.answer", { code, chain: $("w-aid-chain").value, send: true });
      msg($("w-aid-msg"), `Signed in to ${r.host}: the site's page continues by itself.`, "ok");
    }
    $("w-aid-confirm").hidden = true; $("w-aid-code").value = ""; $("w-aid-chain").hidden = false;
  } catch (e) { msg($("w-aid-msg"), e.message, "bad"); }
  finally { b.disabled = false; }
});

// The camera: this device's (desktop, laptop, or a phone opening this window over the home network).
let aidStream = null, aidScanning = false, aidJsqr = null;
function aidCamStop() { aidScanning = false; if (aidStream) aidStream.getTracks().forEach((t) => t.stop()); aidStream = null; $("aid-cam").hidden = true; }
function aidLoadJsqr() {
  return aidJsqr || (aidJsqr = new Promise((ok, no) => { const s = document.createElement("script"); s.src = "jsqr.js"; s.onload = () => ok(window.jsQR); s.onerror = () => no(new Error("the QR reader didn't load")); document.head.append(s); }));
}
$("aid-cam-stop").addEventListener("click", aidCamStop);
$("w-aid-scan").addEventListener("click", async () => {
  msg($("w-aid-msg"), ""); aidScreenStop();
  if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) { msg($("w-aid-msg"), "This window can't use a camera here: paste the code instead (a camera needs https or this computer's own address).", "bad"); return; }
  try {
    aidStream = await navigator.mediaDevices.getUserMedia({ video: { facingMode: "environment" }, audio: false });
  } catch (e) { msg($("w-aid-msg"), "The camera wasn't allowed or isn't there: " + (e.message || e.name), "bad"); return; }
  const v = $("aid-video"); v.srcObject = aidStream; $("aid-cam").hidden = false; await v.play().catch(() => {});
  const detector = "BarcodeDetector" in window ? new window.BarcodeDetector({ formats: ["qr_code"] }) : null;
  const decode = detector ? null : await aidLoadJsqr().catch(() => null);
  const canvas = document.createElement("canvas"), ctx = canvas.getContext("2d", { willReadFrequently: true });
  aidScanning = true;
  const tick = async () => {
    if (!aidScanning) return;
    let text = "";
    try {
      if (v.videoWidth) {
        if (detector) { const got = await detector.detect(v); text = got[0] ? got[0].rawValue : ""; }
        else if (decode) { canvas.width = v.videoWidth; canvas.height = v.videoHeight; ctx.drawImage(v, 0, 0); const img = ctx.getImageData(0, 0, canvas.width, canvas.height); const got = decode(img.data, img.width, img.height); text = got ? got.data : ""; }
      }
    } catch (e) { /* the next frame */ }
    if (aidIsCode(text)) { aidCamStop(); aidUse(text); return; }
    setTimeout(tick, 250);
  };
  tick();
});

// From the screen: a code shown on this same device (a site open in a browser beside this app). The screen (or a
// window) the person picks in the system's share dialog is read a few times a second, at full size so a small code
// on a big screen still reads; nothing is kept or sent, and sharing stops as soon as a code is found. Where this
// window can't share a screen (some desktop webviews, phones), a screenshot works the same: picked, or pasted.
const aidIsCode = (t) => /^(digiid|arcadelink|arcadesign):\/\//i.test(String(t || "").trim());
function aidUse(text) { $("w-aid-code").value = String(text).trim(); $("w-aid-code").dispatchEvent(new Event("input")); $("w-aid-check").click(); }
async function aidReader() {
  try {
    if ("BarcodeDetector" in window && (await window.BarcodeDetector.getSupportedFormats()).includes("qr_code")) {
      const det = new window.BarcodeDetector({ formats: ["qr_code"] });
      return async (src) => { const got = await det.detect(src); const hit = got.find((g) => aidIsCode(g.rawValue)) || got[0]; return hit ? hit.rawValue : ""; };
    }
  } catch (e) { /* jsQR below */ }
  const decode = await aidLoadJsqr();
  const canvas = document.createElement("canvas"), ctx = canvas.getContext("2d", { willReadFrequently: true });
  return async (src) => {
    const w = src.videoWidth || src.width, hh = src.videoHeight || src.height;
    if (!w || !hh) return "";
    const k = Math.min(1, 2560 / Math.max(w, hh));
    canvas.width = Math.round(w * k); canvas.height = Math.round(hh * k);
    ctx.drawImage(src, 0, 0, canvas.width, canvas.height);
    const img = ctx.getImageData(0, 0, canvas.width, canvas.height);
    const got = decode(img.data, img.width, img.height, { inversionAttempts: "attemptBoth" });
    return got ? got.data : "";
  };
}
async function aidFromImage(file) {
  if (!file) return;
  msg($("w-aid-msg"), "Reading the screenshot…");
  try {
    const read = await aidReader(), text = await read(await createImageBitmap(file));
    if (aidIsCode(text)) { msg($("w-aid-msg"), ""); aidUse(text); }
    else msg($("w-aid-msg"), text ? "That QR code isn't an ARCADE ID or Digi-ID code." : "No QR code found in that picture. Take the screenshot with the whole code showing.", "bad");
  } catch (e) { msg($("w-aid-msg"), e.message || String(e), "bad"); }
}
let aidShare = null;
function aidScreenStop() { if (aidShare) aidShare.getTracks().forEach((t) => t.stop()); aidShare = null; $("aid-screen").hidden = true; }
$("aid-screen-stop").addEventListener("click", aidScreenStop);
$("w-aid-shot").addEventListener("change", () => { const f = $("w-aid-shot").files[0]; $("w-aid-shot").value = ""; aidFromImage(f); });
$("w-aid-code").addEventListener("paste", (e) => {
  const f = [...(e.clipboardData ? e.clipboardData.files : [])].find((x) => x.type.startsWith("image/"));
  if (f) { e.preventDefault(); aidFromImage(f); }
});
$("w-aid-screen").addEventListener("click", async () => {
  msg($("w-aid-msg"), ""); aidCamStop(); aidScreenStop();
  const md = navigator.mediaDevices;
  if (!md || !md.getDisplayMedia) { msg($("w-aid-msg"), "This window can't share the screen here: pick a screenshot of the code instead, or paste one (Ctrl+V) into the code box."); $("w-aid-shot").click(); return; }
  try { aidShare = await md.getDisplayMedia({ video: { frameRate: { max: 5 } }, audio: false }); }
  catch (e) {
    if (e && e.name === "NotAllowedError") { msg($("w-aid-msg"), "Screen sharing was cancelled. You can also pick a screenshot of the code, or paste one (Ctrl+V) into the code box."); return; }
    msg($("w-aid-msg"), "This window can't share the screen here: pick a screenshot of the code instead, or paste one (Ctrl+V) into the code box."); $("w-aid-shot").click(); return;
  }
  const share = aidShare, v = document.createElement("video");
  v.muted = true; v.playsInline = true; v.srcObject = share; await v.play().catch(() => {});
  share.getVideoTracks()[0].addEventListener("ended", () => { if (aidShare === share) aidScreenStop(); });
  $("aid-screen").hidden = false;
  let read;
  try { read = await aidReader(); } catch (e) { aidScreenStop(); msg($("w-aid-msg"), e.message || String(e), "bad"); return; }
  const until = Date.now() + 120000;
  const tick = async () => {
    if (aidShare !== share) return;
    if (Date.now() > until) { aidScreenStop(); msg($("w-aid-msg"), "No code found on the shared screen. Make sure the site's QR code is showing, then try again.", "bad"); return; }
    let text = "";
    try { if (v.videoWidth) text = await read(v); } catch (e) { /* the next frame */ }
    if (aidIsCode(text)) { aidScreenStop(); aidUse(text); return; }
    setTimeout(tick, 400);
  };
  tick();
});

// What paired sites ask: one card each, with what it does, and Sign / Refuse.
const aidShown = new Set();
// One PSBT's lines: what it spends and returns, any inscription, every output, the coins it signs.
// A trust colour (sitesign.rs): green = every signed coin checked unspent on that chain here, yellow = this arcade
// can't read Dogecoin (old sites: said, still signable; any other chain it can't read is refused before a card is
// made), red = a coin not found there (Dogecoin, old sites).
function aidCaution(c) {
  if (!c || !c.note || c.level === "green") return [];
  return [h("div", { class: "msg caution " + c.level + (c.level === "red" ? " bad" : ""), role: "alert" }, (c.level === "red" ? "⚠ " : "") + c.note)];
}
// What a transaction says besides its payments (arcaded txsays.rs): a ledger message, a name's record, data. Red gives
// something away, yellow is worth a look, the rest is information.
function aidSays(list) {
  return (list || []).map((s) => s.level === "red" || s.level === "yellow" ? aidCaution({ level: s.level, note: s.text })[0] : h("div", { class: "aid-sub" }, s.text));
}
function aidPsbtLines(r, unit, inBatch) {
  const body = [];
  if (!inBatch) body.push(...aidCaution(r.caution));
  body.push(...aidSays(r.says));
  const amt = (k) => aidAmt(k, r.unit || unit);
  if (r.label) body.push(h("div", { class: "aid-sub" }, `The site calls it: “${r.label}”`));
  const net = Number(r.to_you || 0) - Number(r.from_you || 0);
  body.push(h("div", {}, `Spends ${amt(r.from_you)} of your coins; ${amt(r.to_you)} comes back to you; fee ${r.fee == null ? "unknown (not every coin's transaction is given)" : amt(r.fee)}. You ${net < 0 ? "pay " + amt(-net) : "receive " + amt(net)} in all.`));
  if (r.listing) body.push(h("div", { class: "aid-sub" }, "The fee is up to whoever completes it."));
  if (r.inscriptions) body.push(h("div", { class: "msg bad" }, `${r.inscriptions} of the coins you sign carries an inscription (or no arcade could tell it doesn't). Only go on if this is meant to move or list it: a name or Doginal sent by mistake can't be taken back.`));
  const rows = r.outputs.map((o) => h("tr", {}, h("td", {}, String(o.index)), h("td", { class: "mono" }, o.to + (o.mine ? " (you)" : "") + (o.held === false ? " (can be changed)" : "")), h("td", { class: "num" }, amt(o.value))));
  body.push(h("table", { class: "aid-outs" }, h("thead", {}, h("tr", {}, h("th", {}, "#"), h("th", {}, "Pays to"), h("th", { class: "num" }, "Amount"))), h("tbody", {}, rows)));
  const signs = r.inputs.filter((i) => i.sign).map((i) => `#${i.index} ${amt(i.value)} (${i.hash_type})`).join(", ");
  body.push(h("div", { class: "aid-sub" }, `Signs your coin${r.inputs.filter((i) => i.sign).length === 1 ? "" : "s"} ${signs}.${r.finalize ? "" : " The site finishes the transaction."}`));
  r.inputs.filter((i) => i.reveal).forEach((i) => body.push(h("div", { class: "aid-sub" }, `Input #${i.index} reveals an inscription you committed: its coin is locked to your key (D:// style); the site writes the inscription itself.`)));
  return body;
}
function aidCard(r) {
  const amt = (k) => aidAmt(k, r.unit);
  const on = r.kind === "addresses" ? "" : r.chain !== "doge" ? ` with its ${r.chain_name || r.chain} key (${r.address})` : "";
  const head = h("div", { class: "aid-req-head" }, h("b", {}, r.site), ` asks ${r.account ? "@" + r.account : "this account"} to sign${on}`);
  const body = [];
  if (r.kind === "message") {
    if (r.label) body.push(h("div", { class: "aid-sub" }, `The site calls it: “${r.label}”`));
    body.push(h("div", { class: "aid-sub" }, "A message (it proves you hold this address; it moves no coins):"), h("pre", { class: "aid-msgtext" }, r.message));
    if (r.form === "bound") body.push(h("div", { class: "aid-sub" }, `Signed as below, with ${r.chain_name || r.chain}'s message prefix: it names ${r.site} and ${r.chain}, so it can't be used on another site or chain.`), h("pre", { class: "aid-msgtext" }, r.signed_text));
    else body.push(h("div", { class: "msg caution yellow", role: "alert" }, `Legacy form${r.form === "legacy-old-site" ? " (an older site)" : " (the site asked for it)"}: the message alone, not tied to ${r.site} or to ${r.chain_name || r.chain}. Another site that asks for the same text could reuse this signature.`));
  } else if (r.kind === "addresses") {
    if (r.label) body.push(h("div", { class: "aid-sub" }, `The site calls it: “${r.label}”`));
    body.push(h("div", { class: "aid-sub" }, "It asks for your address on more chains (each chain's own wallet address; it moves no coins and signs nothing):"));
    body.push(h("ul", {}, (r.chains || []).map((c) => h("li", { class: "mono" }, `${c.name}: ${c.address}`))));
  } else if (r.kind === "psbts") {
    body.push(...aidCaution(r.caution), ...aidSays(r.says));
    const net = Number(r.to_you || 0) - Number(r.from_you || 0);
    body.push(h("div", {}, `${r.items.length} transactions, signed together with one yes. In all: spends ${amt(r.from_you)} of your coins; ${amt(r.to_you)} comes back to you; fees ${r.fee == null ? "unknown" : amt(r.fee)}. You ${net < 0 ? "pay " + amt(-net) : "receive " + amt(net)} in all.`));
    if (Number(r.alone || 0) > Math.max(0, -net)) body.push(h("div", { class: "msg caution red bad", role: "alert" }, `⚠ Each of these stands on its own: the site can use some and leave the others out. If it uses only the ones that cost you, you pay ${amt(r.alone)}.`));
    if (r.inscriptions) body.push(h("div", { class: "msg bad" }, `${r.inscriptions} of the coins you sign carry an inscription. Only go on if these are meant to move or be listed.`));
    r.items.forEach((it, n) => body.push(h("details", { class: "aid-item" }, h("summary", {}, `${n + 1}. ${it.label || "Transaction " + (n + 1)}${it.inscriptions ? " · inscription" : ""}`), aidPsbtLines(it, r.unit, true))));
  } else {
    body.push(...aidPsbtLines(r, r.unit));
  }
  const out = h("p", { class: "msg" });
  // The panel opens by itself when a site asks: a click already on its way isn't an answer to it.
  let quiet = performance.now() + 1000;
  const go = (ok) => async (ev) => {
    if (ok && performance.now() < quiet) { quiet = performance.now() + 1000; return; }
    ev.target.disabled = true;
    try { await api("id.sign_decide", { id: r.id, ok }); msg(out, ok ? "Signed and sent to the site." : "Refused: the site was told no.", ok ? "ok" : ""); setTimeout(aidPending, 1500); }
    catch (e) { msg(out, e.message, "bad"); ev.target.disabled = false; }
  };
  return h("div", { class: "aid-req warn" }, head, body, h("div", { class: "row" }, h("button", { class: "primary", onclick: go(true) }, r.kind === "addresses" ? "Share" : "Sign"), h("button", { onclick: go(false) }, "Refuse")), out);
}
async function aidPending() {
  let list = [];
  try { list = await api("id.sign_pending"); } catch (e) { return; }
  $("w-aid-dot").hidden = !list.length;
  const box = $("aid-pending");
  const ids = list.map((r) => r.id).join(",");
  if (box.dataset.ids !== ids) { box.dataset.ids = ids; box.replaceChildren(...list.map(aidCard)); }
  // A new request opens the ARCADE ID panel by itself, on the Wallet tab (the panel lives there), with a notice in
  // the corner and a system notification, so it's seen from any tab or window.
  const fresh = list.filter((r) => !aidShown.has(r.id));
  const wtab = document.querySelector('nav button[data-tab="wallet"]');
  if (wtab) { let d = wtab.querySelector(".nav-dot"); if (list.length && !d) wtab.append(h("span", { class: "nav-dot", title: "A site asks you to sign" })); else if (!list.length && d) d.remove(); }
  if (fresh.length) {
    list.forEach((r) => aidShown.add(r.id));
    const what = fresh.length === 1 ? `${fresh[0].site || "A site"} asks you to sign` : `${fresh.length} signatures wait for you`;
    const review = () => { askNotePermission(); if (wtab && !wtab.classList.contains("on")) wtab.click(); if (aidAsWindow() && W.tab !== "functions") aidOpen(true); };
    toast(`${what}. Nothing is signed until you approve it.`, { stay: true, actions: [["Review", review]] });
    systemNote(`${what}: open the Arcade to approve or refuse.`);
    if (wtab && wtab.classList.contains("on") && $("aid-modal").hidden && W.tab !== "functions") aidOpen(true);
  }
}
async function aidSites() {
  let list = [];
  try { list = await api("id.sign_sites"); } catch (e) { return; }
  const box = $("aid-sites");
  if (!list.length) { box.replaceChildren("None yet."); return; }
  box.replaceChildren(...list.map((s) => h("div", { class: "row" }, h("span", {}, `${s.host} · ${s.tag ? "@" + s.tag : s.address}`),
    h("button", { class: "small", onclick: async () => { await api("id.sign_forget", { id: s.id }).catch(() => {}); aidSites(); } }, "Unpair"))));
}
// A digiid:// code is answered with the DigiByte key unless the person picks another (Digi-ID sites check a DigiByte
// signature: id.answer's default). The default coin is for this arcade's own codes (arcadesign://, arcadelink://),
// which name their keys themselves; it is never put in this picker.
// In the browser layout (rs.js) the wallet is a panel on the right that scrolls by itself, and WebKitGTK cuts a window
// opened from inside it off at the panel's edge (in a full-screen window none of it showed, only the panel greyed).
// There the window goes on the page itself, over everything. Clicking ARCADE ID opens it inside the panel instead,
// under the balance, at the panel's width; a sign request (`asWindow`) opens the window, so the site's name, the
// total and Sign are in view together. (When ARCADE ID is already open in the panel, the request is added there, and
// Review in its notice opens the window.)
const aidRs = () => document.documentElement.classList.contains("rs");
function aidInPane() { return aidRs() && $("wallet").classList.contains("rs-drawer") && !$("w-main").hidden; }
function aidOpen(asWindow) {
  const m = $("aid-modal"), pane = !asWindow && aidInPane();
  $("aid-slot").append($("aid-panel")); $("aid-home-h").hidden = true;
  if (!pane) document.dispatchEvent(new Event("arcade-id-window"));
  m.classList.toggle("aid-inpane", pane);
  if (pane) document.querySelector("#w-main .wl-hero").after(m);
  else if (aidRs()) document.body.append(m);
  else $("wallet").prepend(m);
  m.hidden = false; document.documentElement.classList.toggle("aid-up", !pane); aidSites();
  if (pane) m.scrollIntoView({ block: "nearest" });
}
function aidClose() { aidCamStop(); aidScreenStop(); $("aid-home").append($("aid-panel")); $("aid-home-h").hidden = false; $("aid-modal").hidden = true; document.documentElement.classList.remove("aid-up"); }
// (Shown as the window, or not at all: a sign request is to be seen whole, so it isn't put back in the panel.)
const aidAsWindow = () => $("aid-modal").hidden || $("aid-modal").classList.contains("aid-inpane");
$("w-aid-open").addEventListener("click", () => { askNotePermission(); if (!$("aid-modal").hidden) aidClose(); else aidOpen(); });
$("aid-close").addEventListener("click", aidClose);
$("aid-modal").addEventListener("click", (e) => { if (e.target === $("aid-modal")) aidClose(); });
setInterval(aidPending, 3000);
aidPending();

// A swap that ends (the arcade's "swaps" events, swaps.rs done_event): a notice in the corner and a system
// notification, whatever app made the swap. Before, a finished swap only left the app's running list, with no word
// anywhere (2026-12-07: a DD/PEP test trade). Only swaps that end while this window is open: the first ask starts
// from now (events.since with no cursor).
let swapCursor = null;
async function swapNotes() {
  let r;
  try { r = await api("events.since", swapCursor ? { cursor: swapCursor, kinds: "swaps" } : { kinds: "swaps" }); } catch (e) { return; }
  if (swapCursor) for (const e of r.events || []) {
    const text = e.text.charAt(0).toUpperCase() + e.text.slice(1) + ".";
    toast(text, { kind: e.text.startsWith("swap done") ? "ok" : e.text.startsWith("swap refunded") ? "" : "bad", stay: true });
    systemNote(text);
  }
  if (r.next) swapCursor = r.next;
}
setInterval(swapNotes, 5000);
swapNotes();

$("w-signin").addEventListener("click", async () => {
  const b = $("w-signin");
  b.disabled = true; msg($("w-msg"), "Finding the arcade that holds your account and opening it (this takes a few seconds)…");
  const run = async (paths) => {
    const r = await api("account.signin", { tag: $("w-stag").value, password: $("w-spw").value, paths });
    $("w-spw").value = "";
    const im = r.imports || {}, mb = r.mailbox || {};
    const bits = [`signed in as @${r.account.tag} from ${r.account.from}`];
    bits.push(im.error ? `imported wallets: ${im.error}` : `${im.brought || 0} imported wallet${im.brought === 1 ? "" : "s"}${(im.failed || []).length ? `, ${im.failed.length} not brought` : ""}`);
    bits.push(mb.error ? `mailbox: ${mb.error}` : `${mb.groups || 0} groups, ${mb.book || 0} contacts, ${mb.blocked || 0} blocked`);
    msg($("w-msg"), bits.join(" · "), im.error || mb.error ? "" : "ok");
    $("w-signin-box").open = false;
    refresh();
  };
  try { await run(""); } catch (e) { if (!askPaths($("w-msg"), e, run)) msg($("w-msg"), e.message, "bad"); }
  finally { b.disabled = false; }
});

// The wallet picker; its last entry opens the import panel.
const showPanel = (id) => { for (const p of ["w-send-panel", "w-recv-panel", "w-imp-panel"]) $(p).hidden = p === id ? !$(p).hidden : true; };
$("w-pick").addEventListener("change", () => {
  const v = $("w-pick").value;
  if (v === "+import") { $("w-pick").value = W.sel; $("w-imp-panel").hidden = false; $("w-send-panel").hidden = $("w-recv-panel").hidden = true; $("w-isecret").focus(); return; }
  W.sel = v; $("w-confirm").hidden = true; pendingSend = null; msg($("w-send-msg"), "");
  drawCard(picked()); refreshWallet();
});
// The address type: remembered per chain by the arcade (so the desktop app and the browser agree).
$("w-kind").addEventListener("change", async () => {
  const ch = picked(), kind = $("w-kind").value;
  $("w-confirm").hidden = true; pendingSend = null; msg($("w-send-msg"), "");
  try { await api("wallet.addr_kind", { chain: ch.key, kind }); } catch (e) { msg($("w-msg"), e.message, "bad"); }
  W.viewKey = ""; refreshWallet();
});
$("w-imp-cancel").addEventListener("click", () => { $("w-imp-panel").hidden = true; $("w-isecret").value = ""; });
$("w-import").addEventListener("click", async () => {
  const run = async (paths) => {
    const r = await api("wallet.import", { chain: picked().key, secret: $("w-isecret").value, addr_kind: $("w-ikind").value, name: $("w-iname").value, paths });
    $("w-isecret").value = ""; $("w-iname").value = ""; $("w-imp-panel").hidden = true;
    W.sel = "imp:" + r.wallet.address;
    msg($("w-msg"), r.imported ? `Imported ${r.wallet.address}.` : `${r.wallet.address} was already here.`, "ok");
    refreshWallet();
  };
  try { await run(""); } catch (e) { if (!askPaths($("w-msg"), e, run)) msg($("w-msg"), e.message, "bad"); }
});
$("w-forget").addEventListener("click", async () => {
  const b = $("w-forget"), w = cur();
  if (!w || w.own) return;
  if (b.dataset.sure !== "1") { b.dataset.sure = "1"; b.textContent = "Remove: sure? Its key is deleted here"; setTimeout(() => { b.dataset.sure = ""; b.textContent = "Remove this wallet"; }, 5000); return; }
  b.dataset.sure = ""; b.textContent = "Remove this wallet";
  try { await api("wallet.import_remove", { chain: picked().key, address: w.address }); W.sel = null; msg($("w-msg"), `Forgot ${w.address} and its key.`, "ok"); refreshWallet(); }
  catch (e) { msg($("w-msg"), e.message, "bad"); }
});
$("w-copy").addEventListener("click", (e) => copyText($("w-addr").textContent, e.target));
$("w-btn-send").addEventListener("click", () => { showPanel("w-send-panel"); if (!$("w-send-panel").hidden) $("w-to").focus(); });
// The address book under the box: contacts and everyone on ARCADE, their address on the coin being sent (common.js).
attachBook($("w-to"), () => picked().key);
$("w-btn-recv").addEventListener("click", () => showPanel("w-recv-panel"));
// The × on the Send box (common.js closable boxes): a send waiting for its Yes is dropped with it.
$("w-send-panel").addEventListener("box:closed", () => { $("w-confirm").hidden = true; pendingSend = null; msg($("w-send-msg"), ""); DM.reset(); });
$("w-asset").addEventListener("change", () => { assetChanged(); $("w-confirm").hidden = true; pendingSend = null; });
$("w-allkinds").addEventListener("change", () => { $("w-confirm").hidden = true; pendingSend = null; });
document.querySelectorAll(".wl-tabs button").forEach((b) => b.addEventListener("click", () => { W.tab = b.dataset.wt; drawPane(picked()); }));

// Send: review first (fee, and a warning when the address could be meant for another chain),
// then send. The coin goes from the wallet picked; DigiDollar from this arcade's DigiByte key.
let pendingSend = null;
const toSats = (t) => {
  const m = String(t).trim().match(/^(\d+)(?:\.(\d{1,8}))?$/);
  if (!m) return null;
  return Number(m[1]) * 1e8 + Number((m[2] || "").padEnd(8, "0"));
};
$("w-review").addEventListener("click", async () => {
  const ch = picked(), w = cur(), sm = $("w-send-msg");
  if ($("w-asset").value.startsWith("dune:")) { await reviewDune(ch, sm); return; }
  // A plain @name held by different people on several chains: which one (tags per chain).
  const to = await pickTag($("w-to").value.trim());
  if (to === null) return;
  if (to !== $("w-to").value.trim()) $("w-to").value = to;
  if ($("w-asset").value === "dd") {
    const m = $("w-amt").value.trim().match(/^(\d+)(?:\.(\d{1,2}))?$/);
    if (!m) { msg(sm, "Enter dollars, for example 12.50", "bad"); return; }
    const cents = Number(m[1]) * 100 + Number((m[2] || "").padEnd(2, "0"));
    try {
      const r = await api("dd.send", { chain: ch.key, to, cents, send: false });
      pendingSend = { cmd: "dd.send", args: { chain: ch.key, to, cents } };
      $("w-confirm-text").replaceChildren(
        h("div", {}, `Send ${usd(r.cents)} DigiDollar to ${r.to}`),
        h("div", { class: "s" }, `network fee ${coins(r.fee, ch.key)}${r.change_cents ? ` · ${usd(r.change_cents)} back to you` : ""}`));
      $("w-confirm").hidden = false; msg(sm, "");
    } catch (e) { msg(sm, e.message, "bad"); }
    return;
  }
  const asset = $("w-asset").value;
  if (asset.startsWith("ord:")) {
    const inscription = asset.slice(4);
    try {
      const r = await api("ord.send", { chain: ch.key, inscription, to, send: false });
      pendingSend = { cmd: "ord.send", args: { chain: ch.key, inscription, to } };
      $("w-confirm-text").replaceChildren(
        h("div", {}, `Send ${W.ordPick ? (W.ordPick.label || "inscription #" + num(W.ordPick.n)) : "inscription " + r.inscription} to ${r.to}`),
        h("div", { class: "s" }, `its coin (${coins(r.value, ch.key)}) goes with it · network fee ${coins(r.fee, ch.key)}${r.kind_label && r.kind !== "legacy" ? ` · from your ${r.kind_label} address` : ""}`),
        // (On Dogecoin: when nobody could check the coin for dunes, which would go with it. docs/DUNES.md)
        cautionLine(r.caution));
      $("w-confirm").hidden = false; msg(sm, "");
    } catch (e) { msg(sm, e.message, "bad"); }
    return;
  }
  if (asset.startsWith("li:")) {
    const inscription = asset.slice(3);
    try {
      const r = await api("linsc.send", { chain: ch.key, inscription, to, send: false });
      pendingSend = { cmd: "linsc.send", args: { chain: ch.key, inscription, to } };
      $("w-confirm-text").replaceChildren(
        h("div", {}, `Send arcade inscription ${W.linsPick ? "#" + num(W.linsPick.n) : inscription} to ${r.to}`),
        h("div", { class: "s" }, `fee ${coins(r.fee, ch.key)}`));
      $("w-confirm").hidden = false; msg(sm, "");
    } catch (e) { msg(sm, e.message, "bad"); }
    return;
  }
  if (asset.startsWith("t20:")) {
    // PRC-20 / DRC-20: a transfer note to this wallet's address, then its coin to the recipient.
    const tick = asset.slice(4), amount = $("w-amt").value.trim();
    try {
      // The tokens shown are the shown address's: the note goes to it, and its coin leaves from it.
      const w = cur(), from = w && w.own ? w.address : undefined;
      const r = await api("token20.send", { chain: ch.key, tick, amount, to, from, send: false });
      pendingSend = { cmd: "token20.send", args: { chain: ch.key, tick, amount, to, from } };
      $("w-confirm-text").replaceChildren(
        h("div", {}, `Send ${r.amount} ${r.tick} to ${r.to}`),
        h("div", { class: "s" }, `about ${coins(r.cost, ch.key)} in fees and postage · two steps: ${r.steps}`));
      $("w-confirm").hidden = false; msg(sm, "");
    } catch (e) { msg(sm, e.message, "bad"); }
    return;
  }
  if (asset.startsWith("lt:")) {
    // An arcade token: one transaction on the home chain or the ARCADE chain.
    const t = (W.tokens.ledger_tokens || []).find((x) => `lt:${x.propertyid}` === asset);
    const amt = $("w-amt").value.trim();
    const units = t && t.divisible ? toSats(amt) : (/^\d+$/.test(amt) ? Number(amt) : null);
    if (!units) { msg(sm, t && t.divisible ? "Enter an amount, for example 12.5" : "This token comes in whole units: enter a whole number", "bad"); return; }
    try {
      const r = await api("token.send", { chain: ch.key, propertyid: t.propertyid, units, to, send: false });
      pendingSend = { cmd: "token.send", args: { chain: ch.key, propertyid: t.propertyid, units, to } };
      $("w-confirm-text").replaceChildren(
        h("div", {}, `Send ${amt} ${t.name || "of arcade token #" + t.propertyid} to ${to}`),
        h("div", { class: "s" }, `fee ${coins(r.fee, ch.key)}`));
      $("w-confirm").hidden = false; msg(sm, "");
    } catch (e) { msg(sm, e.message, "bad"); }
    return;
  }
  const sats = toSats($("w-amt").value);
  if (!sats) { msg(sm, "Enter an amount, for example 12.5", "bad"); return; }
  // A DigiByte D... address is also a Dogecoin address: say so before anything else.
  const dogeLike = ch.key === "dgb" && /^D[1-9A-HJ-NP-Za-km-z]{25,34}$/.test(to);
  try {
    const args = { chain: ch.key, to, amount: sats, from: w.address };
    if (w.own && w.akind && w.kinds.length > 1) Object.assign(args, { kind: w.akind.id, all_kinds: $("w-allkinds").checked });
    // Coin control (coinctl.js): exactly the coins ticked.
    const pick = typeof ccPicked === "function" ? ccPicked() : null;
    if (pick) args.coins = pick;
    const r = await api("wallet.send", { ...args, send: false });
    // Sent only as shown: to this address, for this fee (a twentieth more at most, as a rebuilt one's size may differ a little).
    pendingSend = { cmd: "wallet.send", args: { ...args, expect_to: r.to, max_fee: Math.ceil(r.fee * 1.05) } };
    const spent = r.kinds_spent || [];
    $("w-confirm-text").replaceChildren(
      h("div", {}, `Pay ${coins(r.amount, ch.key)} to ${r.to}`),
      h("div", { class: "s" }, `fee ${coins(r.fee, ch.key)} · ${r.vsize || r.size} bytes · from ${r.from}${r.kind_label ? ` (${r.kind_label})` : ""}`),
      spent.length > 1 || (spent.length === 1 && spent[0] !== r.kind_label) ? h("div", { class: "s" }, `spends coins of your ${spent.join(", ")} address${spent.length > 1 ? "es" : ""}; change to your ${r.kind_label} address`) : null,
      r.picked ? h("div", { class: "s" }, `spends the ${r.inputs} coin${r.inputs === 1 ? "" : "s"} you picked, and no other`) : null,
      r.warning ? h("p", { class: "msg bad" }, r.warning) : null,
      cautionLine(r.caution));
    $("w-confirm").hidden = false;
    msg(sm, "");
  } catch (e) {
    // "not enough coins: have X, need Y" in satoshis -> in the coin.
    const m = e.message.match(/have (\d+), need (\d+)/);
    // The wallet's balance not known here: the coins it could read were too few, which isn't "you have too little".
    const unk = !balKnown(w) || /can't tell your whole balance/.test(e.message);
    const text = !m ? e.message
      : unk ? `Can't tell whether you have enough ${TICKERS[ch.key] || "coins"}: this arcade reads only ${coins(+m[1], ch.key)} of yours now, and this needs ${coins(+m[2], ch.key)} (the amount and its fee). ${balWhy(w, ch.name)}`
      : `Not enough ${TICKERS[ch.key] || "coins"}: you have ${coins(+m[1], ch.key)}, this needs ${coins(+m[2], ch.key)} (the amount and its fee).`;
    // (Coins the arcades lending the chain disagree about are left out: said beside the figure.)
    const left = m && (e.message.match(/\d+ of this wallet's coins left out:[^)]*/) || [])[0];
    msg(sm, text + (left ? ` ${left}.` : "") + (dogeLike ? " Also: D... addresses look the same on DigiByte and Dogecoin, so make sure whoever you're paying uses DigiByte." : ""), "bad");
  }
});
// How well what a send relies on is backed, said before Send (crate ordsafe / shares::Trust): yellow when one
// arcade alone vouched, grey when none could, red when arcades disagree. Green says nothing.
function cautionLine(c) {
  if (!c || !c.note || c.level === "green") return null;
  return h("p", { class: "caution " + c.level, role: "alert" }, c.note);
}
$("w-cancel").addEventListener("click", () => { pendingSend = null; $("w-confirm").hidden = true; });
$("w-sendnow").addEventListener("click", async () => {
  if (!pendingSend) return;
  const b = $("w-sendnow"); b.disabled = true;
  // One press or many: what is shown is signed once, and the first answer comes back again.
  pendingSend.args.client_ref = pendingSend.args.client_ref || `ui-send-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
  try {
    const r = await api(pendingSend.cmd, { ...pendingSend.args, send: true });
    $("w-confirm").hidden = true; pendingSend = null; $("w-to").value = ""; $("w-amt").value = "";
    if (r.inscription) W.ordPick = W.linsPick = null;
    if (typeof CC === "object") { CC.picked.clear(); CC.key = ""; }
    msg($("w-send-msg"), r.id ? `Transfer note inscribed (${r.note_tx}); the tokens go once a block holds it.` : `Sent: ${r.txid}${r.fee != null && r.chain ? ` (fee ${coins(r.fee, r.chain)})` : ""}`, "ok");
    W.viewAt = 0; W.ddAt = 0; refreshWallet();
  } catch (e) {
    // Not as shown any more, signed already, or maybe out all the same: what was shown goes, so another press can't
    // send it twice; Send makes a new one to look at.
    if (/nothing was sent\. Look at it again|may have gone out|no lender took|already signed/i.test(e.message)) { pendingSend = null; $("w-confirm").hidden = true; W.viewAt = 0; refreshWallet(); }
    msg($("w-send-msg"), e.message, "bad");
  }
  finally { b.disabled = false; }
});

// Mining
$("m-start").addEventListener("click", async () => { try { await api("mine.start"); refresh(); } catch (e) { alert(e.message); } });
$("m-stop").addEventListener("click", async () => { await api("mine.stop"); refresh(); });
$("k-start").addEventListener("click", async () => { try { await api("stake.set", { on: true }); refresh(); } catch (e) { alert(e.message); } });
$("k-stop").addEventListener("click", async () => { await api("stake.set", { on: false }); refresh(); });
$("k-recheck").addEventListener("click", async () => { await api("stake.check"); refresh(); });

refresh();
setInterval(refresh, 4000);

// Open a tab from the address (#explorer, #chains, ...), e.g. from a link or a shortcut.
(() => {
  const t = (location.hash || "").slice(1).split("/")[0];
  const b = t && document.querySelector(`nav button[data-tab="${t}"]`);
  if (b) b.click();
})();

// Faucets for the coin shown (faucet.offers / faucet.claim, crate::opfaucet): other arcades' operators offering it, each
// with its amount, how often one user may claim, and a Claim button that pays to the address shown above. Asked again at
// most every 30 s (the wallet redraws more often). The section is always there under Receive, and says so when no one
// offers this coin, when it can't be claimed into the wallet shown, or when the list can't be had.
async function refreshFaucets(force) {
  const box = $("w-fc");
  if (!box || $("w-recv-panel").hidden) return;
  // The coin's name comes from the coin picked now, not from the last card drawn: W.chain changes before the new
  // card (and its address) is drawn, which can take a while when the keys are slow to answer.
  const chain = W.chain, p = picked();
  const name = (p && p.key === chain && p.name) || (W.recvChain === chain && W.recvCoin) || "this coin";
  const say = (text, cls) => { W.fcShown = null; box.replaceChildren(h("h3", {}, `Faucets for ${name}`), h("p", { class: cls || "note" }, text)); };
  // Until this coin's card is drawn, the address held is the last coin's: wait for it (drawCard asks again).
  if (W.recvChain !== chain) { W.fcChain = null; return say("Looking for arcades offering a faucet…"); }
  if (!W.recvAddr) { W.fcChain = null; return say("Faucets pay to this arcade's own wallet: pick it in the wallet list above to claim."); }
  const addr = W.recvAddr;
  if (!force && W.fcChain === chain && Date.now() - (W.fcAt || 0) < 30000) return;
  if (W.fcChain !== chain) say("Looking for arcades offering a faucet…");
  W.fcChain = chain; W.fcAt = Date.now();
  let r = null, err = "";
  try { r = await api("faucet.offers", { chain }); } catch (e) { err = e.message || String(e); }
  // A late answer for another coin or another wallet (picked while this was out) draws nothing.
  if (chain !== W.chain || addr !== W.recvAddr) return;
  if (!r) {
    W.fcAt = 0;
    const text = `Faucets can't be listed right now: ${err || "no answer"}.`;
    // A list already shown for this coin and address stays (a claim may be answering in it): the error goes above it.
    if (W.fcShown === chain + " " + addr && box.querySelector("h3")) {
      const old = box.querySelector(".fc-err");
      const p2 = h("p", { class: "note warn fc-err" }, text);
      if (old) old.replaceWith(p2); else box.querySelector("h3").after(p2);
      return;
    }
    return say(text, "note warn");
  }
  const rows = (r.offers || []).filter((o) => !o.own);
  const coin = (o, sat) => `${(sat / 1e8).toLocaleString(undefined, { maximumFractionDigits: 8 })} ${o.unit}`;
  const wait = (s) => s % 86400 === 0 ? `${s / 86400} day${s === 86400 ? "" : "s"}` : s % 3600 === 0 ? `${s / 3600} hour${s === 3600 ? "" : "s"}` : `${Math.ceil(s / 60)} minutes`;
  const until = (t) => { const s = Math.max(0, t - Date.now() / 1000); return s < 90 ? "in a minute" : s < 5400 ? `in ${Math.ceil(s / 60)} minutes` : s < 172800 ? `in ${Math.ceil(s / 3600)} hours` : `in ${Math.ceil(s / 86400)} days`; };
  // What the faucet answered is its word: "on its way" only once this arcade sees the transaction paying the address.
  const claimed = (o, c) => c.seen ? `${coin(o, c.seen)} on its way (${c.txid.slice(0, 12)}…).`
    : `${o.by} says it sent ${coin(o, c.amount)} (${(c.txid || "").slice(0, 12)}…). Not seen on the network yet.`;
  const row = (o) => {
    const out = h("span", { class: "msg" });
    if (o.last && o.last.txid && o.last.at * 1000 > Date.now() - 86400000) out.textContent = claimed(o, o.last);
    const waiting = o.next && o.next * 1000 > Date.now();
    const empty = !o.left;
    const btn = h("button", { class: "small", disabled: waiting || empty || !r.have_handle, onclick: async () => {
      btn.disabled = true; out.textContent = "Asking…"; out.className = "msg";
      try {
        const c = await api("faucet.claim", { chain, node: o.node, address: addr });
        out.textContent = `${claimed(o, c)} Next claim ${until(c.next)}.`; out.className = c.seen ? "msg ok" : "msg";
        if (c.seen && typeof followTx === "function") followTx(chain, c.txid, `Faucet claim from ${o.by}`);
      } catch (e) { out.textContent = e.message; out.className = "msg bad"; btn.disabled = false; }
    } }, waiting ? `Next claim ${until(o.next)}` : empty ? "Empty for today" : "Claim");
    const limits = `${coin(o, o.amount)} a claim · one every ${wait(o.every)}${o.per_day ? ` · ${o.per_day} a day` : ""} · ${o.left} left today`;
    return h("div", { class: "wl-recv" }, h("span", { class: o.proven ? "lbl" : "lbl note", title: o.proven ? "" : "This arcade's operator has no @handle proven here" }, `${o.by}'s faucet`),
      h("div", {}, limits, o.note ? h("div", { class: "note" }, o.note) : null, h("div", {}, btn, " ", out)));
  };
  W.fcShown = chain + " " + addr;
  box.replaceChildren(...[h("h3", {}, `Faucets for ${rows[0] ? rows[0].name : name}`),
    !r.have_handle && rows.length ? h("p", { class: "note warn" }, "Faucets pay arcade users: claim your @handle (Wallet → Functions) to claim from them.") : null,
    rows.length && r.have_handle ? h("p", { class: "note" }, `A claim is paid to the address above. The faucet's arcade learns your @handle, your internet address and that address. Never send coins to a faucet.`) : null,
    rows.length ? null : h("p", { class: "note" }, `No one is offering claims for ${name} right now. Operators turn a faucet on in Options → Faucets.`),
    ...rows.map(row)].filter(Boolean));
}
$("w-btn-recv").addEventListener("click", () => setTimeout(() => refreshFaucets(true), 0));
