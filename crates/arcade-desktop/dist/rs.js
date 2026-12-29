// The browser layout: Arcade V1's window laid out like the Arcade Browser (rs.css).
//
// Only the frame around V1's screens is new: a tab strip, a toolbar (back, forward, reload, home, the chain picker,
// the address bar, ☆, the mesh, the wallet, ≡), a bookmarks bar, the wallet in a panel on the right, a new tab page,
// and up to four screens side by side. Every screen is V1's own, unchanged. The frame changes screens the way V1 does,
// by pressing V1's own (now hidden) buttons, nav button[data-tab], so V1 always has exactly one screen on (.on) and all
// its code works as before. A screen shown beside the one in use gets .rs-shown only (rs.css shows it); it is brought
// up to date when it's clicked, as V1 brings a screen up to date when it's opened.
//
// Web3 is V1's Browser screen: the toolbar drives its own bar (hidden), and its tabs are the gold tabs in the strip.
// A Web3 page can also be pinned beside the others: the page itself, from this arcade's server, sandboxed as V1's
// Browser shows it.
//
// Kept in this window only (localStorage "arcade.rs.*"): the tabs, split view, bookmarks bar, developer mode, and
// whether this layout is on. ≡ › "Classic V1 layout" turns it off; a button in V1's header turns it back on.
"use strict";
(() => {
  const R = document.documentElement;
  const K = "arcade.rs.";
  const ls = {
    get(k, d) { try { const v = localStorage.getItem(K + k); return v == null ? d : JSON.parse(v); } catch { return d; } },
    set(k, v) { try { localStorage.setItem(K + k, JSON.stringify(v)); } catch { /* full or private */ } },
  };
  const byId = (id) => document.getElementById(id);
  function el(tag, attrs, ...kids) {
    const e = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      if (v == null || v === false) continue;
      if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
      else if (k === "class") e.className = v;
      else e.setAttribute(k, v === true ? "" : v);
    }
    for (const c of kids.flat()) if (c != null && c !== false) e.append(c.nodeType ? c : String(c));
    return e;
  }
  const navBtn = (id) => document.querySelector(`nav button[data-tab="${id}"]`);
  const onNow = () => document.querySelector("nav button[data-tab].on")?.dataset.tab || "home";

  // ---------- off: V1's classic layout, with a way back ----------
  function backButton() {
    const hd = document.querySelector("body > header");
    if (!hd || byId("rs-back-to")) return;
    hd.append(el("button", { id: "rs-back-to", class: "small", title: "Lay the window out like the Arcade Browser", onclick: () => { ls.set("off", false); location.reload(); } }, "Browser layout"));
  }
  backButton();
  if (ls.get("off", false)) { R.classList.remove("rs"); return; }
  R.classList.add("rs");

  // ---------- the screens ----------
  const SCREENS = [
    { id: "home", ic: "⌂", name: "Arcade Home", d: "Your arcade: the mesh, getting started, notices" },
    { id: "browse", ic: "⛓", name: "Web3", d: "Sites and apps on every chain, by name", w3: true },
    { id: "inscribe", ic: "✎", name: "Inscribe", d: "Inscribe files, text, collections and mints" },
    { id: "chains", ic: "⛁", name: "Chains & Coins", d: "Install chains, indexes and coins; what's synced" },
    { id: "explorer", ic: "◎", name: "Explorer", d: "Blocks, transactions, inscriptions, names, @tags" },
    { id: "messages", ic: "✉", name: "Messages", d: "Private messages on the home chain" },
    { id: "people", ic: "☺", name: "People", d: "Your profile, who you follow, A://" },
    { id: "apps", ic: "▦", name: "Apps", d: "Installed apps and the App Store" },
    { id: "activity", ic: "↯", name: "Activity", d: "What this arcade has been doing" },
    { id: "options", ic: "⚙", name: "Options", d: "Settings, storage, look, screening" },
    { id: "apitab", ic: "{}", name: "API", d: "Sidecar apps, websites and API keys", dev: true },
    { id: "terminal", ic: ">_", name: "Terminal", d: "The arcade's command line", dev: true },
    { id: "wallet", ic: "◈", name: "Wallet", d: "Your coins, names and keys", drawer: true },
  ].filter((s) => byId(s.id) && navBtn(s.id));
  const SC = Object.fromEntries(SCREENS.map((s) => [s.id, s]));
  // A screen's name as V1 writes it (V1 translates its buttons), else ours.
  const nameOf = (id) => (id === "browse" ? "Web3" : (navBtn(id)?.childNodes[0]?.textContent || "").trim() || SC[id]?.name || id);
  // What V1 marks on a screen's button: an unread count (.badge), or a dot (.nav-dot); null when nothing.
  const dotOf = (id) => { const b = navBtn(id); const n = b?.querySelector(".badge")?.textContent; return n ? n : b?.querySelector(".nav-dot") ? "" : null; };
  let dev = ls.get("dev", false);
  const can = (id) => typeof tabShown !== "function" || tabShown(id);   // (Inscribe isn't offered on a chain that can't take it)
  const shownScreens = () => SCREENS.filter((s) => !s.drawer && (dev || !s.dev) && can(s.id));

  // ---------- state ----------
  // tabs: {k:"start", u} (a new tab page), {k:"scr", id} (a V1 screen), {k:"w3g"} (where the Web3 tabs sit).
  // focus: the tab in use ({k:"start", u}, {k:"scr", id} or {k:"w3"}). split: up to four panes, each a ref like focus
  // or {k:"frame", src, label}; pf is the pane in use, cols/rows their sizes.
  // The first time it is Home: a new arcade's first steps and notices are there.
  let st = ls.get("state", null);
  if (!st || !Array.isArray(st.tabs)) st = { tabs: [{ k: "scr", id: "home" }], focus: { k: "scr", id: "home" }, split: null, pf: 0, cols: [1, 1], rows: [1, 1] };
  st.tabs = st.tabs.filter((t) => t && (t.k === "start" || t.k === "w3g" || (t.k === "scr" && SC[t.id] && !SC[t.id].drawer)));
  if (!st.tabs.length) st.tabs = [{ k: "start", u: 1 }];
  if (Array.isArray(st.split)) { st.split = st.split.filter((r) => r && r.k !== "frame"); if (st.split.length < 2) st.split = null; } else st.split = null;
  if (!st.focus || st.focus.k === "frame") st.focus = st.tabs[0].k === "w3g" ? { k: "w3" } : st.tabs[0];
  let drawer = false;
  const hist = { back: [], fwd: [] };
  // Pinned Web3 pages last until the window closes: they aren't kept (a private tab's page may be among them, and an
  // address or a sandbox read back from storage would have to be trusted).
  const save = () => {
    const split = st.split ? st.split.filter((r) => r.k !== "frame") : null, whole = !!st.split && split.length === st.split.length;
    const keep = split && split.length > 1 ? split : null;
    ls.set("state", { ...st, split: keep, pf: whole ? st.pf : 0, cols: whole ? st.cols : keep ? (keep.length === 4 ? [1, 1] : keep.map(() => 1)) : [1, 1], rows: whole ? st.rows : [1, 1],
      focus: st.focus.k === "frame" ? (split && split[0]) || refOfTab(st.tabs[0]) : st.focus });
  };
  const same = (a, b) => !!a && !!b && a.k === b.k && (a.k === "scr" ? a.id === b.id : a.k === "start" ? a.u === b.u : a.k === "frame" ? a.src === b.src : true);
  const refOfTab = (t) => (t.k === "w3g" ? { k: "w3" } : t);

  // ---------- the frame ----------
  const chainsel = document.querySelector("body > header .chainsel");
  const conn = byId("conn");
  const title0 = document.title;
  const frame = el("div", { id: "rs-frame" },
    el("div", { id: "rs-strip" },
      el("button", { id: "rs-logobtn", title: "Screens: Home, Inscribe, Explorer, Wallet…", "aria-haspopup": "menu", onclick: (e) => screensMenu(e.currentTarget) },
        el("img", { id: "rs-logo", src: "rs-logo.png", alt: "Arcade V1", draggable: "false" }), el("span", { class: "rs-caret" }, "▾")),
      el("div", { id: "rs-tabs", role: "tablist" }),
      el("button", { id: "rs-newtab", class: "rs-icon", title: "New tab (Ctrl+T)", onclick: () => newStart() }, "＋"),
      el("div", { id: "rs-dragspace" }),
      el("span", { class: "rs-net test", title: "This arcade runs the ARCADE testnet: its coins are test coins" }, "TESTNET"),
      el("span", { class: "rs-net main", title: "Mainnet: real coins" }, "MAINNET")),
    el("div", { id: "rs-bar" },
      el("button", { id: "rs-back", class: "rs-icon", title: "Back (Alt+Left)", onclick: () => nav("back") }, "←"),
      el("button", { id: "rs-fwd", class: "rs-icon", title: "Forward (Alt+Right)", onclick: () => nav("fwd") }, "→"),
      el("button", { id: "rs-reload", class: "rs-icon", title: "Reload (F5)", onclick: () => nav("reload") }, "↻"),
      el("button", { id: "rs-home", class: "rs-icon", title: "New tab page", onclick: () => nav("home") }, "⌂"),
      el("span", { id: "rs-chainslot" }),
      el("form", { id: "rs-addr", onsubmit: (e) => { e.preventDefault(); hideSug(); goAddr(byId("rs-url").value); } },
        el("span", { id: "rs-lock" }),
        el("input", { id: "rs-url", translate: "no", spellcheck: "false", autocomplete: "off", placeholder: "Type a name (frog.doge, doge/frog.doge), an inscription, doge/#12345, a block, $tick, @tag, or a screen" })),
      el("button", { id: "rs-info", class: "rs-icon", title: "The page's details", onclick: () => { const b = byId("b-body"); if (b && b.clientWidth <= 860) { const on = !!byId("b-info")?.offsetWidth; b.classList.toggle("rs-info", !on); b.classList.toggle("rs-hide", on); } else byId("b-side")?.click(); } }, "ⓘ"),
      el("button", { id: "rs-pop", class: "rs-icon", title: "Open the page in its own window", onclick: () => byId("b-win")?.click() }, "↗"),
      el("button", { id: "rs-star", class: "rs-icon", title: "Bookmark (Ctrl+D)", onclick: () => star() }, "☆"),
      el("button", { id: "rs-splitbtn", class: "rs-icon", title: "Split view: screens side by side (Ctrl+\\)", onclick: (e) => splitMenu(e.currentTarget) }, "◫"),
      el("span", { id: "rs-connslot" }),
      el("button", { id: "rs-wallet", title: "Wallet", onclick: () => toggleDrawer() }, el("span", { class: "wi", id: "rs-wi" }, "◈"), el("span", {}, nameOf("wallet"))),
      el("button", { id: "rs-menubtn", class: "rs-icon", title: "Menu", onclick: (e) => mainMenu(e.currentTarget) }, "≡")),
    el("div", { id: "rs-fav" }));
  document.body.prepend(frame);
  // V1's chain picker and connection light, moved into the toolbar (their own code keeps running them).
  const conn2 = el("span", { id: "rs-conn", title: "This arcade's connection" });
  byId("rs-connslot").replaceWith(conn2);
  if (chainsel) byId("rs-chainslot").replaceWith(chainsel); else byId("rs-chainslot").remove();
  const mirrorConn = () => { if (!conn) return; conn2.textContent = conn.textContent; conn2.className = conn.className.includes("ok") ? "ok" : conn.className.includes("bad") ? "bad" : ""; };
  if (conn) new MutationObserver(mirrorConn).observe(conn, { childList: true, characterData: true, subtree: true, attributes: true });
  mirrorConn();

  const main = document.querySelector("body > main");
  const start = el("div", { id: "rs-start" });
  main.prepend(start);
  // The wallet panel's own bar: the chain picker comes here while the panel is open (the wallet follows the chain picked),
  // so switching chains doesn't mean crossing the window; it goes back to the toolbar when the panel closes.
  const drawerX = el("button", { id: "rs-drawer-x", class: "rs-icon", title: "Close the wallet", onclick: () => toggleDrawer(false) }, "✕");
  const wbar = el("div", { id: "rs-wbar" }, el("span", { id: "rs-wslot" }), el("span", { class: "grow" }), drawerX);
  document.body.append(wbar);
  const pickerHome = el("span", { id: "rs-pickerhome", hidden: true });
  if (chainsel) chainsel.after(pickerHome);
  function placePicker() {
    if (!chainsel) return;
    const inPanel = drawer && R.classList.contains("rs");
    if (inPanel && chainsel.parentElement !== wbar) wbar.firstChild.after(chainsel);
    else if (!inPanel && chainsel.parentElement === wbar) pickerHome.before(chainsel);
  }
  const toastEl = el("div", { id: "rs-toast", hidden: true });
  document.body.append(toastEl);
  let toastT = 0;
  function toast(m) { toastEl.textContent = m; toastEl.hidden = false; clearTimeout(toastT); toastT = setTimeout(() => { toastEl.hidden = true; }, 2600); }

  // ---------- Web3: V1's Browser screen, its tabs and bar ----------
  const w3tabs = () => [...document.querySelectorAll("#b-tabs .b-tab")];
  const w3label = (t) => (t.querySelector(".b-tab-go")?.textContent || "Home").trim();
  const w3built = () => !!byId("b-tabs");
  // An address opened from a new tab page gets a Web3 tab of its own, in that page's place; so does one with `inNew`. A
  // Web3 tab still at Home is used first, unless it is private.
  function openWeb3(addr, inNew) {
    if (!window.arcadeBrowse) return toast("The Web3 screen isn't ready yet");
    const on = w3tabs().find((w) => w.classList.contains("on")), at = byId("b-q")?.value || "", sole = !w3shown();
    const empty = !on || sole || (!on.classList.contains("priv") && (!at || at === "home"));
    const fresh = addr && !empty && (inNew || st.focus.k !== "w3");
    takeStart({ k: "w3" });
    if (fresh) window.arcadeBrowse.newTab(false, addr); else if (addr) window.arcadeBrowse.go(addr); else navBtn("browse").click();
  }
  // Web3 tabs are in the strip (when the last is closed V1 keeps an empty one, out of sight).
  const w3shown = () => st.tabs.some((t) => t.k === "w3g");
  function newWeb3(priv) { if (!window.arcadeBrowse?.newTab) return; const sole = !w3shown(); takeStart({ k: "w3" }); window.arcadeBrowse.newTab(priv, "", sole); }
  // Something comes up from a new tab page: it takes that page's place, in the strip and in its pane (when it is shown in
  // another pane already, that one is used and the new tab page stays).
  function takeStart(ref) {
    const f = st.focus, i = f.k === "start" ? st.tabs.findIndex((t) => same(t, f)) : -1;
    const has = st.tabs.some((t) => same(refOfTab(t), ref)), p = st.split ? st.split.findIndex((r) => same(r, f)) : -1;
    if (i < 0 || !has) { if (ref.k === "w3") placeW3(); return; }
    if (p >= 0) { if (st.split.some((r) => same(r, ref))) return; st.split[p] = ref; }
    closeTab(i, true);
  }
  const newPrivate = () => newWeb3(true);
  // The Web3 tabs' place in the strip: where the new tab page was, else after the tab in use.
  function placeW3() {
    if (st.tabs.some((t) => t.k === "w3g")) return;
    const i = st.tabs.findIndex((t) => same(refOfTab(t), st.focus));
    if (st.focus.k === "start" && i >= 0) st.tabs.splice(i, 1, { k: "w3g" });
    else st.tabs.splice(i < 0 ? st.tabs.length : i + 1, 0, { k: "w3g" });
  }

  // ---------- going places ----------
  function openScreen(id, opts = {}) {
    const s = SC[id];
    if (!s) return;
    if (!can(id)) return toast(nameOf(id) + " isn't there for the chain picked");
    if (s.drawer) return toggleDrawer(true);
    if (s.w3) return openWeb3("", false);
    if (!st.tabs.some((t) => t.k === "scr" && t.id === id)) {
      const i = st.tabs.findIndex((t) => same(refOfTab(t), st.focus));
      if (opts.replaceStart !== false && st.focus.k === "start" && i >= 0) st.tabs.splice(i, 1, { k: "scr", id });
      else st.tabs.splice(i < 0 ? st.tabs.length : i + 1, 0, { k: "scr", id });
    } else if (opts.replaceStart !== false) takeStart({ k: "scr", id });
    pressScreen(id);
  }
  // Press V1's own button for a screen (V1 switches and brings it up to date); onNav does the rest.
  function pressScreen(id) {
    const b = navBtn(id);
    if (!b) return;
    if (b.classList.contains("on")) onNav(id); else b.click();
  }
  function setFocus(ref) {
    if (!same(ref, st.focus) && !hist.lock) { hist.back.push(st.focus); if (hist.back.length > 60) hist.back.shift(); hist.fwd.length = 0; }
    st.focus = ref;
    if (st.split) {
      const p = st.split.findIndex((r) => same(r, ref));
      // (One new tab page is drawn at a time: another one takes its pane.)
      const o = p < 0 && ref.k === "start" ? st.split.findIndex((r) => r.k === "start") : -1;
      if (p >= 0) st.pf = p; else { if (o >= 0) st.pf = o; st.split[st.pf] = ref; }
    }
    save();
    render();
    settle();
  }
  // V1 always has one screen on, and that one acts (Messages marks what it shows as read, the Explorer takes Alt+Left).
  // When a new tab page or a pinned page is in use and that screen isn't in sight, V1 is put on Home, unseen.
  function settle() {
    if (st.focus.k === "start" || st.focus.k === "frame") {
      const id = onNow();
      if (id !== "home" && !byId(id)?.classList.contains("rs-shown")) { quiet = true; navBtn("home")?.click(); quiet = false; }
    }
    // The screen in use takes PageDown and the arrows, as V1's page did.
    setTimeout(() => {
      const e = st.focus.k === "scr" ? byId(st.focus.id) : st.focus.k === "start" ? start : null;
      if (e && document.activeElement === document.body) { e.tabIndex = -1; e.focus({ preventScroll: true }); }
    }, 0);
  }
  function useRef(ref) {
    if (ref.k === "start") setFocus(ref);
    else if (ref.k === "scr") pressScreen(ref.id);
    else if (ref.k === "w3") { placeW3(); pressScreen("browse"); }
    else if (ref.k === "frame") setFocus(ref);
  }
  // Every screen change, whoever made it (a tab here, or V1's own code: goTab, the Terminal, a link in a screen).
  let quiet = false;
  function onNav(id) {
    if (!SC[id]) return;
    if (quiet) { render(); return; }
    if (SC[id].drawer) { drawer = true; R.classList.add("drawer"); render(); return; }
    if (SC[id].w3) { placeW3(); setFocus({ k: "w3" }); return; }
    if (!st.tabs.some((t) => t.k === "scr" && t.id === id)) {
      const i = st.tabs.findIndex((t) => same(refOfTab(t), st.focus));
      st.tabs.splice(i < 0 ? st.tabs.length : i + 1, 0, { k: "scr", id });
    }
    setFocus({ k: "scr", id });
  }
  document.addEventListener("click", (e) => {
    const b = e.target.closest?.("nav button[data-tab]");
    if (b) onNav(b.dataset.tab);
  });

  function newStart(after) {
    const there = st.split?.find((r) => r.k === "start");
    if (there) { setFocus(there); setTimeout(() => byId("rs-q")?.focus(), 30); return; }
    const u = Date.now();
    const i = after != null ? after : st.tabs.findIndex((t) => same(refOfTab(t), st.focus));
    st.tabs.splice(i < 0 ? st.tabs.length : i + 1, 0, { k: "start", u });
    setFocus({ k: "start", u });
    setTimeout(() => byId("rs-q")?.focus(), 30);
  }
  function closeTab(i, quiet) {
    const t = st.tabs[i];
    if (!t) return;
    const wasFocus = same(refOfTab(t), st.focus);
    st.tabs.splice(i, 1);
    if (!st.tabs.length) st.tabs.push({ k: "start", u: Date.now() });
    if (st.split) {
      st.split = st.split.filter((r) => !same(r, refOfTab(t)));
      if (st.split.length < 2) unsplit();
    }
    if (quiet) { save(); return; }
    if (wasFocus) useRef(refOfTab(st.tabs[Math.min(i, st.tabs.length - 1)]));
    else { save(); render(); settle(); }
  }
  function closeW3(t) {
    const all = w3tabs();
    if (all.length > 1) { t.querySelector(".b-tab-x")?.click(); return; }
    // The last Web3 tab: V1 keeps one (back at Home); here the Web3 tabs leave the strip.
    t.querySelector(".b-tab-x")?.click();
    closeTab(st.tabs.findIndex((x) => x.k === "w3g"));
  }

  // Every Web3 tab closed for good (a private one too), all but `keep`.
  function closeWeb3(keep) {
    const k = keep ? w3tabs().indexOf(keep) : -1;
    for (let i = w3tabs().length - 1; i >= 0; i--) if (i !== k) w3tabs()[i]?.querySelector(".b-tab-x")?.click();
  }

  function nav(what) {
    const f = st.focus;
    if (f.k === "w3" && what !== "home") { byId({ back: "b-back", fwd: "b-fwd", reload: "b-reload" }[what])?.click(); return; }
    if (what === "home") { if (f.k === "start") byId("rs-q")?.focus(); else newStart(); return; }
    if (what === "reload") { if (f.k === "scr") navBtn(f.id)?.click(); else if (f.k === "frame") { const fr = framePanes.get(f.src)?.querySelector("iframe"); if (fr) fr.src = fr.src; } return; }
    const from = what === "back" ? hist.back : hist.fwd, to = what === "back" ? hist.fwd : hist.back;
    while (from.length) {
      const r = from.pop();
      const open = r.k === "w3" ? st.tabs.some((t) => t.k === "w3g") : r.k === "frame" ? !!st.split?.some((x) => same(x, r)) : st.tabs.some((t) => same(t, r));
      if (!open) continue;
      to.push(st.focus);
      hist.lock = true; setFocus(r); hist.lock = false;
      if (r.k === "scr") { const b = navBtn(r.id); if (b.classList.contains("on")) render(); else { hist.lock = true; b.click(); hist.lock = false; } }
      else if (r.k === "w3") { const b = navBtn("browse"); if (b.classList.contains("on")) render(); else { hist.lock = true; b.click(); hist.lock = false; } }
      else render();
      return;
    }
  }

  // The address bar: a screen ("inscribe", "arcade://chains", a screen's name), else a Web3 address.
  function screenFor(q) {
    const s = q.trim().toLowerCase().replace(/^(arcade|web3):\/\/?/, "").replace(/\/$/, "");
    if (!s) return null;
    return SCREENS.find((x) => (x.id === s || nameOf(x.id).toLowerCase() === s || x.name.toLowerCase() === s)) || null;
  }
  function goAddr(q) {
    q = (q || "").trim();
    if (!q) return;
    const s = screenFor(q);
    if (s && (/^(arcade|web3):\/\//i.test(q) || !q.includes("."))) { byId("rs-url").blur(); openScreen(s.id); return; }
    if (/^(web3|arcade):\/\/store\/?$/i.test(q)) { openScreen("apps"); document.querySelector('#ap2-views button[data-v="store"]')?.click(); return; }
    openWeb3(q, false);
    byId("rs-url").blur();
  }

  // ---------- suggestions under the address bar ----------
  const sug = el("div", { id: "rs-sug", class: "rs-pop", hidden: true });
  document.body.append(sug);
  let sugSel = -1;
  function hideSug() { sug.hidden = true; sugSel = -1; }
  const pick = (fn) => (e) => { e.preventDefault(); const typed = url.value.trim(); hideSug(); url.blur(); fn(typed); };
  function showSug() {
    const q = byId("rs-url").value.trim().toLowerCase().replace(/^(arcade|web3):\/\/?/, "");
    const items = [];
    const marks = webMarks();
    if (q) {
      for (const s of SCREENS) if (can(s.id) && (s.id.includes(q) || nameOf(s.id).toLowerCase().includes(q) || s.name.toLowerCase().includes(q)))
        items.push(el("button", { "data-go": "arcade://" + s.id, onmousedown: pick(() => openScreen(s.id)) }, el("span", { class: "rs-ic" }, s.ic), nameOf(s.id), el("small", {}, "arcade://" + s.id)));
      for (const m of marks.filter((m) => shownAddr(m).toLowerCase().includes(q) || m.toLowerCase().includes(q)).slice(0, 6))
        items.push(el("button", { class: "w3", onmousedown: pick(() => openWeb3(m)) }, el("span", { class: "rs-ic" }, "⛓"), shownAddr(m), el("small", {}, "bookmark")));
      for (const m of webSeen().filter((m) => !marks.includes(m) && shownAddr(m).toLowerCase().includes(q)).slice(0, 5))
        items.push(el("button", { class: "w3", onmousedown: pick(() => openWeb3(m)) }, el("span", { class: "rs-ic" }, "⛓"), shownAddr(m), el("small", {}, "visited")));
      if (/[.:/]/.test(q) || /^[@$#]./.test(q) || /^\d+$/.test(q) || /^[0-9a-z]{25,}$/i.test(q))
        items.unshift(el("button", { class: "w3", onmousedown: pick((q) => openWeb3(q)) }, el("span", { class: "rs-ic" }, "⛓"), "Open " + byId("rs-url").value.trim(), el("small", {}, "Web3")));
    }
    if (!items.length) return hideSug();
    const r = byId("rs-addr").getBoundingClientRect();
    Object.assign(sug.style, { left: r.left + "px", top: r.bottom + 4 + "px", width: r.width + "px" });
    sug.replaceChildren(...items);
    sug.hidden = false; sugSel = -1;
  }
  const url = byId("rs-url");
  url.addEventListener("input", showSug);
  url.addEventListener("focus", () => url.select());
  url.addEventListener("blur", () => setTimeout(hideSug, 120));
  url.addEventListener("keydown", (e) => {
    const bs = [...sug.querySelectorAll("button")];
    if (e.key === "Escape") { hideSug(); url.blur(); paintAddr(); return; }
    if (sug.hidden || !bs.length) return;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      sugSel = (sugSel + (e.key === "ArrowDown" ? 1 : bs.length - 1) + (sugSel < 0 && e.key === "ArrowUp" ? 1 : 0)) % bs.length;
      bs.forEach((b, i) => b.classList.toggle("sel", i === sugSel));
    } else if (e.key === "Enter" && sugSel >= 0) { e.preventDefault(); bs[sugSel].dispatchEvent(new MouseEvent("mousedown")); }
  });

  // ---------- bookmarks: V1's Web3 bookmarks, and screens pinned here ----------
  // A Web3 address as V1's Browser shows it (doge/frog.doge; kept inside as doge:frog.doge).
  const shownAddr = (a) => (window.arcadeBrowse?.shown ? window.arcadeBrowse.shown(a) : a);
  const webMarks = () => { try { const v = JSON.parse(localStorage.getItem("arcade.browse.marks") || "[]"); return Array.isArray(v) ? v.filter((x) => typeof x === "string") : []; } catch { return []; } };
  const webSeen = () => { try { const v = JSON.parse(localStorage.getItem("arcade.browse.seen") || "[]"); return Array.isArray(v) ? v.map((x) => (typeof x === "string" ? x : x && (x.addr || x.a || x.name))).filter((x) => typeof x === "string") : []; } catch { return []; } };
  let pins = ls.get("pins", ["inscribe", "chains", "explorer"]).filter((p) => SC[p]);
  function star() {
    const f = st.focus;
    if (f.k === "w3") { byId("b-mark")?.click(); setTimeout(render, 50); return; }
    if (f.k === "scr") togglePin(f.id);
  }
  function togglePin(id) {
    pins = pins.includes(id) ? pins.filter((p) => p !== id) : [...pins, id];
    ls.set("pins", pins);
    toast(pins.includes(id) ? nameOf(id) + " pinned to the bookmarks bar" : nameOf(id) + " unpinned");
    render();
  }
  function paintFav() {
    const fav = byId("rs-fav");
    const marks = webMarks();
    const kids = pins.filter(can).map((p) => el("button", { title: SC[p].d, onclick: () => openScreen(p, { replaceStart: false }) }, el("span", { class: "rs-ic" }, SC[p].ic), nameOf(p)));
    if (pins.length && marks.length) kids.push(el("span", { class: "sep" }));
    for (const m of marks.slice(0, 30)) kids.push(el("button", { class: "w3", title: m, onclick: () => openWeb3(m, true) }, el("span", { class: "rs-ic" }, "⛓"), shownAddr(m)));
    if (!kids.length) kids.push(el("span", { class: "empty" }, "Pin a screen or bookmark a Web3 site with ☆ and it shows here"));
    fav.replaceChildren(...kids);
    R.classList.toggle("nofav", !ls.get("favbar", true));
  }

  // ---------- the wallet button: the profile picture of the account in use (A://, as People shows it), else ◈ ----------
  let pfpId = null;
  function imageType(b) {
    if (b[0] === 0x89 && b[1] === 0x50) return "image/png";
    if (b[0] === 0xff && b[1] === 0xd8) return "image/jpeg";
    if (b[0] === 0x47 && b[1] === 0x49) return "image/gif";
    if (b[8] === 0x57 && b[9] === 0x45 && b[10] === 0x42 && b[11] === 0x50) return "image/webp";
    return "image/png";
  }
  async function walletPicture() {
    if (typeof api !== "function") return;
    let id = null;
    try { id = (await api("a.profile"))?.profile?.p || null; } catch { return; }
    if (id === pfpId) return;
    const slot = byId("rs-wi");
    if (!id) { pfpId = null; slot.replaceChildren("◈"); slot.classList.remove("pfp"); return; }
    try {
      const b = await api("arc.blob", { id });
      const bytes = new Uint8Array(b.hex.match(/../g).map((x) => parseInt(x, 16)));
      const img = el("img", { src: URL.createObjectURL(new Blob([bytes], { type: imageType(bytes) })), alt: "", draggable: "false" });
      slot.replaceChildren(img); slot.classList.add("pfp"); pfpId = id;
    } catch { /* not reached this arcade yet: asked again next round */ }
  }
  setTimeout(walletPicture, 1500);
  setInterval(walletPicture, 60_000);

  // ---------- the wallet panel ----------
  function toggleDrawer(on) {
    const want = on == null ? !drawer : on;
    if (want) { drawer = true; R.classList.add("drawer"); pressScreen("wallet"); return; }
    drawer = false; R.classList.remove("drawer");
    // ARCADE ID open inside the panel goes with it, and so does a camera or screen share it has on (app.js aidClose).
    const aid = byId("aid-modal");
    if (aid && !aid.hidden && aid.classList.contains("aid-inpane") && typeof aidClose === "function") aidClose();
    // Give V1's "on" screen back to the tab in use.
    if (onNow() === "wallet") {
      if (st.focus.k === "w3" || st.focus.k === "scr") useRef(st.focus);
      else { quiet = true; navBtn("home")?.click(); quiet = false; }
    }
    render();
  }

  // ---------- split view ----------
  const framePanes = new Map();
  function splitAdd(ref) {
    if (!st.split) st.split = [st.focus];
    if (st.split.length >= 4) return toast("Four at most side by side");
    if (st.split.some((r) => same(r, ref) || (r.k === "start" && ref.k === "start"))) return toast("That one is already shown");
    st.split.push(ref);
    st.cols = st.split.length === 4 ? [1, 1] : st.split.map(() => 1);
    st.rows = [1, 1];
    st.pf = st.split.length - 1;
    if (ref.k === "scr" && !st.tabs.some((t) => same(t, ref))) st.tabs.push(ref);
    if (ref.k === "w3" && !st.tabs.some((t) => t.k === "w3g")) st.tabs.push({ k: "w3g" });
    useRef(ref);
  }
  function unsplit(keep) {
    if (!st.split) return;
    // (A pinned page is only ever beside others: alone, its Web3 tab is used, or the first tab.)
    const alone = () => (st.tabs.some((t) => t.k === "w3g") ? { k: "w3" } : refOfTab(st.tabs[0]));
    const k = keep && keep.k === "frame" ? alone() : keep;
    st.split = null; st.pf = 0;
    if (!k && st.focus.k === "frame") st.focus = alone();
    R.classList.remove("split");
    save();
    if (k) useRef(k);
  }
  function closePane(i) {
    if (!st.split) return;
    const r = st.split[i];
    st.split.splice(i, 1);
    if (r.k === "frame") { framePanes.get(r.src)?.remove(); framePanes.delete(r.src); }
    if (st.split.length < 2) { unsplit(st.split[0]); return; }
    st.cols = st.split.length === 4 ? [1, 1] : st.split.map(() => 1);
    const p = st.split.findIndex((x) => same(x, st.focus));
    st.pf = p >= 0 ? p : Math.min(st.pf, st.split.length - 1);
    useRef(st.split[st.pf]);
  }
  // The Web3 page in use, pinned beside the others (its frame from this arcade's server, sandboxed as V1 shows it). It saves
  // nothing: a site's saves go with the one frame in Web3.
  function pinPage() {
    const f = window.arcadeBrowse?.pinned?.();
    if (!f) return toast("Open a site in Web3 first, then pin it beside the others");
    splitAdd({ k: "frame", src: f.src, label: f.label, sandbox: f.sandbox });
  }
  function framePane(ref) {
    let p = framePanes.get(ref.src);
    if (!p) {
      p = el("div", { class: "rs-framepane" }, el("iframe", { src: ref.src, sandbox: ref.sandbox || "allow-scripts", referrerpolicy: "no-referrer", title: ref.label }));
      p.addEventListener("pointerdown", () => setFocus(ref), true);
      main.append(p);
      framePanes.set(ref.src, p);
    }
    return p;
  }

  // ---------- menus ----------
  let popEl = null, popAt = null;
  function closePop() { popEl?.remove(); popEl = null; popAt = null; }
  function pop(anchor, items, left) {
    // (A second click on the button that opened it closes it.)
    if (popEl && popAt === anchor) return closePop();
    closePop();
    popAt = anchor;
    popEl = el("div", { class: "rs-pop" }, items);
    document.body.append(popEl);
    const r = anchor.getBoundingClientRect();
    const w = Math.max(popEl.offsetWidth, 250);
    popEl.style.left = Math.max(8, Math.min(innerWidth - w - 8, left ? r.left : r.right - w)) + "px";
    popEl.style.top = r.bottom + 6 + "px";
  }
  // ARCADE ID's window opened (app.js aidOpen): no menu or address suggestions stay over what is to be signed.
  document.addEventListener("arcade-id-window", () => { closePop(); hideSug(); url.blur(); });
  document.addEventListener("pointerdown", (e) => { if (popEl && !popEl.contains(e.target) && !e.target.closest?.("#rs-menubtn,#rs-splitbtn,#rs-logobtn,.rs-tab")) closePop(); }, true);
  const mi = (ic, label, fn, extra = {}) => el("button", { disabled: extra.disabled, class: extra.cls, onclick: () => { closePop(); fn(); } }, el("span", { class: "rs-ic" }, ic), label, extra.kbd ? el("kbd", {}, extra.kbd) : null, extra.ck ? el("span", { class: "ck" }, "✓") : null);
  // The Arcade icon (top left) lists the screens: each opens in a tab to its right, like a start menu.
  const dotLabel = (id) => nameOf(id) + (dotOf(id) != null ? " (" + (dotOf(id) || "new") + ")" : "");
  function screensMenu(a) {
    pop(a, [
      el("div", { class: "lab" }, "Screens"),
      ...shownScreens().filter((s) => !s.w3).map((s) => mi(s.ic, dotLabel(s.id), () => openScreen(s.id, { replaceStart: false }))),
      mi("◈", dotLabel("wallet"), () => toggleDrawer(true)),
      dev ? mi(">_", "Terminal, docked below", () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "`", code: "Backquote", ctrlKey: true, bubbles: true })), { kbd: "Ctrl+`" }) : null,
    ], true);
  }
  // ≡: new tabs, the Web3 browser's own pages and, on a Web3 page, what can be done with it (one click each, no menu
  // inside the menu), then the layout's settings.
  function mainMenu(a) {
    const w3 = window.arcadeBrowse?.menuList?.() || [];
    const pages = [["?", "What you can type (the guide)", "guide"], ["↺", "History", "history"], ["☆", "Bookmarks", "bookmarks"], ["🔒", "Site permissions", "permissions"], ["▣", "Saved games and sites", "saves"]];
    const hereIc = ["⇪", "⚑", "⌂", "↩"];
    const cur = w3.find((x) => x[4] === "curator");
    const here = st.focus.k === "w3" ? w3.filter((x) => x[3] === "here") : [];
    pop(a, [
      mi("＋", "New tab", () => newStart(), { kbd: "Ctrl+T" }),
      mi("⛓", "New Web3 tab", () => newWeb3(false)),
      mi("P", "New private Web3 tab (no history)", () => newPrivate(), { kbd: "Ctrl+Shift+N" }),
      ...(innerWidth <= 830 ? [mi("☆", "Bookmark this one", () => star()), mi("→", "Forward", () => nav("fwd")), st.focus.k === "w3" ? mi("↗", "Open the page in its own window", () => byId("b-win")?.click()) : null] : []),
      el("hr"),
      el("div", { class: "lab" }, "Web3"),
      ...pages.map(([ic, label, page]) => mi(ic, label, () => openWeb3(page))),
      mi("♛", cur ? cur[0] : "Home curator", () => openWeb3("curator")),
      ...(here.length ? [el("hr"), el("div", { class: "lab" }, "This page"), ...here.map(([label, fn, off], i) => mi(hereIc[i] || "·", label, fn, { disabled: off }))] : []),
      el("hr"),
      mi("◫", "Split view…", () => splitMenu(a), { kbd: "Ctrl+\\" }),
      mi("★", "Bookmarks bar", () => { ls.set("favbar", !ls.get("favbar", true)); render(); }, { ck: ls.get("favbar", true) }),
      mi("</>", "Developer mode", () => { dev = !dev; ls.set("dev", dev); startFor = null; toast(dev ? "Developer mode: API and Terminal are in the menus and the new tab page" : "Developer mode off"); render(); }, { ck: dev }),
      dev ? mi(">_", "Terminal, docked below", () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "`", code: "Backquote", ctrlKey: true, bubbles: true })), { kbd: "Ctrl+`" }) : null,
      el("hr"),
      mi("▭", "Classic V1 layout", () => { ls.set("off", true); location.reload(); }),
    ]);
  }
  function splitMenu(a) {
    const shown = st.split || [st.focus];
    const has = (r) => shown.some((x) => same(x, r));
    const items = [el("div", { class: "lab" }, st.split ? `Side by side: ${st.split.length} of 4` : "Show beside this one")];
    for (const s of shownScreens()) {
      const ref = s.w3 ? { k: "w3" } : { k: "scr", id: s.id };
      items.push(mi(s.ic, nameOf(s.id), () => splitAdd(ref), { disabled: has(ref) || shown.length >= 4 }));
    }
    items.push(el("hr"), mi("📌", "Pin this Web3 page beside them", () => pinPage(), { disabled: shown.length >= 4 }));
    if (st.split) items.push(mi("▭", "One screen again", () => unsplit(st.split[st.pf])));
    pop(a, items);
  }
  function tabMenu(e, t, i, w) {
    e.preventDefault();
    const ref = refOfTab(t);
    const a = { getBoundingClientRect: () => ({ right: e.clientX + 250, bottom: e.clientY, left: e.clientX }) };
    pop(a, [
      ref.k !== "start" ? mi("◫", "Show beside the others", () => splitAdd(ref), { disabled: !!st.split?.some((x) => same(x, ref)) }) : null,
      ref.k === "scr" ? mi("★", pins.includes(ref.id) ? "Unpin from the bookmarks bar" : "Pin to the bookmarks bar", () => togglePin(ref.id)) : null,
      mi("✕", "Close", () => (w ? closeW3(w) : closeTab(i))),
      mi("✕", "Close the others", () => { closeWeb3(w); st.tabs = st.tabs.filter((x) => x === t); if (st.split) unsplit(); useRef(ref); }),
    ]);
  }

  // ---------- drawing ----------
  function paintStrip() {
    const box = byId("rs-tabs");
    const kids = [];
    const inSplit = (r) => !!st.split?.some((x) => same(x, r));
    st.tabs.forEach((t, i) => {
      if (t.k === "w3g") {
        const ws = w3tabs();
        if (!ws.length) {
          kids.push(tabEl({ cls: "w3", ic: "⛓", label: "Web3", on: st.focus.k === "w3", split: inSplit({ k: "w3" }), go: () => useRef({ k: "w3" }), x: () => closeTab(i), menu: (e) => tabMenu(e, t, i) }));
        }
        for (const w of ws) {
          const on = st.focus.k === "w3" && w.classList.contains("on");
          kids.push(tabEl({ cls: "w3" + (w.classList.contains("priv") ? " priv" : ""), ic: w.classList.contains("priv") ? "P" : "⛓", label: w3label(w).replace(/^🕶\s*/, ""),
            title: w.querySelector(".b-tab-go")?.title, on, split: inSplit({ k: "w3" }) && w.classList.contains("on"),
            go: () => { useRef({ k: "w3" }); if (!w.classList.contains("on")) w.querySelector(".b-tab-go")?.click(); },
            x: () => closeW3(w), menu: (e) => tabMenu(e, t, i, w) }));
        }
        return;
      }
      if (t.k === "start") kids.push(tabEl({ cls: "rs-newpage", ic: "✦", label: "New tab", on: same(st.focus, t), go: () => useRef(t), x: () => closeTab(i), menu: (e) => tabMenu(e, t, i), drag: i }));
      else kids.push(tabEl({ ic: SC[t.id].ic, label: nameOf(t.id), title: SC[t.id].d, dot: dotOf(t.id), on: same(st.focus, t), split: inSplit(t), go: () => useRef(t), x: () => closeTab(i), menu: (e) => tabMenu(e, t, i), drag: i }));
    });
    box.replaceChildren(...kids);
  }
  let dragFrom = -1;
  function tabEl(o) {
    const t = el("div", { class: "rs-tab" + (o.cls ? " " + o.cls : "") + (o.on ? " on" : "") + (o.split ? " insplit" : ""), role: "tab", title: o.title || o.label, draggable: o.drag != null ? "true" : null,
      onmousedown: (e) => { if (e.button === 0 && !e.target.closest(".rs-x")) o.go(); if (e.button === 1) { e.preventDefault(); o.x(); } },
      oncontextmenu: o.menu },
    el("span", { class: "rs-ic" }, o.ic), el("span", { class: "rs-t" }, o.label), o.dot != null ? el("span", { class: "rs-dot" + (o.dot ? " n" : ""), title: o.dot ? o.dot + " new" : "Something new" }, o.dot || "") : null,
    el("button", { class: "rs-x", title: "Close", onclick: (e) => { e.stopPropagation(); o.x(); } }, "✕"));
    if (o.drag != null) {
      // (Some webviews drop nothing when the drag carries nothing.)
      t.addEventListener("dragstart", (e) => { dragFrom = o.drag; e.dataTransfer.setData("application/x-arcade-tab", "1"); t.classList.add("drag"); });
      t.addEventListener("dragend", () => { dragFrom = -1; t.classList.remove("drag"); });
      t.addEventListener("dragover", (e) => e.preventDefault());
      t.addEventListener("drop", (e) => { e.preventDefault(); if (dragFrom < 0 || dragFrom === o.drag) return; const [m] = st.tabs.splice(dragFrom, 1); st.tabs.splice(o.drag, 0, m); dragFrom = -1; save(); render(); });
    }
    return t;
  }
  function paintAddr() {
    const f = st.focus, lock = byId("rs-lock");
    const w3 = f.k === "w3" || f.k === "frame";
    R.classList.toggle("w3", w3);
    if (document.activeElement !== url) url.value = f.k === "w3" ? (byId("b-q")?.value || "") : f.k === "scr" ? "arcade://" + f.id : f.k === "frame" ? f.label : "";
    if (w3) {
      const tr = f.k === "w3" ? byId("b-trust") : null;   // (the light is the page's in Web3, not a pinned one's)
      const cls = tr ? (tr.className.match(/\b(green|yellow|red|grey)\b/) || [])[1] || "" : "";
      lock.className = "w3"; lock.title = f.k === "frame" ? "A pinned page: what was checked of it is said in its Web3 tab" : tr?.title || "";
      lock.replaceChildren(...[tr && (tr.textContent || cls) ? el("span", { class: "tr " + cls }) : null, document.createTextNode(f.k === "frame" ? "⛓ pinned" : "⛓ web3")].filter(Boolean));
    } else if (f.k === "scr") { lock.className = "arc"; lock.title = "One of this arcade's own screens"; lock.replaceChildren(document.createTextNode(SC[f.id].ic + " arcade")); }
    else { lock.className = ""; lock.title = ""; lock.replaceChildren(document.createTextNode("✦")); }
    const bk = byId("b-back"), fw = byId("b-fwd");
    byId("rs-back").disabled = f.k === "w3" ? !!bk?.disabled : !hist.back.length;
    byId("rs-fwd").disabled = f.k === "w3" ? !!fw?.disabled : !hist.fwd.length;
    byId("rs-info").hidden = byId("rs-pop").hidden = f.k !== "w3";
    const s = byId("rs-star");
    if (f.k === "w3") { const m = byId("b-mark"); s.disabled = !m || m.disabled; s.textContent = m?.textContent === "★" ? "★" : "☆"; s.classList.toggle("on", s.textContent === "★"); s.title = "Bookmark this site (Ctrl+D)"; }
    else if (f.k === "scr") { s.disabled = false; const on = pins.includes(f.id); s.textContent = on ? "★" : "☆"; s.classList.toggle("on", on); s.title = on ? "Unpin from the bookmarks bar" : "Pin to the bookmarks bar"; }
    else { s.disabled = true; s.textContent = "☆"; s.classList.remove("on"); }
    byId("rs-wallet").classList.toggle("on", drawer);
    byId("rs-wallet").classList.toggle("mark", dotOf("wallet") != null);
    byId("rs-logobtn").classList.toggle("mark", shownScreens().some((x) => dotOf(x.id) != null && !st.tabs.some((t) => t.k === "scr" && t.id === x.id)));
    byId("rs-splitbtn").classList.toggle("on", !!st.split);
  }
  function paintStart() {
    const marks = webMarks(), seen = webSeen().filter((x) => !marks.includes(x)).slice(0, 10);
    const tile = (s) => el("button", { class: "rs-tile" + (s.w3 ? " w3" : "") + (s.dev ? " dev" : ""), onclick: () => (s.drawer ? toggleDrawer(true) : openScreen(s.id)) },
      el("span", { class: "ti" }, s.ic), el("span", {}, el("div", { class: "tn" }, nameOf(s.id)), el("div", { class: "td", translate: "no" }, s.d)), dotOf(s.id) != null ? el("span", { class: "rs-dot" + (dotOf(s.id) ? " n" : "") }, dotOf(s.id) || "") : null);
    start.replaceChildren(el("div", { class: "rs-start-in" },
      el("div", { class: "rs-hero" }, el("img", { class: "rs-big", src: "rs-logo.png", alt: "", draggable: "false" }), el("span", {}, "Arcade ", el("b", {}, "V1"))),
      el("p", { class: "rs-sub", translate: "no" }, "Your arcade, its chains and Web3, in one window. ", el("span", { class: "k" }, "Ctrl+T"), " new tab · ", el("span", { class: "k" }, "Ctrl+\\"), " split · ", el("span", { class: "k" }, "Ctrl+L"), " address"),
      el("form", { onsubmit: (e) => { e.preventDefault(); goAddr(byId("rs-q").value); } },
        el("input", { id: "rs-q", translate: "no", spellcheck: "false", autocomplete: "off", placeholder: "A name (frog.doge, doge/frog.doge), an inscription, doge/#12345, a block, $tick, @tag, or a screen like inscribe" })),
      el("div", { class: "rs-h3" }, "Your arcade"),
      el("div", { class: "rs-grid" }, ...SCREENS.filter((s) => (dev || !s.dev) && can(s.id)).map(tile)),
      el("div", { class: "rs-h3" }, "Web3 bookmarks"),
      marks.length ? el("div", { class: "rs-chips" }, ...marks.slice(0, 40).map((m) => el("button", { class: "rs-chip", title: m, onclick: () => openWeb3(m) }, "⛓ " + shownAddr(m))))
        : el("p", { class: "rs-empty" }, "Open a site in Web3 and press ☆ to keep it here."),
      seen.length ? el("div", { class: "rs-h3" }, "Visited") : null,
      seen.length ? el("div", { class: "rs-chips" }, ...seen.map((m) => el("button", { class: "rs-chip", title: m, onclick: () => openWeb3(m) }, shownAddr(m)))) : null));
  }

  // Drawn again when what it lists has changed (a visit, a bookmark, History cleared, a mark), but not over what is typed.
  let startFor = null, startU = null;
  const startKey = (u) => [u, localStorage.getItem("arcade.browse.seen"), localStorage.getItem("arcade.browse.marks"), dev, ...SCREENS.map((s) => [nameOf(s.id), dotOf(s.id), can(s.id)])].join("|");
  function drawStart(u) {
    const key = startKey(u), q = byId("rs-q");
    if (startFor === key || (startU === u && q && q.value)) return;
    const had = startU === u && document.activeElement === q;
    paintStart(); startFor = key; startU = u;
    if (had) byId("rs-q").focus();
  }
  function layout() {
    // The sizes and the pane in use, right whatever changed the panes; pinned pages no longer shown stop running.
    if (st.split) {
      const c = st.split.length === 4 ? 2 : st.split.length, p = st.split.findIndex((r) => same(r, st.focus));
      if (!Array.isArray(st.cols) || st.cols.length !== c) st.cols = Array(c).fill(1);
      if (!Array.isArray(st.rows) || st.rows.length !== 2) st.rows = [1, 1];
      st.pf = p >= 0 ? p : Math.min(st.pf || 0, st.split.length - 1);
    }
    for (const [src, p] of framePanes) if (!st.split?.some((r) => r.k === "frame" && r.src === src)) { p.remove(); framePanes.delete(src); }
    if (st.focus.k === "scr") R.dataset.rsUse = st.focus.id; else R.dataset.rsUse = st.focus.k;
    const panes = st.split ? st.split : [st.focus];
    R.classList.toggle("split", !!st.split);
    // What each pane shows.
    const want = new Map();   // element -> [grid area, drawer]
    for (const s of SCREENS) want.set(byId(s.id), null);
    want.set(start, null);
    for (const p of framePanes.values()) want.set(p, null);
    main.querySelectorAll(".rs-ph,.rs-split-h").forEach((x) => x.remove());
    const n = panes.length;
    panes.forEach((r, i) => {
      let box = null;
      if (r.k === "scr") box = byId(r.id);
      else if (r.k === "w3") box = byId("browse");
      else if (r.k === "start") { box = start; drawStart(r.u); }
      else if (r.k === "frame") box = framePane(r);
      if (!box) return;
      want.set(box, ["p" + i, false]);
      if (n > 1) {
        const lab = r.k === "scr" ? nameOf(r.id) : r.k === "w3" ? "Web3 · " + (byId("b-q")?.value || "Home") : r.k === "frame" ? r.label : "New tab";
        const ic = r.k === "scr" ? SC[r.id].ic : r.k === "start" ? "✦" : r.k === "frame" ? "📌" : "⛓";
        main.append(el("div", { class: "rs-ph" + (i === st.pf ? " on" : ""), style: `grid-area:h${i}`, onmousedown: (e) => { if (!e.target.closest("button")) useRef(r); } },
          el("span", { class: "rs-ic" }, ic), el("span", { class: "rs-t" }, lab),
          el("button", { class: "rs-icon", title: "Only this one", onclick: () => unsplit(r) }, "⤢"),
          el("button", { class: "rs-icon", title: "Close this pane", onclick: () => closePane(i) }, "✕")));
      }
    });
    // The grid.
    if (n === 1) { main.style.gridTemplateAreas = '"p0"'; main.style.gridTemplateColumns = "minmax(0,1fr)"; main.style.gridTemplateRows = "minmax(0,1fr)"; }
    else if (n === 4) {
      main.style.gridTemplateAreas = '"h0 h1" "p0 p1" "h2 h3" "p2 p3"';
      main.style.gridTemplateColumns = st.cols.slice(0, 2).map((c) => `minmax(0,${c}fr)`).join(" ");
      main.style.gridTemplateRows = `32px minmax(0,${st.rows[0]}fr) 32px minmax(0,${st.rows[1]}fr)`;
    } else {
      main.style.gridTemplateAreas = `"${panes.map((_, i) => "h" + i).join(" ")}" "${panes.map((_, i) => "p" + i).join(" ")}"`;
      main.style.gridTemplateColumns = st.cols.slice(0, n).map((c) => `minmax(0,${c}fr)`).join(" ");
      main.style.gridTemplateRows = "32px minmax(0,1fr)";
    }
    if (n > 1) handles(n);
    // The wallet panel.
    if (drawer) want.set(byId("wallet"), ["", true]);
    placePicker();
    for (const [e, w] of want) {
      const shown = !!w, dr = !!(w && w[1]), area = w ? w[0] : "";
      if (e.classList.contains("rs-shown") !== shown) e.classList.toggle("rs-shown", shown);
      if (e.classList.contains("rs-drawer") !== dr) e.classList.toggle("rs-drawer", dr);
      if (e.style.gridArea !== area && !(area === "" && !e.style.gridArea)) e.style.gridArea = area;
    }
  }
  // Drag handles between the panes.
  function handles(n) {
    const cols = n === 4 ? 2 : n;
    const tot = st.cols.slice(0, cols).reduce((a, b) => a + b, 0);
    let acc = 0;
    for (let i = 0; i < cols - 1; i++) {
      acc += st.cols[i];
      const hd = el("div", { class: "rs-split-h col", style: `left:${(acc / tot) * 100}%` });
      dragger(hd, i, "x");
      main.append(hd);
    }
    if (n === 4) {
      const hd = el("div", { class: "rs-split-h row", style: `top:${(st.rows[0] / (st.rows[0] + st.rows[1])) * 100}%` });
      dragger(hd, 0, "y");
      main.append(hd);
    }
  }
  function dragger(hd, i, ax) {
    hd.addEventListener("pointerdown", (e) => {
      e.preventDefault();
      // (On `main`, which stays: the handles are made anew each time the panes are laid out.)
      main.setPointerCapture(e.pointerId); R.classList.add("resizing");
      const r = main.getBoundingClientRect();
      const arr = ax === "x" ? st.cols : st.rows;
      const cols = ax === "x" ? (st.split.length === 4 ? 2 : st.split.length) : 2;
      const tot = arr.slice(0, cols).reduce((a, b) => a + b, 0);
      const before = arr.slice(0, i).reduce((a, b) => a + b, 0), pair = arr[i] + arr[i + 1];
      const mv = (ev) => {
        const f = ax === "x" ? (ev.clientX - r.left) / r.width : (ev.clientY - r.top) / r.height;
        const a = Math.max(0.12 * tot, Math.min(pair - 0.12 * tot, f * tot - before));
        arr[i] = a; arr[i + 1] = pair - a;
        layout();
      };
      const up = () => { main.removeEventListener("pointermove", mv); R.classList.remove("resizing"); save(); render(); };
      main.addEventListener("pointermove", mv); main.addEventListener("lostpointercapture", up, { once: true });
    });
  }
  function render() {
    if (!R.classList.contains("rs")) return;
    layout(); paintStrip(); paintAddr(); paintFav();
    document.title = (st.focus.k === "scr" ? nameOf(st.focus.id) : st.focus.k === "w3" ? (byId("b-q")?.value || "Web3") : st.focus.k === "frame" ? st.focus.label : "New tab") + " · Arcade V1";
  }

  // Clicking into a screen shown beside the one in use makes it the one in use (V1 brings it up to date).
  main.addEventListener("pointerdown", (e) => {
    if (!st.split && !drawer) return;
    const sec = e.target.closest?.("main > section.tab");
    if (!sec || (sec.classList.contains("on") && (sec.id === "wallet" || st.focus.id === sec.id || (sec.id === "browse" && st.focus.k === "w3")))) return;
    if (sec.id === "wallet") { pressScreen("wallet"); return; }
    if (sec.id === "browse") useRef({ k: "w3" }); else if (SC[sec.id]) useRef({ k: "scr", id: sec.id });
  }, true);
  start.addEventListener("pointerdown", () => { if (st.split && st.focus.k !== "start") { const r = st.split.find((x) => x.k === "start"); if (r) setFocus(r); } }, true);

  // V1's Web3 bar changes (an address, Back, a tab, the trust light, a bookmark): show them here.
  let pend = 0;
  const soon = () => { cancelAnimationFrame(pend); pend = requestAnimationFrame(render); };
  const watch = () => {
    const b = byId("browse");
    if (b) new MutationObserver(soon).observe(b, { subtree: true, childList: true, attributes: true, attributeFilter: ["class", "disabled", "title", "src"] });
    const nv = document.querySelector("body > nav");
    if (nv) new MutationObserver(soon).observe(nv, { subtree: true, childList: true });
  };
  watch();
  // The Web3 address V1 writes into its own (hidden) box.
  setInterval(() => { if (st.focus.k === "w3" && document.activeElement !== url && url.value !== (byId("b-q")?.value || "")) paintAddr(); }, 700);

  // ---------- keys ----------
  document.addEventListener("keydown", (e) => {
    // (defaultPrevented: a screen took the key itself, as the Terminal does Ctrl+L.)
    if (!R.classList.contains("rs") || e.defaultPrevented) return;
    const c = e.ctrlKey || e.metaKey;
    // (e.code: Linux gives Shift+Tab the key "Unidentified".)
    const k = e.code === "Tab" ? "tab" : e.key.toLowerCase();
    const all = () => { const out = []; st.tabs.forEach((t) => { if (t.k === "w3g") { const ws = w3tabs(); if (ws.length) ws.forEach((w) => out.push({ w })); else out.push({ r: { k: "w3" } }); } else out.push({ r: t }); }); return out; };
    const cur = () => all().findIndex((x) => (x.w ? st.focus.k === "w3" && x.w.classList.contains("on") : same(refOfTab(x.r), st.focus)));
    const use = (x) => { if (x.w) { useRef({ k: "w3" }); x.w.querySelector(".b-tab-go")?.click(); } else useRef(refOfTab(x.r)); };
    if (c && e.shiftKey && k === "n") { e.preventDefault(); newPrivate(); }
    else if (c && e.shiftKey && k !== "tab") return;
    else if (c && k === "t") { e.preventDefault(); newStart(); }
    else if (c && k === "h") { e.preventDefault(); openWeb3("history"); }
    else if (c && k === "l") { e.preventDefault(); url.focus(); url.select(); }
    else if (c && k === "w") {
      e.preventDefault();
      if (st.focus.k === "w3") { const w = w3tabs().find((x) => x.classList.contains("on")); if (w) closeW3(w); }
      else if (st.focus.k === "frame") closePane(st.split.findIndex((r) => same(r, st.focus)));
      else closeTab(st.tabs.findIndex((t) => same(t, st.focus)));
    }
    else if (c && k === "d") { e.preventDefault(); star(); }
    else if (c && e.key === "\\") { e.preventDefault(); if (document.documentElement.classList.contains("aid-up")) return; if (st.split) unsplit(st.split[st.pf]); else splitMenu(byId("rs-splitbtn")); }
    else if (c && k === "tab") { e.preventDefault(); const a = all(), i = cur(); if (a.length) use(a[(i + (e.shiftKey ? a.length - 1 : 1) + a.length) % a.length]); }
    else if (c && /^[1-9]$/.test(e.key)) { const a = all(); const x = e.key === "9" ? a[a.length - 1] : a[+e.key - 1]; if (x) { e.preventDefault(); use(x); } }
    else if (e.altKey && e.key === "ArrowLeft") { e.preventDefault(); nav("back"); }
    else if (e.altKey && e.key === "ArrowRight") { e.preventDefault(); nav("fwd"); }
    else if (e.key === "F5" || (c && k === "r")) { e.preventDefault(); nav("reload"); }
    else if (e.key === "Escape" && popEl) closePop();
  });

  // ---------- a V1 theme lays the window out itself: this layout steps aside while one is on ----------
  function themed() {
    const on = !!document.body.dataset.themed;
    if (on && R.classList.contains("rs")) {
      if (drawer) toggleDrawer(false);
      R.classList.remove("rs", "split", "drawer", "w3");
      const hd = document.querySelector("body > header");
      // (Unless the theme has taken it into its own frame.)
      if (chainsel && hd && !chainsel.closest("#theme-frame")) hd.insertBefore(chainsel, conn && conn.parentElement === hd ? conn : null);
      document.title = title0;
    } else if (!on && !R.classList.contains("rs")) {
      R.classList.add("rs");
      const slot = byId("rs-addr");
      if (chainsel && slot) slot.before(chainsel);
      render();
    }
  }
  new MutationObserver(themed).observe(document.body, { attributes: true, attributeFilter: ["data-themed"] });

  window.addEventListener("arcade:lang", () => { startFor = null; startU = null; render(); });
  // A chain Inscribe can't write to was picked: its tab goes (V1 leaves that screen by itself).
  window.addEventListener("arcade:chain", () => setTimeout(() => {
    const i = st.tabs.findIndex((t) => t.k === "scr" && !can(t.id));
    if (i >= 0) closeTab(i); else render();
  }, 0));
  window.arcadeLayout = { back: () => nav("back") };

  // ---------- start ----------
  // Back where it was: the tab in use, its screen pressed as V1 would.
  const f0 = st.focus;
  if (f0.k === "scr" && SC[f0.id]) pressScreen(f0.id);
  else if (f0.k === "w3") { placeW3(); pressScreen("browse"); }
  else { if (f0.k === "frame" && !st.split) st.focus = { k: "start", u: 1 }; render(); settle(); }
  themed();
})();
