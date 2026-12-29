// Browse tab: on-chain sites by name, as a web browser shows websites. The address bar takes
//   a name            frog.doge, yours.mesh, x.pepe/about (a page of its site); doge:frog.doge asks one chain only
//   an inscription    <txid>i<n>, or chain/#number (doge/#12345)
//   @tag              the Explorer's page for it
// A name's site is a "mesh" record its holder inscribed (docs/APPCOMPAT.md gap 8, namesites.rs): each page is text,
// HTML, or an inscription. An inscription page is usually an app: HTML that loads its other parts from /content/<id>
// (recursive inscriptions), from any chain this arcade reads or asks on the mesh. Pages run as the Explorer runs
// inscriptions: sandboxed (an opaque origin, scripts only), loading only this arcade's /content/.
// Beside the page, the Explorer's view of it: chain, holder, claim, record, how far its bytes are vouched for.
// Home lists every name with a site on every chain, newest first, with bookmarks and the places visited.
// Tabs (each its own Back/Forward; a private tab keeps no history), a homepage of your choice, History (clear the last
// hour, day, one site, or all) and Bookmarks (folders, export and import) in ☰, kept in this browser only. Saved games and
// sites there too: what a site's localStorage holds, kept by the arcade when the operator turned it on.
// The bar also takes what the Arcade Browser's Web3 bar takes (2026-12-25), so the same typing works in both:
//   chain/what        doge/frog.doge, pep/@name, ltc/123 (a block), doge/#123 (an inscription), doge/ (that chain's Home)
//   $tick             a token; a number, a block; #123, an inscription; 64 hex, a transaction; an address, its page
// A plain number is always a block and #number an inscription, as there. Inside (History, Bookmarks, Back) a name and an
// inscription number on one chain are kept as before, chain:name and chain:number; typed() and shown() go between the two.
//   web3://…          the same with web3:// in front; web3://store (Apps), web3://inscribe, arcade://welcome (the guide)
// With a chain picked, those are looked up on it; with none, every chain this arcade reads is asked at once and the one
// that has it opens (several: a choice). Blocks, transactions, addresses and tokens open in the Explorer, Back there
// returns here. Keys while this tab is shown (in the browser layout rs.js has them, for the whole window): Ctrl+T, Ctrl+Shift+N, Ctrl+W, Ctrl+Tab, Ctrl+L, Ctrl+D, Ctrl+H, F5,
// Alt+←/→; a middle click closes a tab.
"use strict";
(() => {
  const root = $("browse");
  if (!root) return;
  const MARKS = "arcade.browse.marks", SEEN = "arcade.browse.seen";
  const load = (k) => { try { const v = JSON.parse(localStorage.getItem(k) || "[]"); return Array.isArray(v) ? v : []; } catch { return []; } };
  const save = (k, v) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* full or private */ } };
  let marks = load(MARKS), seen = load(SEEN);
  // Browser settings and folders, in this browser only: the homepage (an address; "" is the built-in Home), each
  // bookmark's folder, the folders.
  const HOMEPAGE = "arcade.browse.homepage", MARKMETA = "arcade.browse.markmeta", FOLDERS = "arcade.browse.folders";
  const loadObj = (k) => { try { const v = JSON.parse(localStorage.getItem(k) || "{}"); return v && typeof v === "object" && !Array.isArray(v) ? v : {}; } catch { return {}; } };
  const homepage = () => { try { return localStorage.getItem(HOMEPAGE) || ""; } catch { return ""; } };
  let markMeta = loadObj(MARKMETA), folders = load(FOLDERS).filter((f) => typeof f === "string");
  // Tabs: each its own address, Back and Forward; a private tab adds nothing to History.
  const tabs = [{ cur: null, back: [], fwd: [], priv: false }];
  let act = 0;
  const PAGES = new Set(["history", "bookmarks", "permissions", "curator", "saves", "guide"]);
  // Per-site wallet permissions (the builder library's wallet.connect): which sites may see this wallet's address, on
  // which chain. Kept in this browser; each payment or mint is still its own review card.
  const PERMS = "arcade.browse.perms";
  let perms = loadObj(PERMS);
  // The page the shown site's frame was given (its path on this arcade): what Report marks, by the bytes served there.
  let shownPath = null;
  const back = [], fwd = [];
  let cur = null, httpBase = null, built = false, dir = null, dirAt = 0, seq = 0;
  // A page that asks to go somewhere else as it loads (postMessage arcadeBrowse within a second of its load, no click
  // needed) takes the place of the address it was opened at: nothing is added to Back or to Visited, so a page can't
  // trap Back or fill Visited by redirecting. `quietSeq`: the show() that came about that way; `loadedAt`: when the
  // frame shown now finished loading (0: not yet).
  // `restSeq`: the show() that only brings a tab back.
  let quietSeq = 0, restSeq = 0, loadedAt = 0;
  // The site whose page is shown now ({name, chain}; null for a bare inscription), and the one open proposal.
  let pageSite = null, prop = null, propQuiet = 0;
  const EARLY_MS = 1000;

  const base = async () => {
    if (httpBase === null) {
      try { httpBase = arcadeUrl((await api("rpc.info")).url.replace(/\/rpc$/, "")); } catch { httpBase = ""; }
    }
    return httpBase;
  };
  const IID = /^[0-9a-f]{64}i\d+$/i;
  // An address as shown: doge:frog.doge as doge/frog.doge, doge:12345 (an inscription's number) as doge/#12345.
  const shown = (a) => (typeof a === "string" ? a.replace(/^([a-z0-9]+):(?=[^/:\s]*\.)/i, "$1/").replace(/^([a-z0-9]+):(?=\d+$)/i, "$1/#") : a);
  // An address as typed, to the form kept inside: "web3://" and "arcade://" dropped, doge/frog.doge to doge:frog.doge,
  // doge/#12345 to doge:12345, and a chain by its name or with a dash (Dogecoin/, dgb-testnet/) to its key. (A first part
  // with a dot is a name, so frog.doge/about stays a page of frog.doge; doge/12345 stays as typed: a block.)
  // (A chain's name may have a space or a dash: "Pepecoin testnet/x.pepe".)
  const CHAINED = /^([a-z][a-z0-9 _-]{0,30}?)\s*([/:])\s*(.*)$/i;
  const typed = (a) => {
    a = String(a || "").trim().replace(/^(arcade|web3):\/\/?/i, "");
    if (/^(welcome|help)\/?$/i.test(a)) return "guide";
    const m = a.match(CHAINED);
    if (!m) return a;
    const k = m[1].toLowerCase() === "all" ? "all" : chainKey(m[1]), what = m[3].trim(), name = /^[^/:\s$@#]*\./.test(what);
    // "all" is for names; a number, a $tick, an @name or an id asks every chain by itself.
    if (k === "all") return name && !IID.test(what) ? `all:${what}` : what;
    if (!k && !/^[a-z0-9]+$/i.test(m[1])) return a;   // not a chain this arcade reads
    const key = k || m[1].toLowerCase();
    if (name) return `${key}:${what}`;
    if (m[2] === "/" && /^#\d+$/.test(what)) return `${key}:${what.slice(1)}`;
    return k ? `${key}${m[2]}${what}` : a;
  };
  const fmtN = (n) => n == null ? "" : Number(n).toLocaleString();
  const shortId = (s) => s && s.length > 20 ? s.slice(0, 10) + "…" + s.slice(-8) : s || "";
  const explorerAt = (page, id, chainKey) => () => openExplorer(page, id, chainKey);

  // ---------- the bar ----------
  function build() {
    if (built) return;
    built = true;
    const btn = (id, label, title) => h("button", { id, class: "b-btn", title, "aria-label": title }, label);
    root.append(
      h("div", { id: "b-tabs", class: "b-tabs" }),
      h("div", { class: "b-bar" },
        btn("b-back", "◀", "Back"), btn("b-fwd", "▶", "Forward"), btn("b-reload", "⟳", "Reload"), btn("b-home", "⌂", "Home: every site"),
        h("form", { id: "b-form", class: "b-addr" },
          // Which chain a name is looked up on: any (the one that has it), all of them (every chain's version), or one.
          h("select", { id: "b-chain", class: "b-chain", title: "Which chain to look the name up on", "aria-label": "Chain" },
            h("option", { value: "" }, "Any chain"), h("option", { value: "all" }, "All chains")),
          h("input", { id: "b-q", list: "b-sug", placeholder: "frog.doge, doge/frog.doge, @name, $tick, a block, #number, a txid, an address…", autocomplete: "off", spellcheck: "false", "aria-label": "Address" }),
          h("datalist", { id: "b-sug" }),
          h("button", { class: "primary", type: "submit" }, "Go")),
        h("span", { id: "b-trust", class: "b-trust", title: "" }),
        btn("b-mark", "☆", "Bookmark this"), btn("b-win", "↗", "Open the page in its own window"), btn("b-side", "ⓘ", "Show or hide the details"),
        btn("b-menu", "☰", "History, bookmarks, homepage, share, new tabs")),
      h("div", { id: "b-menu-box", class: "b-menu", hidden: true }),
      h("div", { id: "b-body", class: "b-body" },
        h("div", { id: "b-view", class: "b-view" }),
        h("aside", { id: "b-info", class: "b-info" })));
    $("b-form").addEventListener("submit", (ev) => { ev.preventDefault(); go($("b-q").value); });
    // Picking a chain writes its prefix into the address ("dgbtest:", "all:") and, with a name there, goes.
    $("b-chain").addEventListener("change", () => {
      // Drop every chain prefix already there ("dgbtest:wjk:" too), so a pick replaces the old one, never adds to it.
      let rest = $("b-q").value.trim(), m;
      while ((m = rest.match(CHAINED)) && (m[1].toLowerCase() === "all" || chainKey(m[1]))) rest = m[3];
      const pick = $("b-chain").value;
      // A name, a #number, a block or a $tick shown is looked up again on the chain picked; anything else waits for Go.
      const again = !IID.test(rest) && (rest.includes(".") || /^(#?\d+|\$\S+)$/.test(rest));
      $("b-q").value = (pick ? pick + "/" : "") + rest;
      if (again) go($("b-q").value); else $("b-q").focus();
    });
    chainList();
    $("b-back").onclick = () => { if (back.length) { fwd.push(cur); show(back.pop()); } };
    $("b-fwd").onclick = () => { if (fwd.length) { back.push(cur); show(fwd.pop()); } };
    $("b-reload").onclick = () => { if (cur != null) { dirAt = 0; show(cur); } };
    $("b-home").onclick = () => go(homepage());
    $("b-menu").onclick = () => { const m = $("b-menu-box"); m.hidden = !m.hidden; if (!m.hidden) paintMenu(); };
    $("b-mark").onclick = () => {
      if (!cur) return;
      marks = marks.includes(cur) ? marks.filter((m) => m !== cur) : [cur, ...marks].slice(0, 500);
      save(MARKS, marks); paintBar(lastWin);
    };
    $("b-side").onclick = () => $("b-body").classList.toggle("noinfo");
    // Suggestions as you type: bookmarks first, then the places visited (this browser's own lists, nothing asked).
    $("b-q").addEventListener("focus", () => {
      const all = [...marks, ...seen.map((x) => x.a)].filter((a, i, l) => a && !PAGES.has(a) && l.indexOf(a) === i).slice(0, 60);
      $("b-sug").replaceChildren(...all.map((a) => h("option", { value: shown(a) })));
    });
    // A middle click on a tab closes it.
    $("b-tabs").addEventListener("auxclick", (e) => {
      if (e.button !== 1) return;
      const el = e.target.closest(".b-tab");
      const i = [...$("b-tabs").querySelectorAll(".b-tab")].indexOf(el);
      if (i >= 0) { e.preventDefault(); closeTab(i); }
    });
    document.addEventListener("keydown", keys);
  }
  // The Arcade Browser's keys, while this tab is shown. (A web browser keeps Ctrl+T, Ctrl+W and Ctrl+Shift+N for
  // itself: in /ui/ those three are its own, the rest work.)
  function keys(e) {
    // (In the browser layout rs.js has these keys, for every tab of the window: never both.)
    if (e.defaultPrevented || !root.classList.contains("on") || document.documentElement.classList.contains("rs")) return;
    // (e.code: Linux gives Shift+Tab the key "Unidentified".)
    const k = e.code === "Tab" ? "tab" : e.key.toLowerCase(), c = e.ctrlKey || e.metaKey;
    const stop = (fn) => { e.preventDefault(); fn(); };
    if (c && e.shiftKey && k === "n") return stop(() => newTab(true));
    if (c && !e.shiftKey && k === "t") return stop(() => newTab(false));
    if (c && !e.shiftKey && k === "w") return stop(() => closeTab(act));
    if (c && k === "tab") return stop(() => { if (tabs.length > 1) { saveTab(); loadTab((act + (e.shiftKey ? -1 : 1) + tabs.length) % tabs.length); } });
    if (c && k === "l") return stop(() => { $("b-q").focus(); $("b-q").select(); });
    if (c && k === "d") return stop(() => $("b-mark").click());
    if (c && k === "h") return stop(() => go("history"));
    if (k === "f5" || (c && !e.shiftKey && k === "r")) return stop(() => $("b-reload").click());
    if (e.altKey && k === "arrowleft") return stop(() => $("b-back").click());
    if (e.altKey && k === "arrowright") return stop(() => $("b-fwd").click());
  }
  // The drop-down's chains: those a name can be looked up on (explorer.browse_sites "chains").
  let chainsShown = false;
  const chainNames = {};
  async function chainList(given) {
    if (chainsShown) return;
    let list = given;
    if (!list) { try { list = (await api("explorer.browse_sites", { chains_only: true })).chains; } catch { return; } }
    if (!list || !list.length || chainsShown) return;
    chainsShown = true;
    for (const c of list) chainNames[c.key] = c.name;
    $("b-chain").append(...list.map((c) => h("option", { value: c.key }, `${c.name} (${c.key}:)`)));
    syncChain();   // only the drop-down: the address box may hold something being typed
  }
  // The drop-down follows the shown address's chain prefix ("dgbtest:x.dgb" → dgbtest).
  function syncChain() {
    const pre = (cur || "").match(/^([a-z0-9_-]+)[:/]/i), sel = $("b-chain");
    const want = pre ? (pre[1].toLowerCase() === "all" ? "all" : chainKey(pre[1]) || "") : "";
    sel.value = [...sel.options].some((o) => o.value === want) ? want : "";
  }
  let lastWin = null;
  // `moved`: the address has just changed (else what is being typed stays).
  function paintBar(winPath, moved) {
    lastWin = winPath;
    if (moved) $("b-q").value = shown(cur) || "";
    syncChain();
    $("b-back").disabled = !back.length; $("b-fwd").disabled = !fwd.length;
    $("b-mark").disabled = !cur; $("b-mark").textContent = cur && marks.includes(cur) ? "★" : "☆";
    $("b-mark").title = cur && marks.includes(cur) ? "Remove the bookmark" : "Bookmark this";
    const w = $("b-win");
    w.disabled = !winPath || !httpBase;
    w.onclick = () => invoke("open_content", { url: httpBase + winPath, title: cur || "Browser" }).catch((e) => alert(String(e)));
    paintTabs();
  }

  // ---------- tabs ----------
  const tabLabel = (a) => { a = shown(a); return !a || a === "home" ? "Home" : a.length > 22 ? a.slice(0, 20) + "…" : a; };
  function paintTabs() {
    const bar = $("b-tabs");
    if (!bar) return;
    tabs[act].cur = cur;
    bar.replaceChildren(...tabs.map((t, i) => h("span", { class: "b-tab" + (i === act ? " on" : "") + (t.priv ? " priv" : "") },
      h("button", { class: "b-tab-go", title: (t.priv ? "Private: " : "") + (shown(t.cur) || "Home"), onclick: () => useTab(i) }, (t.priv ? "🕶 " : "") + tabLabel(t.cur)),
      h("button", { class: "b-tab-x", title: "Close the tab", "aria-label": "Close the tab", onclick: () => closeTab(i) }, "×"))),
      h("button", { class: "b-tab-new", title: "New tab", "aria-label": "New tab", onclick: () => newTab(false) }, "+"));
  }
  function saveTab() { const t = tabs[act]; t.cur = cur; t.back = back.slice(); t.fwd = fwd.slice(); }
  function loadTab(i) {
    act = i;
    const t = tabs[i];
    back.length = 0; back.push(...t.back); fwd.length = 0; fwd.push(...t.fwd);
    return show(t.cur == null ? (t.priv ? "" : homepage()) : t.cur, false, true);
  }
  function useTab(i) { if (i !== act && tabs[i]) { saveTab(); loadTab(i); } }
  function newTab(priv, addr, sole) {
    saveTab();
    if (tabs.length === 1 && (cur === null || sole)) tabs.pop();   // the first one, never opened (`sole`: or left when the last was closed)
    tabs.push({ cur: null, back: [], fwd: [], priv: !!priv });
    if (!addr) return loadTab(tabs.length - 1);
    act = tabs.length - 1; back.length = fwd.length = 0; cur = null;
    return go(addr);
  }
  function closeTab(i) {
    saveTab();
    if (tabs.length === 1) tabs[0] = { cur: null, back: [], fwd: [], priv: false };
    else tabs.splice(i, 1);
    if (i < act) { act--; paintTabs(); return; }
    if (i > act) { paintTabs(); return; }
    loadTab(Math.min(i, tabs.length - 1));
  }

  // ---------- the menu: history, bookmarks, homepage, share, new tabs ----------
  // The menu's items, as [label, run, disabled, kind]: kind "page" (one of the browser's own pages), "new" (a new tab) or
  // "here" (about the page shown). The browser layout (rs.js) lists the pages and the "here" ones in its own ≡ menu.
  function menuList() {
    const here = cur && !PAGES.has(cur) && cur !== "home";
    const hp = homepage();
    return [
      ["What you can type (the guide)", () => go("guide"), false, "page", "guide"],
      ["History", () => go("history"), false, "page", "history"],
      ["Bookmarks", () => go("bookmarks"), false, "page", "bookmarks"],
      ["Site permissions", () => go("permissions"), false, "page", "permissions"],
      ["Saved games and sites", () => go("saves"), false, "page", "saves"],
      [`Home curator: ${curator() || "none"}`, () => go("curator"), false, "page", "curator"],
      ["New tab", () => newTab(false), false, "new"],
      ["New private tab (no history)", () => newTab(true), false, "new"],
      ["Share this page", share, !here, "here"],
      ["Report this page (mark it sensitive)", report, !here || !shownPath || !pageSite, "here"],
      [hp && hp === cur ? "This page is the homepage" : "Make this page the homepage", () => { try { localStorage.setItem(HOMEPAGE, cur); } catch { /* private */ } }, !here || hp === cur, "here"],
      ["Use the built-in Home as homepage", () => { try { localStorage.removeItem(HOMEPAGE); } catch { /* private */ } }, !hp, "here"],
    ];
  }
  function paintMenu() {
    const m = $("b-menu-box");
    m.replaceChildren(...menuList().map(([label, fn, disabled]) => h("button", { class: "b-menu-item", disabled: !!disabled, onclick: () => { m.hidden = true; fn(); } }, label)));
  }
  // Report: this arcade marks the page shown sensitive (screening.mark by its sha256: covered behind click-to-show here,
  // and other arcades are told), the same as the Explorer's screening mark. Nothing is blocked. What is marked is the
  // content the frame was given (the site's entry file, as this arcade serves it), read again here and hashed, never
  // the site's record or deploy; once the frame has gone to another page (pageSite null) there is nothing to report.
  async function report() {
    const path = shownPath, site = pageSite, at = seq;
    if (!path || !site) return;
    if (!confirm(`Mark ${cur} as sensitive? It is covered behind click-to-show here, and other arcades are told.`)) return;
    const say = (t, cls) => $("b-info").prepend(h("p", { class: "note" + (cls ? " " + cls : "") }, t));
    $("b-body")?.classList.remove("noinfo", "rs-hide");
    try {
      const res = await fetch(httpBase + path);
      if (!res.ok) throw new Error(`the page isn't served here now (${res.status})`);
      const digest = await crypto.subtle.digest("SHA-256", await res.arrayBuffer());
      if (at !== seq || pageSite !== site) throw new Error("the Browser went to another page meanwhile");
      const sha = [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
      await api("screening.mark", { sha });
      say("Marked sensitive. Screening covers it here and tells other arcades.");
    } catch (e) { say(`Not marked: ${e.message || e}`, "warn"); }
  }
  // Share: the address as typed in the Browser's bar (no arcade:// link: nothing opens that scheme).
  function share() {
    if (!cur || PAGES.has(cur)) return;
    const link = shown(cur);
    const q = typeof qrImg === "function" ? qrImg(link) : null;
    $("b-body")?.classList.remove("noinfo", "rs-hide");
    $("b-info").prepend(h("div", { class: "b-share" }, h("h4", {}, "Share this page"), h("div", { class: "mono b-share-link" }, link),
      h("button", { class: "small", onclick: () => navigator.clipboard?.writeText(link).catch(() => {}) }, "Copy the address"), q || "",
      h("p", { class: "faint" }, "Anyone with an arcade types it in the Browser's address bar: the name is looked up on the chains their arcade reads.")));
  }

  // ---------- History and Bookmarks pages ----------
  // (A chain first, doge/123: a page of its own, not a site.)
  const siteOf = (a) => { a = String(a || "").toLowerCase(); return /^[a-z0-9_-]+\//.test(a) ? a : a.replace(/^[a-z0-9]+:/, "").split("/")[0]; };
  function historyPage(view, info) {
    info.replaceChildren(h("h3", {}, "History"), h("p", { class: "faint" }, "Kept in this browser only. Private tabs add nothing here."));
    const clear = (keep) => { seen = seen.filter(keep); save(SEEN, seen); historyPage(view, info); };
    const now = Date.now();
    view.replaceChildren(h("div", { class: "b-home" }, h("h2", { class: "x-h2" }, "History"),
      h("div", { class: "row" },
        h("button", { onclick: () => clear((x) => (x.at || 0) < now - 3600e3) }, "Clear the last hour"),
        h("button", { onclick: () => clear((x) => (x.at || 0) < now - 86400e3) }, "Clear the last day"),
        h("button", { onclick: () => { if (confirm("Clear all of the history?")) clear(() => false); } }, "Clear all")),
      seen.length ? h("div", { class: "b-hist" }, ...seen.map((x) => h("div", { class: "b-hist-row" },
        h("span", { class: "faint" }, x.at ? new Date(x.at).toLocaleString() : ""),
        h("span", { class: "link mono", onclick: () => go(x.a) }, shown(x.a)), x.t ? h("span", { class: "faint" }, x.t) : "",
        h("button", { class: "small", title: "Forget every visit to this site", onclick: () => clear((y) => siteOf(y.a) !== siteOf(x.a)) }, "Forget this site"))))
        : note("Nothing visited yet.")));
  }
  function marksPage(view, info) {
    info.replaceChildren(h("h3", {}, "Bookmarks"), h("p", { class: "faint" }, "Kept in this browser only. Export them to take them to another."));
    const meta = (a) => markMeta[a] || {};
    const keep = () => { save(MARKS, marks); save(MARKMETA, markMeta); save(FOLDERS, folders); };
    const setFolder = (a, f) => { markMeta[a] = { ...meta(a), folder: f }; keep(); };
    const redraw = () => marksPage(view, info);
    const groups = ["", ...folders];
    const folderSel = (a) => h("select", { "aria-label": "Folder", onchange: (e) => { setFolder(a, e.target.value); redraw(); } },
      ...groups.map((f) => h("option", { value: f, selected: (meta(a).folder || "") === f }, f || "No folder")));
    const rowOf = (a) => h("div", { class: "b-hist-row" }, h("span", { class: "link mono", onclick: () => go(a) }, shown(a)), folderSel(a),
      h("button", { class: "small", onclick: () => { marks = marks.filter((m) => m !== a); delete markMeta[a]; keep(); redraw(); } }, "Remove"));
    const sections = groups.map((f) => {
      const list = marks.filter((a) => (meta(a).folder || "") === f);
      if (!list.length && !f) return "";
      return h("div", { class: "b-places" }, h("h3", {}, f || "No folder", f ? h("button", { class: "small", onclick: () => {
        folders = folders.filter((x) => x !== f);
        for (const a of marks) if (meta(a).folder === f) markMeta[a] = { ...meta(a), folder: "" };
        keep(); redraw();
      } }, "Delete the folder") : ""), ...(list.length ? list.map(rowOf) : [h("div", { class: "faint" }, "Empty.")]));
    });
    const newF = h("input", { placeholder: "New folder", class: "b-filter", "aria-label": "New folder" });
    const io = h("textarea", { rows: 6, class: "b-io", placeholder: "Export puts your bookmarks here as text; paste bookmarks here and press Import." });
    const doImport = () => {
      try {
        const d = JSON.parse(io.value);
        for (const f of d.folders || []) if (typeof f === "string" && f.trim() && !folders.includes(f.trim())) folders.push(f.trim());
        for (const m of d.marks || []) {
          const a = typeof m === "string" ? m : m && m.a;
          if (typeof a !== "string" || !a.trim()) continue;
          if (!marks.includes(a)) marks.push(a);
          if (m && typeof m.folder === "string" && m.folder) { markMeta[a] = { ...meta(a), folder: m.folder }; if (!folders.includes(m.folder)) folders.push(m.folder); }
        }
        marks = marks.slice(0, 500);
        keep(); redraw();
      } catch (e) { alert(`Those aren't bookmarks: ${e.message || e}`); }
    };
    view.replaceChildren(h("div", { class: "b-home" }, h("h2", { class: "x-h2" }, "Bookmarks"),
      h("div", { class: "row" }, newF, h("button", { onclick: () => { const n = newF.value.trim(); if (n && !folders.includes(n)) { folders.push(n); keep(); } redraw(); } }, "Add a folder")),
      ...(marks.length || folders.length ? sections : [note("None yet: ☆ in the bar keeps a page here.")]),
      h("h3", {}, "Export and import"),
      h("div", { class: "row" },
        h("button", { onclick: () => { io.value = JSON.stringify({ arcade_bookmarks: 1, folders, marks: marks.map((a) => ({ a, folder: meta(a).folder || "" })) }, null, 1); io.select(); } }, "Export"),
        h("button", { onclick: doImport }, "Import")),
      io));
  }

  // ---------- the Home curator: whose on-chain Home index (arcade-home) this Browser follows ----------
  // An index lists sites and the ones it leaves off Home ("excluded", with a reason and an appeal). Left off, never
  // blocked: opening such a site shows a red notice here and the page still opens.
  // None until the person picks one (review of #145: a default curator would decide the red notices every Browser
  // shows, for whoever holds that name); arctest:home.arcade is offered as a suggestion.
  const CURATOR = "arcade.browse.curator", CURATOR_SUGGESTED = "arctest:home.arcade";
  const curator = () => { try { return localStorage.getItem(CURATOR) || ""; } catch { return ""; } };
  let curIx = { key: "", at: 0, p: null };
  function curatorIndex() {
    const key = curator();
    if (!key) return Promise.resolve(null);
    if (curIx.key === key && Date.now() - curIx.at < 600000 && curIx.p) return curIx.p;
    const [chain, name] = key.includes(":") ? key.split(":", 2) : ["", key];
    const get = (url) => fetch(url).then((x) => { if (!x.ok) throw new Error(String(x.status)); return x.json(); });
    const json = (id) => get(`${httpBase}/content/${id}`);
    // The site's own /index.json (a deploy v2 on ARCADE maps it by path; a coin chain's record names it as a page);
    // else, by the record's pages, as before deploys were served by path.
    const byRecord = () => api("explorer.browse", chain ? { address: name, chain } : { address: name })
      .then((r) => { if (r.status !== 200 || !r.deploy) throw new Error("no deploy"); return json(r.deploy); })
      .then((rec) => { const x = rec.pages && rec.pages["/index.json"]; const id = x && (x.id || x); if (!id) throw new Error("no index"); return json(id); });
    const p = (chain ? get(`${httpBase}/site/${chain}/${name}/index.json`).catch(byRecord) : byRecord())
      .then((ix) => (ix && ix.p === "arcade-home" ? ix : null))
      .catch(() => null);
    curIx = { key, at: Date.now(), p };
    return p;
  }
  function curatorPage(view, info) {
    info.replaceChildren(h("h3", {}, "Home curator"), h("p", { class: "faint" }, "Any arcade may publish a Home index. The one you pick decides which sites its Home leaves off, and this Browser says so when you open one. Nothing is blocked."));
    const input = h("input", { class: "b-filter", value: curator(), spellcheck: "false", "aria-label": "Curator (chain:name)" });
    const said = h("p", { class: "faint" });
    const use = h("button", { class: "primary" }, "Use this curator");
    const none = h("button", {}, "No curator");
    none.onclick = () => { try { localStorage.removeItem(CURATOR); } catch { /* private */ } curIx = { key: "", at: 0, p: null }; input.value = ""; said.textContent = "No curator: no site is said to be left off Home."; };
    use.onclick = () => {
      const v = input.value.trim().toLowerCase();
      if (!/^([a-z0-9]+:)?([a-z0-9-]+\.)+[a-z0-9-]+$/.test(v)) { said.textContent = "A name, like arctest:home.arcade"; return; }
      try { localStorage.setItem(CURATOR, v); } catch { /* private */ }
      curIx = { key: "", at: 0, p: null };
      said.textContent = "Reading its index…";
      curatorIndex().then((ix) => { said.textContent = ix ? `Its index lists ${(ix.newest || []).length} sites and leaves ${(ix.excluded || []).length} off Home (updated ${new Date((ix.at || 0) * 1000).toLocaleString()}).` : "Its index isn't readable here: not known."; });
    };
    const suggest = h("button", {}, `Use ${CURATOR_SUGGESTED}`);
    suggest.onclick = () => { input.value = CURATOR_SUGGESTED; use.onclick(); };
    view.replaceChildren(h("div", { class: "b-home" }, h("h2", { class: "x-h2" }, "Home curator"),
      h("p", {}, "Whose Home index this Browser follows. None until you pick one; ", h("span", { class: "mono" }, CURATOR_SUGGESTED), " is one you can pick."),
      input, h("div", { class: "b-mint-row" }, use, suggest, none), said));
  }
  function permsPage(view, info) {
    info.replaceChildren(h("h3", {}, "Site permissions"), h("p", { class: "faint" }, "Sites you let see this wallet's address. Each payment or mint is still asked one at a time."));
    const keys = Object.keys(perms);
    view.replaceChildren(h("div", { class: "b-home" }, h("h2", { class: "x-h2" }, "Site permissions"),
      keys.length ? h("div", { class: "b-hist" }, ...keys.map((k) => h("div", { class: "b-hist-row" },
        h("span", { class: "link mono", onclick: () => go(k) }, shown(k)),
        h("span", { class: "faint" }, `sees your address on ${Object.keys(perms[k].chains || {}).join(", ") || "—"}`),
        h("button", { class: "small", onclick: () => { delete perms[k]; save(PERMS, perms); permsPage(view, info); } }, "Remove"))))
        : note("No site has asked yet.")));
  }

  // ---------- what sites and games saved here (sitesaves.rs) ----------
  // The sandbox gives a site no localStorage, so the arcade puts one in its page, asked for with the site's pass: never in
  // a private tab, nor for a live mirror (a website). What the page saves comes here as a message and is handed on.
  async function withSaves(path, site) {
    if (tabs[act]?.priv || !site) return path;
    try {
      // (What it saved just now, first; not waited on for long.)
      await Promise.race([Promise.all([...saving.values()].map((s) => s.done)), new Promise((ok) => setTimeout(ok, 3000))]);
      const r = await api("browse.saves_pass", { site }); return r.pass ? `${path}${path.includes("?") ? "&" : "?"}saves=${r.pass}` : path;
    } catch { return path; }
  }
  // A site about to be left is closed before its frame is taken away: many save only then, and a frame taken away isn't heard.
  // (Its last words come just after the blank page that takes its place.)
  async function closeSite(view) {
    const f = view.querySelector('iframe[src*="saves="]');
    if (!f) return;
    await new Promise((done) => { f.onload = () => setTimeout(done, 80); setTimeout(done, 400); try { f.contentWindow.location.replace("about:blank"); } catch { done(); } });
  }
  // Which frame each pass went to. Every sandboxed page's origin is "null", so a message is told by its window: only the
  // frame given a pass may save with it (not a page that frame framed, nor another frame that learned the pass). A frame's
  // window stays the same while it goes from page to page and as it closes, so its last words still count.
  const given = new WeakMap();
  const hand = (f, src) => { const m = /[?&]saves=([^&#]+)/.exec(src); if (m && f.contentWindow) given.set(f.contentWindow, m[1]); };
  // One save at a time for each site; what it saves meanwhile goes together in the next. (The arcade checks the pass too.)
  const saving = new Map();
  window.addEventListener("message", (ev) => {
    const d = ev.data;
    if (!d || typeof d !== "object" || d.arcade !== "saves" || d.v !== 1 || typeof d.pass !== "string" || d.pass.length > 1000 || !d.items || typeof d.items !== "object") return;
    if (!ev.source || given.get(ev.source) !== d.pass) return;
    const s = saving.get(d.pass) || { items: {}, busy: false };
    saving.set(d.pass, s);
    for (const k of Object.keys(d.items)) Object.defineProperty(s.items, k, { value: d.items[k], enumerable: true, configurable: true, writable: true });
    s.title = typeof d.title === "string" ? d.title.slice(0, 120) : "";
    if (!s.busy) s.done = putSaves(d.pass, s);
  });
  async function putSaves(pass, s) {
    s.busy = true;
    while (Object.keys(s.items).length) {
      const items = s.items;
      s.items = {};
      try { await api("browse.saves_put", { pass, saved: items, title: s.title }); } catch { /* refused (too much, or turned off): the page keeps its own copy */ }
    }
    saving.delete(pass);
  }
  // What a key seems to hold, by its name: a site names its keys as it likes.
  const saveKind = (k) => /pet|tama|creature/i.test(k) ? "Chain pet" : /(^|[._-])(hs|hi|best|top)([._-]|$)|score/i.test(k) ? "High score"
    : /mute|sound|sfx|vol|music|theme|lang|setting|option|pref/i.test(k) ? "Setting" : /lvl|level|save|progress|state|game/i.test(k) ? "Game progress" : "Saved data";
  async function savesPage(view, info, stale) {
    info.replaceChildren(h("h3", {}, "Saved games and sites"), h("p", { class: "faint" }, "Kept on this computer only. Each site sees only what it saved itself. Private tabs save nothing."));
    const d = await api("browse.saves");
    if (stale()) return;
    const again = () => savesPage(view, info, stale).catch((e) => alert(e.message || String(e)));
    const box = h("input", { type: "checkbox", id: "b-saves-on", checked: d.on });
    box.onchange = async () => { try { await api("browse.saves_set", { on: box.checked }); } catch (e) { alert(e.message || String(e)); } if (!stale()) again(); };
    const del = async (site, key) => { try { await api("browse.saves_delete", key === undefined ? { site } : { site, key }); } catch (e) { alert(e.message || String(e)); } if (!stale()) again(); };
    const size = (n) => n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(1)} kB` : `${(n / 1048576).toFixed(1)} MB`;
    const one = (s) => {
      const i = s.site.indexOf("/"), chain = s.site.slice(0, i), name = s.site.slice(i + 1), insc = chain === "insc";
      const kinds = [...new Set(s.items.map((x) => saveKind(x.key)))];
      return h("details", { class: "b-save" },
        h("summary", {}, h("b", { translate: "no" }, s.title || (insc ? shortId(name) : name)), " ", h("span", { class: "faint mono" }, insc ? shortId(name) : `${chain}:${name}`), " ",
          ...kinds.map((k) => h("span", { class: "chip" }, k)), h("span", { class: "faint" }, ` ${size(s.size)} · ${new Date(s.at * 1000).toLocaleString()}`)),
        h("div", { class: "b-hist" }, ...s.items.map((x) => h("div", { class: "b-hist-row" }, h("b", {}, saveKind(x.key)), h("span", { class: "mono" }, x.key),
          h("span", { class: "faint mono b-save-text" }, x.text + (x.size > [...x.text].length ? "…" : "")), h("button", { class: "small", onclick: () => del(s.site, x.key) }, "Delete")))),
        h("div", { class: "row" }, h("button", { onclick: () => go(insc ? name : `${chain}:${name}`) }, "Open"),
          h("button", { onclick: () => { if (confirm("Delete everything this site saved here? A pet or a score in it is gone for good.")) del(s.site); } }, "Delete all of this site")));
    };
    view.replaceChildren(h("div", { class: "b-home" }, h("h2", { class: "x-h2" }, "Saved games and sites"),
      h("label", { class: "sw" }, box, " Use local storage for games: let games, pets and sites on chain save here"),
      d.sites.length ? h("div", {}, ...d.sites.map(one)) : note("Nothing is saved yet.")));
  }

  // A site's earlier deploys: the newest is the site; an earlier one opens in place from /lib/<chain>/~<deploy>/.
  function versions(r, view) {
    const list = (r.history || []).filter((x) => x.kind === "deploy" && x.id);
    if (list.length < 2) return "";
    const sel = h("select", { "aria-label": "Version", onchange: (e) => {
      const i = Number(e.target.value);
      if (i === 0) { show(cur, true); return; }
      const x = list[i];
      view.replaceChildren(h("div", { class: "b-old" }, `An earlier version: deploy ${shortId(x.id)}${x.h ? `, block ${fmtN(x.h)}` : ""}. The newest is the site.`),
        frame(`/lib/${encodeURIComponent(r.chain || "")}/~${x.id}/`, `${r.name} (an earlier version)`));
    } }, ...list.map((x, i) => h("option", { value: i }, i === 0 ? "Newest" : `${shortId(x.id)}${x.h ? ` · block ${fmtN(x.h)}` : ""}`)));
    return row("Version", sel);
  }

  // ---------- going somewhere ----------
  // Looks like something that must stay secret: three words or more (recovery words), or a private key (a long run of its
  // letters, in quotes or behind a label too; an id, a hash and a bech32 address are none). Never looked up anywhere.
  const secret = (q) => /\S[\s,;]+\S+[\s,;]+\S/.test(q) || /0x[0-9a-f]{64}/i.test(q)
    || (/[1-9A-HJ-NP-Za-km-z]{51,}/.test(q) && !/^([a-z0-9_-]+[:/])?([0-9a-f]{64}(i\d+)?|[a-z]{2,10}1[a-z0-9]{38,90})$/.test(q) && !/^[0-9a-f]{64}(i\d+)?$/i.test(q) && !/\.[a-z]/i.test(q));
  const unasked = (view) => view.replaceChildren(note("That isn't an address here, and nobody was asked about it. The guide in the menu lists what you can type; the Explorer searches by words."));
  // ---------- what the Arcade Browser's Web3 bar takes ----------
  // Every chain this arcade keeps or borrows (chains.list), for chain/what and for asking each chain at once.
  // Read again after a minute (a chain may have been installed), waited on for 4 s at most; a failed read isn't kept.
  let here = null, hereAt = 0, hereAsk = null;
  async function chainsHere() {
    if (here && Date.now() - hereAt < 60_000) return here;
    hereAsk = hereAsk || api("chains.list").then((l) => { here = (l.chains || l || []).filter((c) => c.installed || c.borrowed); hereAt = Date.now(); }).catch(() => {}).finally(() => { hereAsk = null; });
    await Promise.race([hereAsk, new Promise((ok) => setTimeout(ok, 4000))]);
    return here || [];
  }
  // "doge", "Dogecoin", "dgb-testnet" → its key, when this arcade reads that chain (the Browse list's chains too).
  function chainKey(s) {
    const t = String(s || "").toLowerCase(), flat = t.replace(/[\s_-]/g, "");
    if (chainNames[t]) return t;
    const c = (here || []).find((x) => x.key === t || x.key === flat || String(x.name || "").toLowerCase().replace(/[\s_-]/g, "") === flat);
    return c ? c.key : null;
  }
  const chainName = (k) => chainNames[k] || ((here || []).find((x) => x.key === k) || {}).name || k;
  // "doge/…": the Arcade Browser's form, the chain first. Its meanings are the Arcade Browser's (doge/123 is a block),
  // while v1's own doge:123 stays an inscription number.
  async function onChain(k, rest, view, info, stale) {
    const sel = $("b-chain");
    if ([...sel.options].some((o) => o.value === k)) sel.value = k;
    if (!rest) return home(view, info, stale);
    if (rest.startsWith("@")) return explorerHop("tag", rest.slice(1), k, `${k}/${rest}`, view);
    if (IID.test(rest)) return inscription(rest.toLowerCase(), k, view, info, stale);
    if (rest.includes(".") && !rest.startsWith("$")) return site(rest, k, view, info, stale);
    return lookup(rest, k, `${k}/${rest}`, view, info, stale);
  }
  // A page of the Explorer: it opens there (its Back comes back here), and this tab says so with a way back to it.
  function explorerHop(kind, id, k, addr, view) {
    // A Web3 tab brought back, or an answer that came after the user went to another screen: it says what it holds, and the
    // Explorer isn't opened.
    const back = restSeq === seq || !root.classList.contains("on");
    if (!back) remember(addr, "");
    view.replaceChildren(h("div", { class: "x-empty" }, `${addr} ${back ? "is a page of the Explorer" : "opened in the Explorer"}${k ? " on " + chainName(k) : ""}. `,
      h("span", { class: "link", onclick: () => openExplorer(kind, id, k) }, back ? "Open it" : "Open it again")));
    if (!back) openExplorer(kind, id, k);
  }
  // Ask every chain here at once (each up to 6 s): the keys of those that answer.
  async function chainsWith(cmd, req) {
    const list = await chainsHere();
    const within = (p) => Promise.race([p, new Promise((_, no) => setTimeout(() => no(new Error("slow")), 6000))]);
    const r = await Promise.allSettled(list.map((c) => within(api(cmd, Object.assign({ chain: c.key }, req))).then(() => c.key)));
    return r.filter((x) => x.status === "fulfilled").map((x) => x.value);
  }
  // One chain has it: opened. Several: a choice, as the Arcade Browser's menu under its bar. None: said.
  function pickChain(keys, question, none, open, view) {
    if (!keys.length) { view.replaceChildren(note(none)); return; }
    if (keys.length === 1) return open(keys[0]);
    view.replaceChildren(h("div", { class: "b-home" }, h("h3", {}, question),
      h("div", { class: "b-grid" }, ...keys.map((k) => h("button", { class: "b-choice", onclick: () => { restSeq = 0; open(k); } }, h("b", {}, chainName(k)), h("span", { class: "mono faint" }, k))))));
  }
  // What isn't a name: a $tick, a block number, an #inscription number, a txid or an address, on chain `k` (or found).
  async function lookup(q, k, addr, view, info, stale) {
    let m;
    if ((m = q.match(/^\$([^\s/]{1,64})$/))) {
      const tick = m[1].toLowerCase();
      if (k) { await api("explorer.token", { chain: k, tick, n: 1 }); if (!stale()) explorerHop("token", tick, k, addr, view); return; }
      view.replaceChildren(loader(addr, `Searching all chains…`));
      const keys = await chainsWith("explorer.token", { tick, n: 1 });
      if (!stale()) pickChain(keys, `$${tick} is on these chains: which one?`, `No chain here has the ticker $${tick}.`, (c) => explorerHop("token", tick, c, `${c}/$${tick}`, view), view);
      return;
    }
    if ((m = q.match(/^#(\d{1,12})$/))) {
      const n = m[1];
      if (k) { const i = await api("explorer.inscription", { chain: k, id: n }); if (!stale()) await inscription(i.id, k, view, info, stale, i); return; }
      view.replaceChildren(loader(addr, `Searching all chains…`));
      const keys = await chainsWith("explorer.inscription", { id: n });
      if (stale()) return;
      // On one chain only: shown in place, so Back leads to where the user was.
      if (keys.length === 1) return show(`${keys[0]}:${n}`, quietSeq === seq, restSeq === seq);
      pickChain(keys, `Inscription #${fmtN(n)}: which chain's?`, `No chain here has inscription #${fmtN(n)}.`, (c) => go(`${c}:${n}`), view);
      return;
    }
    if (/^\d{1,10}$/.test(q.replace(/,/g, ""))) {
      const n = q.replace(/,/g, "");
      if (k) return explorerHop("block", n, k, addr, view);
      view.replaceChildren(loader(addr, `Searching all chains…`));
      const keys = await chainsWith("explorer.block", { id: n });
      if (!stale()) pickChain(keys, `Block ${fmtN(n)}: which chain's?`, `No chain here has reached block ${fmtN(n)} yet.`, (c) => explorerHop("block", n, c, `${c}/${n}`, view), view);
      return;
    }
    // (The search below asks other arcades too: no name, ticker, transaction or address has a space.)
    if (/[\s,;]/.test(q) || q.length > 100) return unasked(view);
    // A txid, an address or anything else: the Explorer's own search, which looks on the other chains too.
    view.replaceChildren(loader(addr, `Looking it up…`));
    let r;
    try { r = await api("explorer.search", Object.assign({ q }, k ? { chain: k } : {})); }
    catch (e) { if (!stale()) view.replaceChildren(note(`"${q}" isn't something this arcade can find: ${e.message || e}. The guide in the menu lists what you can type.`)); return; }
    if (stale()) return;
    // One answer is shown in place (no second step in Back); a pick from several is a step of its own.
    const open = (kind, id, c) => kind === "inscription" ? go(IID.test(id) ? id : `${c || k || ""}:${id}`.replace(/^:/, ""))
      : kind === "name" ? go(`${c || k ? (c || k) + ":" : ""}${id}`)
      : explorerHop(kind, id, c || k, addr, view);
    if (r.kind === "inscription" && !IID.test(r.id) && (r.chain || k)) return show(`${r.chain || k}:${r.id}`, quietSeq === seq, restSeq === seq);
    if (r.kind === "inscription" && IID.test(r.id)) return inscription(r.id.toLowerCase(), r.chain || k, view, info, stale);
    if (r.kind === "name") return site(r.id, r.chain || k || "", view, info, stale);
    if (r.kind !== "results") return open(r.kind, r.id, r.chain);
    const items = r.items || [];
    if (!items.length) { view.replaceChildren(note(`Nothing found for "${q}".`)); return; }
    view.replaceChildren(h("div", { class: "b-home" }, h("h3", {}, `"${q}" could be any of these: which one?`),
      h("div", { class: "b-grid" }, ...items.map((it) => h("button", { class: "b-choice", onclick: () => { restSeq = 0; open(it.kind, it.id, it.chain); } },
        h("b", {}, it.label || it.id), h("span", { class: "faint" }, it.what || it.kind))))));
  }
  // The guide: what the bar takes (arcade://welcome in the Arcade Browser).
  function guidePage(view, info) {
    const rows = [
      ["frog.doge, frog.doge/about", "a name's site (or a page of it), on the chain that has the name"],
      ["doge/frog.doge", "that name on Dogecoin only (any chain's key or name first)"],
      ["all/frog.doge", "every chain's version of the name"],
      ["@name", "an ARCADE member's page"],
      ["$tick, doge/$tick", "a token (with no chain in front, on each chain that has it)"],
      ["123456, doge/123456", "a block"],
      ["#1000, doge/#1000", "an inscription by its number"],
      ["<txid>i0", "an inscription by its id"],
      ["64 hex characters", "a transaction (or a block, by its hash)"],
      ["an address", "its balance, inscriptions, tokens and history"],
      ["doge/", "Home, with Dogecoin picked"],
      ["web3://store, web3://inscribe", "the App Store (Apps), the Inscribe tab"],
      ["arcade://welcome", "this guide"]];
    info.replaceChildren(h("div", { class: "b-places" }, h("h3", {}, "Keys"),
      ...[["Ctrl+T", "new tab"], ["Ctrl+Shift+N", "new private tab"], ["Ctrl+W", "close the tab"], ["Ctrl+Tab", "next tab"], ["Ctrl+L", "the address bar"],
        ["Ctrl+D", "bookmark"], ["Ctrl+H", "history"], ["F5", "reload"], ["Alt+← / →", "back, forward"]].map(([a, b]) => h("div", { class: "b-place" }, h("b", { class: "mono" }, a), " ", b))));
    view.replaceChildren(h("div", { class: "b-home" },
      h("h2", { class: "x-h2" }, "What you can type"),
      h("p", { class: "faint" }, "The same as the Arcade Browser's Web3 bar, so one habit works in both. A web3:// in front is fine. Put a chain in front (doge/…) to look a number, a $ticker or an address up on it; without one, every chain this arcade reads is asked."),
      h("div", { class: "x-tbl" }, h("table", {}, h("thead", {}, h("tr", {}, h("th", {}, "Type"), h("th", {}, "To open"))), h("tbody", {}, ...rows.map(([a, b]) => h("tr", {}, h("td", { class: "mono" }, h("span", { class: "link", onclick: () => { const box = document.documentElement.classList.contains("rs") ? $("rs-url") : $("b-q"); box.focus(); box.value = a.split(",")[0].replace("<txid>i0", "").trim(); } }, a)), h("td", {}, b))))))));
  }

  function go(addr) {
    addr = typed(addr);
    if (addr === cur && addr) return show(addr);
    if (cur !== null) back.push(cur);
    fwd.length = 0;
    return show(addr);
  }
  // The box shown while an address opens, as the Arcade Browser shows it: the logo in a turning ring, the address, and
  // what is being done (a name with no chain is looked for on every chain; with one, only that chain's site is loaded).
  function loader(addr, what) {
    const chainOf = (addr || "").match(/^([a-z0-9]+):/i)?.[1]?.toLowerCase();
    const name = addr && !IID.test(addr) && addr.includes(".");
    const say = what ? what : !addr || chainOf === "all" || (name && !chainOf) ? "Searching all chains…" : name ? "Loading site…" : "Loading…";
    return h("div", { class: "b-load", role: "status" },
      h("div", { class: "b-load-ring" }, h("img", { src: "rs-logo.png", alt: "" })),
      h("b", {}, addr ? shown(addr) : "Every site"), h("p", {}, say));
  }
  async function show(addr, quiet, rest) {
    build();
    const my = ++seq;
    quietSeq = quiet ? my : 0; restSeq = rest ? my : 0;
    loadedAt = 0;
    pageSite = null;
    dropProposal();
    if (askCard) { askCard.remove(); askCard = null; }
    cur = addr;
    const stale = () => my !== seq;
    await base();
    // A chain named first by a name of its own ("Dogecoin/frog.doge"): known once the chains are read.
    if (CHAINED.test(addr || "")) { await chainsHere(); if (stale()) return; addr = cur = typed(addr); }
    if (stale()) return;
    paintBar(null, true);
    const view = $("b-view"), info = $("b-info");
    await closeSite(view);
    if (stale()) return;
    view.replaceChildren(loader(addr));
    info.replaceChildren(); $("b-body").classList.remove("rs-hide", "rs-info");
    try {
      let m;
      const tr = $("b-trust");
      if (tr) { tr.className = "b-trust"; tr.title = ""; }
      shownPath = null;
      if (secret(addr || "")) unasked(view);
      else if (!addr || addr === "home") await home(view, info, stale);
      else if (addr === "history") historyPage(view, info);
      else if (addr === "bookmarks") marksPage(view, info);
      else if (addr === "permissions") permsPage(view, info);
      else if (addr === "saves") await savesPage(view, info, stale);
      else if (addr === "curator") curatorPage(view, info);
      else if (addr === "guide") guidePage(view, info);
      else if (addr === "store") { view.replaceChildren(note("The App Store is in Apps.")); if (restSeq !== my) { goTab("apps"); document.querySelector('#ap2-views button[data-v="store"]')?.click(); } }
      else if (/^inscribe(\/.*)?$/i.test(addr) && !tabShown("inscribe")) view.replaceChildren(note("Inscribe isn't there for the chain picked."));
      else if (/^inscribe(\/.*)?$/i.test(addr)) { view.replaceChildren(note("Inscribe is a screen of its own.")); if (restSeq !== my) goTab("inscribe"); }
      else if ((m = addr.match(/^(?:inscription|content)\/([0-9a-f]{64}i\d+)$/i))) await inscription(m[1].toLowerCase(), null, view, info, stale);
      else if ((m = addr.match(/^([a-z][a-z0-9_-]{1,20})\/(.*)$/i)) && (await chainsHere(), chainKey(m[1]))) await onChain(chainKey(m[1]), m[2].trim(), view, info, stale);
      else if (addr.startsWith("@")) explorerHop("tag", addr.slice(1), null, addr, view);
      else if (IID.test(addr)) await inscription(addr.toLowerCase(), null, view, info, stale);
      else if ((m = addr.match(/^all:(.+)$/i))) await everyChain(m[1].trim(), view, info, stale);
      else if ((m = addr.match(/^([a-z0-9]+):(\d+)$/i))) {
        const i = await api("explorer.inscription", { chain: m[1].toLowerCase(), id: m[2] });
        if (stale()) return;
        await inscription(i.id, m[1].toLowerCase(), view, info, stale, i);
      }
      else if ((m = addr.match(/^([a-z0-9]+):(.+)$/i)) && m[2].includes(".") && !/^\$/.test(m[2])) await site(m[2], m[1].toLowerCase(), view, info, stale);
      else if ((m = addr.match(/^([a-z0-9]+):(.+)$/i)) && (await chainsHere(), chainKey(m[1]))) await lookup(m[2].trim(), chainKey(m[1]), addr, view, info, stale);
      else if (addr.includes(".") && !/^\$/.test(addr)) await site(addr, "", view, info, stale);
      else await lookup(addr, null, addr, view, info, stale);
    } catch (e) {
      if (!stale()) view.replaceChildren(note(e.message || String(e), "bad"));
    }
  }
  const note = (text, cls) => h("div", { class: "x-empty" + (cls ? " " + cls : "") }, text);
  function remember(addr, title) {
    if (quietSeq === seq) return;   // a page's own redirect at load: not a place the user went
    if (tabs[act]?.priv) return;    // a private tab keeps no history
    seen = [{ a: addr, t: title || "", at: Date.now() }, ...seen.filter((s) => s.a !== addr)].slice(0, 500);
    save(SEEN, seen);
  }
  // The page itself: sandboxed as the Explorer runs an inscription (scripts only, an opaque origin, only /content/).
  const SANDBOX = "allow-scripts allow-pointer-lock";
  const cardsDown = () => { dropProposal(); if (askCard) { askCard.remove(); askCard = null; } };
  const unnamed = () => { pageSite = null; shownPath = null; cardsDown(); };
  // The page still loading for the first time: whose page it is is known only until it is used while loading. A link
  // followed adds to the window's history; a page that only takes the focus as it starts (a game, for its keys) doesn't.
  // At a full history (browsers keep 50) the focus alone decides.
  const FULL = 50;
  let loading = null, used = false, before = 0, clean = -1;
  function firstLoad(f) {
    // Start from a fresh entry, at the first page and once any were made since.
    if (history.length !== clean) {
      try { history.pushState(null, ""); } catch { /* not in this window */ }
      clean = history.length;
    }
    loading = f; used = false; before = history.length;
  }
  function usedYet() {
    if (!loading) return;
    used = used || document.activeElement === loading;
    if (used && (history.length !== before || before >= FULL)) unnamed();
  }
  window.addEventListener("blur", usedYet);
  // (After going back, the focus alone decides.)
  window.addEventListener("popstate", () => { before = FULL; clean = -1; usedYet(); });
  // (Before the listeners below: what a page asks is judged by whose page it is.)
  window.addEventListener("message", (ev) => { if (loading && ev.source === loading.contentWindow) usedYet(); });
  function frame(path, title) {
    const f = h("iframe", { class: "b-frame", src: httpBase + path, sandbox: SANDBOX, referrerpolicy: "no-referrer", title });
    // A sandboxed page can take its own frame elsewhere (a plain link to /site/<chain>/other.arcade/, a script
    // setting location): the window stays the same, so its messages are still taken, but it is no longer the site
    // this Browser opened. From the second load on, whose page it is isn't known: an open proposal is dropped, and a
    // later one is reviewed with no site named (yellow, "who asks can't be shown"), never under the first site's name.
    let loads = 0;
    firstLoad(f);
    f.addEventListener("load", () => {
      if (!f.isConnected || f.hidden) return;   // (hidden: the blank page it closes with, common.js closeFrame)
      loadedAt = Date.now();
      if (loading === f) { usedYet(); loading = null; }
      if (++loads > 1) unnamed();
    });
    // Put away while the window has a box for something private (common.js), then loaded again from its own address, in a
    // new window: its cards go with it, and its saves pass is that window's.
    f.addEventListener("frame:away", cardsDown);
    f.addEventListener("frame:back", () => { loads = 0; loadedAt = 0; firstLoad(f); hand(f, f.src); });
    return f;
  }
  // Who an answer came from when it wasn't this arcade's own index (looked_up_by {node, tag}): as plain text.
  const lender = (by) => by && typeof by === "object" ? (by.tag ? "@" + String(by.tag) : shortId(String(by.node || "")) || "another arcade") : "";
  const lookedUp = (by) => by && typeof by === "object" ? vouchLine("yellow", `looked up by ${lender(by)}, not checked here`) : "";
  function trust(id) {
    const out = h("span", { class: "faint" }, "checking…");
    fetch(`${httpBase}/content/${id}`, { method: "HEAD" }).then((r) => {
      const t = r.ok ? r.headers.get("X-Arcade-Trust") || "grey" : "red";
      const why = !r.ok ? "Not shown: arcades on the mesh sent different bytes for it, or none could send them."
        : t === "green" ? "Read from the chain (its own transactions, checked here), or two arcades sent the same."
        : t === "yellow" ? "One arcade's word: its transactions couldn't be read here to check it."
        : "Nobody vouched for it.";
      out.replaceWith(vouchLine(t, why));
    }).catch(() => out.replaceWith(h("span", { class: "faint" }, "—")));
    return out;
  }
  const row = (k, v) => v === "" || v == null ? "" : h("div", { class: "b-kv" }, h("span", { class: "faint" }, k), h("span", {}, v));
  const ilink = (id, chainKey, label) => id ? h("span", { class: "link mono", title: id, onclick: explorerAt("inscription", id, chainKey) }, label || shortId(id)) : "—";

  // ---------- a name's site ----------
  async function site(addr, chain, view, info, stale, liveOk) {
    const r = await api("explorer.browse", chain ? { address: addr, chain } : { address: addr });
    if (stale()) return;
    const ck = r.chain_key || chain;
    if (r.status === 300) {
      view.replaceChildren(h("div", { class: "b-choices" },
        h("h2", { class: "x-h2" }, `${r.name} has a site on more than one chain`),
        h("p", { class: "faint" }, "Each chain has its own winner of a name. Pick one:"),
        ...(r.choices || []).map((c) => h("button", { class: "b-choice", onclick: () => go(`${c.chain_key || c.chain}:${r.name}${r.path && r.path !== "/" ? r.path : ""}`) },
          h("b", {}, c.chain_key || c.chain), h("span", { class: "faint mono" }, " held by " + shortId(c.holder || "")), lookedUp(c.looked_up_by)))));
      return;
    }
    pageSite = r.name ? { name: r.name, chain: ck || "", holder: r.holder || "" } : null;
    if (r.name) curatorIndex().then((ix) => {
      const x = ix && (ix.excluded || []).find((e) => e.name === r.name && (!e.chain || e.chain === ck));
      if (!x || stale()) return;
      $("b-info")?.prepend(h("div", { class: "b-mint-warn red" }, `${curator()} leaves this site off its Home: ${x.verdict}${x.reason ? ` (${x.reason})` : ""}. It opens anyway; nothing is blocked.`, x.appeal ? h("div", { class: "faint" }, x.appeal) : ""));
    });
    // The side panel: what the Explorer knows of the name and its site.
    const pages = (r.paths || []).filter((p) => p !== r.path);
    info.replaceChildren(
      h("h3", {}, r.name || addr),
      // Holder, claim and record below are another arcade's word when this arcade doesn't keep the chain's names.
      lookedUp(r.looked_up_by),
      row("Chain", ck ? h("span", { class: "chip" }, ck) : ""),
      row("Holder", r.holder ? h("span", { class: "link mono", title: r.holder, onclick: explorerAt("address", r.holder, ck) }, shortId(r.holder)) : ""),
      row("Name claim", r.claim ? ilink(typeof r.claim === "string" ? r.claim : r.claim.id, ck) : ""),
      row("Site record", r.page ? ilink(r.page, ck, r.number != null ? `#${fmtN(r.number)}` : null) : ""),
      // A deploy (v2): the inscription that maps this name's paths to its files (blocks), each an Arcade inscription.
      row("Deploy", r.deploy ? h("span", {}, ilink(r.deploy, ck), (r.history || []).filter((x) => x.kind !== "moved").length > 1 ? ` · ${r.history.filter((x) => x.kind !== "moved").length} deploys so far` : "") : ""),
      row("This page", r.inscription ? ilink(r.inscription, ck) : r.kind ? h("span", {}, r.kind === "app" ? "an App Store app" : r.kind === "deploy" ? "a file of its deploy" : r.kind === "mirror" ? "a live mirror" : r.kind === "text" ? "text in the record" : "HTML in the record") : ""),
      r.inscription ? row("Bytes", trust(r.inscription)) : "",
      versions(r, view),
      piecesBox(r.inscription || r.deploy || r.page, ck, stale),
      pages.length ? h("div", { class: "b-pages" }, h("div", { class: "faint" }, "Other pages"), ...pages.map((p) => h("span", { class: "link mono", onclick: () => go(`${ck ? ck + ":" : ""}${r.name}${p === "/" ? "" : p}`) }, p))) : "",
      r.name ? h("button", { class: "small", onclick: explorerAt("name", r.name, ck) }, "Name in the Explorer") : "",
      r.launch && ck === "arctest" ? mintPanel(r.launch, stale) : "");
    if (r.status !== 200) {
      const sug = (r.suggest || []).map((s) => h("span", { class: "link mono", onclick: () => go(s) }, s));
      view.replaceChildren(h("div", { class: "x-empty" }, r.detail || "Not found.",
        sug.length ? h("div", { class: "b-sug" }, "Did you mean ", ...sug.flatMap((s, k) => k ? [" or ", s] : [s]), "?") : "",
        r.claim ? h("p", { class: "faint" }, "Its holder can make it a site: a \"mesh\" record naming a page for /, inscribed from the address that holds the name.") : ""));
      return;
    }
    if (r.kind === "app" && r.app) {
      await appDoor(r, ck, view, stale);
      remember(cur, r.name);
      return;
    }
    // A live mirror loads through /site (live first, its inscribed copy when the live site doesn't answer).
    const path = r.kind === "mirror" ? r.url : r.inscription ? `/content/${r.inscription}` : r.url;
    // An answer without the page's address (an arcade from before text pages had one): said, never loaded as "undefined".
    if (typeof path !== "string" || !path.startsWith("/")) {
      view.replaceChildren(note(`${r.name || addr} has a page here, but the arcade that answered didn't say where to load it from. Update that arcade, or open the name in the Explorer.`, "bad"));
      return;
    }
    // A live mirror is the web, not the chain: this arcade fetches it, and that host then sees this arcade's address.
    // Nothing is fetched until the user says so for the host (explorer.browse_live; the arcade serves the inscribed
    // copy till then, whoever links here), so no page can send a viewer's arcade to a host by redirecting to a mirror.
    if (r.kind === "mirror" && r.mirror && !r.mirror.allowed && !liveOk) {
      const hostName = host(r.mirror.url), n0 = chainNotice(r, ck);
      const live = h("button", { class: "primary" }, `Load ${hostName} live`);
      live.onclick = async () => {
        live.disabled = true;
        try { await api("explorer.browse_live", chain || ck ? { address: addr, chain: chain || ck } : { address: addr }); }
        catch (e) { live.disabled = false; alert(e.message || String(e)); return; }
        if (!stale()) site(addr, chain, view, info, stale, true).catch((e) => { if (!stale()) view.replaceChildren(note(e.message || String(e), "bad")); });
      };
      const copy = r.inscription ? h("button", { onclick: () => { loadedAt = 0; view.replaceChildren(...(n0 ? [n0.box] : []), frame(`/content/${r.inscription}`, r.title || r.name)); paintBar(`/content/${r.inscription}`); } }, "Show the inscribed copy") : "";
      view.replaceChildren(...(n0 ? [n0.box] : []), h("div", { class: "b-app" },
        h("h2", {}, r.title || r.name),
        h("p", {}, `This page of ${r.name} is a live mirror of ${hostName}: a website on the web, not on the chain.`),
        h("p", { class: "faint" }, `Loading it makes your arcade fetch ${hostName}, which then sees your arcade's internet address.` + (r.inscription ? " Its inscribed copy is on the chain and asks nobody." : " It has no inscribed copy.")),
        h("div", { class: "b-gate" }, live, copy)));
      remember(cur, r.title || r.name);
      return;
    }
    const shelf = r.kind !== "mirror" && r.name && (ck || r.chain) ? `${ck || r.chain}/${r.name}` : null;
    const src = await withSaves(path, shelf);
    if (stale()) return;
    const f = frame(src, r.title || r.name);
    // What Report marks (a live mirror is the web, not something this arcade serves from a chain: not reported here).
    shownPath = r.kind === "mirror" ? null : path;
    const n = chainNotice(r, ck);
    view.replaceChildren(...(n ? [n.box] : []), f);
    hand(f, src);
    if (n) {
      // What the page loads, as the arcade serves it: asked a few times while it loads.
      for (const ms of [1500, 4000, 10000]) setTimeout(() => { if (!stale()) n.used(); }, ms);
      if (r.kind === "mirror") f.addEventListener("load", () => { if (!stale()) n.live(); }, { once: true });
    }
    remember(cur, r.title || r.name);
    paintBar(path);
  }

  // ---------- minting (a launch the site's record names) ----------
  // In the Browser's own panel, never in the page: the page runs sandboxed and can't start a payment. Review shows
  // what is paid to whom and the fee; this arcade's wallet signs only on Send.
  const units = (v) => `${(Number(v || 0) / 1e8).toLocaleString(undefined, { maximumFractionDigits: 8 })} ARCADE`;
  const kept = {};
  const getJson = (u) => kept[u] || (kept[u] = fetch(u).then((x) => { if (!x.ok) throw new Error(String(x.status)); return x.json(); }));
  // An item drawn from its collection: the sheet once, cropped per layer (the site kit's docs/MATRIX.md).
  // The table and the manifest are JSON anyone can inscribe, and this draws in the main window (the Mint panel, the
  // Explorer's previews, the Wallet's items, none behind a click): nothing of theirs is ever parsed as HTML. The SVG
  // is built node by node, sizes must be numbers and ids must look like ids (review of PRs 108-116, 2026-12-07:
  // cell, cols and sheet went into innerHTML raw, enough for a styled overlay over the real Pay and Sign buttons).
  const CID = /^[0-9a-f]{64}(i\d{1,10})?$/i;   // an inscription or item id, or a bare txid / blob id
  const SVG_NS = "http://www.w3.org/2000/svg";
  const svgEl = (tag, attrs) => { const e = document.createElementNS(SVG_NS, tag); for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, String(v)); return e; };
  const sizeOk = (x, most) => typeof x === "number" && Number.isFinite(x) && x > 0 && x <= most;
  async function drawItem(el, tableId, n) {
    try {
      if (typeof tableId !== "string" || !CID.test(tableId)) throw new Error("not an id");
      const t = await getJson(`/content/${tableId}`);
      if (!t || typeof t.c !== "string" || !CID.test(t.c)) throw new Error("no manifest id");
      const m = await getJson(`/content/${t.c}`);
      const cells = t.t && typeof t.t === "object" ? t.t[n] : null;
      if (!Array.isArray(cells)) { el.replaceChildren(); return; }
      const [w, hh] = m && Array.isArray(m.cell) ? m.cell : [];
      const layers = m && Array.isArray(m.layers) ? m.layers : [];
      if (!sizeOk(w, 8192) || !sizeOk(hh, 8192) || !Number.isInteger(m.cols) || !sizeOk(m.cols, 4096) || !layers.length || layers.length > 256
        || typeof m.sheet !== "string" || !CID.test(m.sheet)) throw new Error("not a matrix manifest");
      const picked = (c, r) => Number.isInteger(c) && c >= 0 && c < m.cols && r < layers.length;
      const id = "bm" + Math.random().toString(36).slice(2, 8);
      const svg = svgEl("svg", { viewBox: `0 0 ${w} ${hh}` });
      const defs = svgEl("defs", {});
      defs.append(svgEl("image", { id, href: `/content/${m.sheet.toLowerCase()}`, width: m.cols * w, height: layers.length * hh }));
      svg.append(defs);
      cells.forEach((c, r) => {
        if (!picked(c, r)) return;
        const crop = svgEl("svg", { viewBox: `${c * w} ${r * hh} ${w} ${hh}` });
        crop.append(svgEl("use", { href: "#" + id }));
        svg.append(crop);
      });
      const names = cells.map((c, r) => (picked(c, r) && layers[r] && Array.isArray(layers[r].traits) ? layers[r].traits[c] : null))
        .filter((x) => typeof x === "string" && x).map((x) => x.slice(0, 60));
      el.replaceChildren(svg);
      el.title = names.join(", ");
      el.append(h("div", { class: "faint" }, `#${Number(n)} · ${names.join(" · ")}`));
    } catch { el.replaceChildren(); }
  }
  // Mints waiting for a block against those left. Red when they could take every one left: a late mint pays and gets
  // nothing (a launch with slots can't: two mints for one slot are a double spend, the loser never pays).
  function crowd(waiting, left, slots) {
    if (!waiting) return "";
    const red = waiting >= left && !slots;
    return h("div", { class: red ? "b-mint-warn red" : "b-mint-warn" }, red
      ? `${fmtN(waiting)} mints are waiting for a block and ${fmtN(left)} are left: you may pay and get nothing.`
      : `${fmtN(waiting)} mints are waiting for a block; ${fmtN(left)} are left.${slots ? " Each needs its own slot, so a late one never pays." : ""}`);
  }
  let mintWatch = null; // the Mint panel on show: a page's mint proposal, once sent, is watched by it too
  function mintPanel(lid, stale) {
    const box = h("div", { class: "b-mint" }, h("h4", {}, "Mint"), h("p", { class: "faint" }, "Reading the launch…"));
    // After a Send: ask every 15 s whether a block took the mint, then draw the panel again (yours, left, minted).
    const watch = (id) => {
      const t0 = Date.now();
      const tick = setInterval(async () => {
        if (stale() || !box.isConnected || Date.now() - t0 > 3 * 3600e3) return clearInterval(tick);
        try { await api("arcade.mint_of", { id }); clearInterval(tick); load(); } catch { /* not in a block yet */ }
      }, 15000);
    };
    mintWatch = watch;
    const load = () => (async () => {
      let t, me = null;
      try { t = await api("arcade.launch_info", { launch: lid }); } catch (e) { box.replaceChildren(h("h4", {}, "Mint"), h("p", { class: "faint" }, e.message)); return; }
      try { me = (await api("arcade.names", {})).address; } catch { /* no ARCADE wallet here */ }
      if (stale()) return;
      const left = t.supply - t.minted, next = (t.tip || 0) + 1;
      const shut = t.start != null && next < t.start ? `opens at block ${fmtN(t.start)}` : t.end != null && next > t.end ? `closed at block ${fmtN(t.end)}` : null;
      // No "next item": the block picks one from those left. A few of those left, to show what's in it.
      const pics = h("div", { class: "b-mint-mine" });
      for (const n of (t.sample || []).slice(0, 6)) { const d = h("div", { class: "b-mint-pic small" }); pics.append(d); drawItem(d, t.items, n); }
      const msg = h("p", { class: "faint" });
      const review = h("div", { class: "b-mint-review" });
      // At the per-address limit (held; the arcade also counts its mints still waiting and refuses past it).
      const full = !!(me && t.per && (t.mints || []).filter((x) => x.owner === me).length >= t.per);
      const go = h("button", { class: "primary", disabled: left <= 0 || !!shut || !me || full }, left <= 0 ? "All minted" : shut ? `Minting ${shut}` : full ? `You hold ${t.per}, the most an address can` : `Mint one · ${units(t.price)}`);
      go.onclick = async () => {
        go.disabled = true; msg.textContent = "Building it…"; review.replaceChildren();
        try {
          const q = await api("arcade.mint", { launch: lid });
          msg.textContent = "";
          const send = h("button", { class: "primary" }, "Send"), no = h("button", {}, "Cancel");
          review.replaceChildren(
            h("div", {}, `One of ${fmtN(q.left)} left, picked by the block that takes it: nobody knows which until then`),
            h("div", {}, `Pay ${units(q.price)} to `, h("span", { class: "mono", title: q.pay }, shortId(q.pay))),
            h("div", { class: "faint" }, `Network fee about ${units(q.fee)} · the item comes to this arcade's wallet`),
            crowd(q.waiting, q.left, t.slots),
            q.slot != null ? h("div", { class: "faint" }, `Slot #${q.slot}: if another mint takes it first, this one is never mined and you pay nothing.`) : "",
            h("div", { class: "b-mint-row" }, send, no));
          no.onclick = () => { review.replaceChildren(); go.disabled = false; };
          send.onclick = async () => {
            send.disabled = no.disabled = true;
            try {
              const s = await api("arcade.mint", { launch: lid, send: true });
              review.replaceChildren(h("div", {}, "Sent: ", h("span", { class: "mono", title: s.id }, shortId(s.id)), ". It's yours once a block takes it; this panel shows it then."));
              watch(s.id);
            } catch (e) { msg.textContent = e.message; send.disabled = no.disabled = false; }
          };
        } catch (e) { msg.textContent = e.message; go.disabled = false; }
      };
      const mine = (t.mints || []).filter((x) => me && x.owner === me);
      const mineList = h("div", { class: "b-mint-mine" });
      for (const x of mine.slice(0, 12)) { const d = h("div", { class: "b-mint-pic small" }); mineList.append(d); drawItem(d, t.items, x.n); }
      box.replaceChildren(...[h("h4", {}, "Mint"),
        h("div", { class: "faint" }, `${fmtN(t.minted)} of ${fmtN(t.supply)} minted · ${units(t.price)} each${t.per ? ` · at most ${t.per} an address` : ""}`),
        h("div", { class: "faint" }, "Paid to ", h("span", { class: "mono", title: t.pay }, shortId(t.pay)), t.pay === t.by ? " (the maker)" : ""),
        t.slots ? h("div", { class: "faint" }, "Slots: every mint spends its own pre-signed slot, so a late mint never pays.") : "",
        crowd(t.waiting, left, t.slots), left > 0 && (t.sample || []).length ? [h("div", { class: "faint" }, `Some of the ${fmtN(left)} left (you get one the block picks):`), pics] : "", go, review, msg,
        !me ? h("p", { class: "faint" }, "Minting needs this arcade's ARCADE wallet (ARCADE testnet installed here).") : "",
        mine.length ? [h("div", { class: "faint" }, `Yours: ${mine.length}`), mineList] : ""].flat());
    })();
    load();
    return box;
  }

  // ---------- the chain notice ----------
  // Above every site page (not in All chains, where every chain is asked for on purpose): the chain its name is held on
  // (another chain's same name can be someone else's), every other chain its content came from, red when the site's
  // record lists its chains and that one isn't among them, and for a live mirror whether it is live web or its
  // inscribed copy.
  const host = (u) => String(u || "").replace(/^https:\/\//, "").split("/")[0];
  function chainNotice(r, ck) {
    if (/^all:/i.test(cur || "") || !ck) return null;
    const declared = Array.isArray(r.chains_declared) ? r.chains_declared : null;
    const chips = h("span", { class: "b-notice-chips" });
    const liveNote = h("span", { class: "b-live" });
    const showLive = (m) => {
      if (!m) return;
      liveNote.className = "b-live" + (m.live ? "" : " off");
      liveNote.textContent = m.live ? `Live from ${host(m.url)}: the web, not the chain.` : `${host(m.url)} didn't answer: its inscribed copy.`;
    };
    showLive(r.kind === "mirror" && r.mirror && r.mirror.allowed ? r.mirror : null);
    const box = h("div", { class: "b-notice", role: "note" },
      h("span", {}, "Name held on ", h("b", {}, chainNames[ck] || ck), r.holder ? [" by ", h("span", { class: "mono", title: r.holder }, shortId(r.holder))] : "", ". "),
      h("span", { class: "faint" }, "The same name on another chain can be someone else's. "),
      liveNote, chips);
    const seen = new Set();
    // Each collection the record lists, checked (sheet hash, pictures-only sheet, every item in range): green, yellow
    // when a piece came only from the mesh, red with what is wrong.
    for (const id of (Array.isArray(r.collections) ? r.collections : []).slice(0, 4)) {
      const mark = h("span", { class: "chip b-mx" }, "checking the collection…");
      chips.append(mark);
      api("explorer.mx_check", { id }).then((c) => {
        const what = c.title || "collection";
        const say = c.trust === "red" ? `${what}: ${(c.problems || [])[0] || "doesn't check out"}` : `${what}: ${c.count != null ? fmtN(c.count) + " items, " : ""}checked`;
        mark.replaceChildren(trustDot(c.trust, (c.problems || []).join("; ") || (c.trust === "green" ? "Sheet, manifest and items agree, read from the chain here" : "Agrees, but a piece came only from the mesh")), say);
        if (c.trust === "red") mark.classList.add("b-red");
      }).catch(() => mark.remove());
    }
    return {
      box,
      used: async () => {
        let u;
        try { u = await api("explorer.browse_used", { since: r.now || 0 }); } catch { return; }
        for (const k of u.chains || []) {
          if (k === ck || seen.has(k)) continue;
          seen.add(k);
          const listed = !declared || declared.includes(k);
          chips.append(h("span", { class: "chip" + (listed ? "" : " b-red"), title: listed ? "This page loads content from this chain too." : "The site's record doesn't list this chain among those it loads from." },
            listed ? `also from ${chainNames[k] || k}` : `${chainNames[k] || k}: not listed by the site`));
        }
      },
      live: async () => {
        try { const again = await api("explorer.browse", ck ? { address: r.name + (r.path && r.path !== "/" ? r.path : ""), chain: ck } : { address: r.name }); showLive(again.mirror); } catch { /* left as it was */ }
      },
    };
  }

  // ---------- one name on every chain ("All chains") ----------
  async function everyChain(name, view, info, stale) {
    const bare = name.replace(/^[a-z0-9]+:(?=\S*\.)/i, "");
    const r = await api("explorer.browse", { address: bare, all: true });
    if (stale()) return;
    remember(cur, `${bare} on every chain`);
    info.replaceChildren(h("h3", {}, bare),
      h("p", { class: "faint" }, `Asked ${(r.asked || []).length} chains: ${(r.asked || []).join(", ")}.`),
      h("p", { class: "faint" }, "A name is claimed on each chain on its own: the same name can have a different holder and site on each."));
    if (r.status !== 300) { view.replaceChildren(note(r.detail || "Not found.")); return; }
    const what = (v) => !v.page ? "claimed, no site" : v.kind === "app" ? "opens an app" : v.title || "a site";
    view.replaceChildren(h("div", { class: "b-home" },
      h("h2", { class: "x-h2" }, `${bare}: ${r.versions.length} ${r.versions.length === 1 ? "chain" : "chains"}`),
      h("div", { class: "b-grid" }, ...r.versions.map((v) => h("button", { class: "b-card", onclick: () => go(`${v.chain_key || v.chain}:${bare}`) },
        h("b", {}, what(v)),
        h("span", { class: "mono faint" }, `held by ${shortId(v.holder || "")}`),
        lookedUp(v.looked_up_by),
        h("span", { class: "b-meta" }, h("span", { class: "chip" }, v.chain_key || v.chain), v.number != null ? h("span", { class: "faint" }, ` record #${fmtN(v.number)}`) : ""))))));
  }

  // ---------- a name that opens an App Store app ----------
  // In its own app window, as the Apps tab opens it (its saves, rooms and wallet go through the arcade), never in this
  // tab's sandboxed frame; the newest version of the app the record names.
  // A record counts when it sits at the name holder's address, whoever inscribed it (docs/APPCOMPAT.md, "Site records
  // by gift"): anyone can send the holder a record pointing the name at an app of their own. So the card names the
  // app's publisher beside the name's holder and warns unless they are the same address on the same chain, and the
  // app only ever opens on a click of its button, never by arriving here (from a link, a redirect or the address bar).
  async function appDoor(r, ck, view, stale) {
    const a = await api("apps.card", { chain: r.app.chain, txid: r.app.txid });
    if (stale()) return;
    const c = a.card || {}, newest = (a.versions && a.versions[0]) || { txid: a.txid, version: c.version };
    const openIt = async (b) => {
      b.disabled = true;
      try {
        const l = await api("apps.launch", { chain: a.chain, txid: newest.txid });
        await invoke("open_app", { id: l.id, title: l.title, frame: l.frame });
      } catch (e) { alert(e.message || String(e)); } finally { b.disabled = false; }
    };
    const by = [a.creator_tag ? "@" + a.creator_tag : shortId(a.creator || ""), a.chain_name || a.chain, newest.version ? "v" + newest.version : "",
      a.withdrawn ? "withdrawn by its publisher" : ""].filter(Boolean).join(" · ");
    const publisher = String(a.creator || ""), holder = String(r.holder || "");
    const sameChain = !!ck && String(a.chain || "") === ck;
    const same = sameChain && !!publisher && publisher === holder;
    const who = (addr, tag, chain) => h("span", { class: "mono", title: addr }, (tag ? "@" + tag + " " : "") + (shortId(addr) || "unknown") + (chain ? ` (${chain})` : ""));
    const warn = same ? "" : h("div", { class: "note warn", role: "alert" },
      h("b", {}, sameChain ? "The app's publisher is not the name's holder. " : "The app's publisher and the name's holder are on different chains and can't be compared here. "),
      "A site record counts when it sits at the holder's address, whoever made it, so someone else can point a name at their own app. Open it only if you know this publisher.");
    view.replaceChildren(h("div", { class: "b-app" },
      c.cover && httpBase ? h("img", { class: "b-app-cover", src: `${httpBase}/app/${a.chain}/${c.cover}`, alt: "" }) : "",
      h("h2", {}, c.name || r.name),
      h("p", { class: "faint" }, by),
      c.description ? h("p", {}, c.description) : "",
      h("div", { class: "b-kv" }, h("span", { class: "faint" }, "App published by"), who(publisher, a.creator_tag, a.chain_name || a.chain)),
      h("div", { class: "b-kv" }, h("span", { class: "faint" }, "Name held by"), who(holder, "", chainNames[ck] || ck)),
      lookedUp(r.looked_up_by),
      warn,
      h("p", { class: "faint" }, `${r.name} opens this App Store app in its own window: its saves, rooms and wallet work there as from the Apps tab.`),
      h("button", { class: same ? "primary" : "", onclick: (e) => openIt(e.currentTarget) }, same ? `Open ${c.name || "the app"}` : `Open ${c.name || "the app"} anyway`)));
  }

  // ---------- an inscription on its own ----------
  async function inscription(id, chainKey, view, info, stale, known) {
    const src = await withSaves(`/content/${id}`, `insc/${id}`);
    if (stale()) return;
    const f = frame(src, id);
    view.replaceChildren(f);
    hand(f, src);
    paintBar(`/content/${id}`);
    remember(cur, "");
    info.replaceChildren(h("h3", {}, "Inscription"),
      row("Id", ilink(id, chainKey)), row("Bytes", trust(id)));
    let i = known;
    if (!i && chainKey) { try { i = await api("explorer.inscription", { chain: chainKey, id }); } catch { /* not readable here */ } }
    if (stale() || !i) return;
    info.append(row("Number", i.n != null ? `#${fmtN(i.n)}` : i.number != null ? `#${fmtN(i.number)}` : ""),
      row("Chain", chainKey ? h("span", { class: "chip" }, chainKey) : ""),
      row("Type", (i.ct || i.content_type || "").split(";")[0]),
      row("Holder", i.owner ? h("span", { class: "link mono", title: i.owner, onclick: explorerAt("address", i.owner, chainKey) }, shortId(i.owner)) : ""));
  }

  // ---------- home: every site, bookmarks, visited ----------
  // "Built from N inscriptions": the tree of pieces a page is made of (explorer.pieces), each opening in the Explorer.
  function piecesBox(root, ck, stale) {
    if (!root) return "";
    const box = h("div", { class: "b-pieces" }, h("div", { class: "faint" }, "Counting the inscriptions it is built from…"));
    (async () => {
      let p;
      try { p = await api("explorer.pieces", { id: root }); } catch { if (!stale()) box.replaceChildren(); return; }
      if (stale()) return;
      const list = p.pieces || [];
      const missing = list.filter((x) => x.missing).length;
      // The page's trust colour from its pieces (feedback: colours, not refusals): green when every piece was read
      // from its chain here, yellow when some came only from the mesh (one source), grey when some couldn't be had.
      const level = missing ? "grey" : list.every((x) => x.vouched === "chain") ? "green" : "yellow";
      const tr = $("b-trust");
      if (tr) {
        tr.className = `b-trust ${level}`;
        tr.title = level === "green" ? "Every piece read from its chain here" : level === "yellow" ? "Some pieces only from arcades on the mesh (one source)" : "Some pieces couldn't be read here (the pieces below a page are read only from what this arcade has)";
      }
      const rows = h("div", { class: "b-piece-list", hidden: true }, ...list.map((x) => h("div", { class: "b-piece", style: `padding-left:${x.depth * 12}px` },
        ilink(x.id, ck), " ", h("span", { class: "faint" }, x.missing ? "not read here" : `${x.content_type || "?"} · ${fmtN(x.bytes)} bytes${x.vouched === "mesh" ? " · from the mesh" : ""}`))));
      const open = h("button", { class: "small", onclick: () => { rows.hidden = !rows.hidden; } }, `Built from ${fmtN(list.length)} inscription${list.length === 1 ? "" : "s"}${p.capped || p.timed_out ? "+" : ""} → see them in Explorer`);
      // Keep this site: its pieces read from their chain, held on this computer so it opens here even when its chain
      // or the mesh can't answer (browse.keep_site).
      const keepMsg = h("span", { class: "faint" });
      const keepBtn = h("button", { class: "small" }, "Keep this site");
      let kept = false;
      const paintKeep = () => { keepBtn.textContent = kept ? "Kept here · let it go" : "Keep this site"; };
      api("browse.kept_sites").then((k) => { kept = (k.sites || []).some((x) => x.root === root); paintKeep(); }).catch(() => {});
      keepBtn.onclick = async () => {
        keepBtn.disabled = true; keepMsg.textContent = kept ? "Letting it go…" : "Keeping its pieces…";
        try {
          const r = await api("browse.keep_site", { id: root, address: cur || "", on: !kept });
          kept = !!r.kept;
          keepMsg.textContent = r.kept ? `${fmtN(r.pieces)} pieces, ${fmtN(r.bytes)} bytes kept here${(r.left_out || []).length ? `; ${r.left_out.length} only from the mesh, not kept` : ""}.` : "Not kept here any more.";
        } catch (e) { keepMsg.textContent = e.message || String(e); }
        keepBtn.disabled = false; paintKeep();
      };
      box.replaceChildren(open, missing ? h("div", { class: "faint" }, `${missing} not read here (only the page itself is asked of the mesh).`) : "", rows, h("div", {}, keepBtn, " ", keepMsg));
    })();
    return box;
  }

  // Small apps made with arcade-builder (its own repo, as are the apps: arcade-starter-apps), on DigiByte testnet.
  const STARTER_APPS = [
    ["guestbook.dgb", "Guestbook", "sign it: a comment on DigiFeed testnet"], ["gallery.dgb", "Gallery", "a collection, item by item"],
    ["names.dgb", "Name lookup", "who holds a name, its site and versions"], ["tip.dgb", "Tip jar", "a payment you review"],
    ["pondhop.dgb", "Pond Hop", "a small game"], ["docs.dgb", "Docs", "how sites, pieces and names fit"],
    ["pieces.dgb", "Pieces", "a page that shows its own inscriptions"],
  ];
  async function home(view, info, stale) {
    const placeList = (title, list, empty) => h("div", { class: "b-places" }, h("h3", {}, title),
      list.length ? h("div", {}, ...list.map((a) => h("div", { class: "b-place" }, h("span", { class: "link mono", onclick: () => go(a) }, shown(a))))) : h("div", { class: "faint" }, empty));
    // The newest 30 of each (History and Bookmarks in ☰ keep up to 500 and show them all).
    info.replaceChildren(placeList("Bookmarks", marks.slice(0, 30), "None yet: ☆ keeps a page here."), placeList("Visited", seen.slice(0, 30).map((s) => s.a), "Nothing yet."));
    // A page of the directory at a time, filtered by the arcade (never the whole list here: there may be thousands).
    const PER = 48;
    const filter = h("input", { class: "b-filter", placeholder: "Filter sites…", autocomplete: "off", spellcheck: "false" });
    const grid = h("div", { class: "b-grid" });
    const more = h("button", { class: "small b-more", hidden: true }, "More sites");
    const count = h("span", { class: "faint" });
    let q = "", next = 0, asked = 0;
    const card = (n) => h("button", { class: "b-card", onclick: () => go(`${n.chain_key ? n.chain_key + ":" : ""}${n.name}`) },
      h("b", {}, n.title || n.name), h("span", { class: "mono faint" }, n.name),
      h("span", { class: "b-meta" }, h("span", { class: "chip" }, n.chain_key || n.chain), n.height ? h("span", { class: "faint" }, ` block ${fmtN(n.height)}`) : ""),
      // Listed by another arcade (this one doesn't keep that chain's names): said on the card, in plain words.
      n.looked_up_by && typeof n.looked_up_by === "object" ? h("span", { class: "b-live" }, `looked up by ${lender(n.looked_up_by)}, not checked here`) : "");
    const load = async (fresh) => {
      const mine = ++asked;
      if (fresh) next = 0;
      let d;
      try { d = await api("explorer.browse_sites", { limit: PER, offset: next, q }); }
      catch (e) { if (stale() || mine !== asked) return; grid.replaceChildren(note(`The directory of sites isn't readable right now: ${e.message || e}`)); return; }
      if (stale() || mine !== asked) return;
      chainList(d.chains);
      const cards = (d.names || []).map(card);
      if (fresh) grid.replaceChildren(...(cards.length ? cards : [note(q ? "No site matches." : "No names have a site yet on the chains this arcade reads.")]));
      else grid.append(...cards);
      next = d.next == null ? null : d.next;
      more.hidden = next == null;
      count.textContent = ` ${fmtN(d.total)} ${q ? "matching" : "sites"}`;
    };
    let wait = null;
    filter.addEventListener("input", () => { clearTimeout(wait); wait = setTimeout(() => { q = filter.value.trim(); load(true); }, 300); });
    more.onclick = () => { if (next != null) load(false); };
    // Apps: the starter apps by name until the Home index lists apps (they live on DigiByte testnet).
    const apps = h("div", { class: "b-grid b-apps" }, ...STARTER_APPS.map(([name, title, what]) =>
      h("button", { class: "b-card", onclick: () => go(`dgbtest:${name}`) }, h("b", {}, title), h("span", { class: "mono faint" }, name), h("span", { class: "faint" }, what))));
    view.replaceChildren(h("div", { class: "b-home" },
      h("h2", { class: "x-h2" }, "Apps and sites on chain names"),
      h("p", { class: "b-motto" }, "Explorer shows the pieces. Browser shows what they build."),
      h("h3", {}, "Apps"), apps,
      h("h3", {}, "Every site", count),
      h("p", { class: "faint" }, "Every name with a site, on every chain this arcade reads or asks on the mesh, newest first. A site's pages are inscriptions; an app among them loads its other parts from the chain too."),
      filter, grid, more));
    grid.replaceChildren(h("div", { class: "x-empty x-loading" }, "Asking every chain for its sites…"));
    await load(true);
  }

  // ---------- proposals (a page asks to mint or pay: the site kit's docs/PARTS.md "Proposals") ----------
  // Only from the frame shown here, one open at a time, dropped when the Browser goes elsewhere. The card is in the
  // Browser's own side panel, built by the arcade from the chain (proposal.review), never from the page's words; the
  // page hears back only {ok, txid} or {ok: false, error}, never an address or a balance.
  // Send, Post and Allow wake once their card has been in sight for a second without a break, so no click aimed at the
  // page lands on them, and a card that comes up out of sight (a narrow pane, scrolled away) isn't ready before it is seen.
  // (In sight: what is on top at its middle is the button itself, so not under a menu or another window either.)
  function wake(btn, ok) {
    let since = 0;
    const seen = () => {
      const r = btn.getBoundingClientRect();
      if (!r.width || document.visibilityState !== "visible") return false;
      const top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return !!top && btn.contains(top);
    };
    const t = setInterval(() => {
      if (!ok()) { clearInterval(t); return; }
      if (!seen()) { since = 0; btn.disabled = true; return; }
      since = since || Date.now();
      if (Date.now() - since >= PROP_SEND_DELAY) btn.disabled = false;
    }, 100);
    btn.addEventListener("click", () => clearInterval(t));
  }
  const PROP_SEND_DELAY = 1000, PROP_QUIET = 5000;
  const coinStr = /^\d{1,10}(\.\d{1,8})?$/;
  // "1.5" -> "150000000" (exact: no floating point).
  const toSats = (a) => { const [i, f = ""] = a.split("."); return (BigInt(i) * 100000000n + BigInt((f + "00000000").slice(0, 8))).toString(); };
  function proposalOf(d) {
    if (!d || typeof d !== "object" || d.arcade !== "propose" || d.v !== 1 || !Number.isSafeInteger(d.seq)) return null;
    const str = (x, max) => typeof x === "string" && x.length <= max ? x : null;
    const chain = str(d.chain, 24), label = str(d.label, 80);
    if (!chain || !/^[a-z0-9]+$/.test(chain)) return null;
    if (d.kind === "mint" && typeof d.launch === "string" && IID.test(d.launch)) return { seq: d.seq, kind: "mint", chain, launch: d.launch.toLowerCase(), label };
    if (d.kind === "pay" && str(d.to, 120) && /^[A-Za-z0-9]+$/.test(d.to) && typeof d.amount === "string" && coinStr.test(d.amount) && toSats(d.amount) !== "0")
      return { seq: d.seq, kind: "pay", chain, to: d.to, amount: d.amount, sats: toSats(d.amount), label };
    // A D:// post or a comment on one (arcade-builder's Arcade.feed.post), on a chain with a feed here.
    if (d.kind === "post" && FEED_INFO[chain] && typeof d.text === "string" && d.text.trim() && d.text.length <= 2000
        && (d.reply == null || (typeof d.reply === "string" && IID.test(d.reply))))
      return { seq: d.seq, kind: "post", chain, text: d.text, reply: d.reply ? d.reply.toLowerCase() : null, label };
    return null;
  }
  // The reply: only to the window that asked, only while it is still the page shown, and only these fields.
  function replyTo(src, seq, ok, txidOrError, id) {
    const f = root.querySelector("iframe.b-frame");
    if (!f || f.contentWindow !== src) return;
    const yes = { arcade: "propose", seq, ok: true, txid: String(txidOrError || "") };
    if (id) yes.id = String(id);
    try { src.postMessage(ok ? yes : { arcade: "propose", seq, ok: false, error: String(txidOrError || "declined") }, "*"); } catch { /* gone */ }
  }
  // Every close starts the quiet time (declined, sent, an error card closed, the Browser gone elsewhere): no page
  // puts card after card up to wear the person down, or follows a payment with another at once.
  function dropProposal() {
    if (!prop) return;
    prop.card.remove();
    prop = null;
    propQuiet = Date.now() + PROP_QUIET;
  }
  function proposalCard(src, q) {
    if (q.kind === "post") return postCard(src, q);
    const card = h("div", { class: "b-mint b-prop" }, h("h4", {}, q.kind === "mint" ? "The page asks you to mint" : "The page asks you to pay"),
      h("p", { class: "faint" }, "Checking it against the chain…"));
    const me = { card, src, seq: q.seq };
    prop = me;
    const done = (ok, what) => { if (prop !== me) return; replyTo(src, q.seq, ok, what); dropProposal(); };
    const req = { chain: q.chain, kind: q.kind };
    if (q.kind === "mint") req.launch = q.launch; else { req.to = q.to; req.amount = q.sats; }
    if (pageSite) { req.site = pageSite.name; if (pageSite.chain) req.site_chain = pageSite.chain; }
    const info = $("b-info");
    info.prepend(card); info.scrollTop = 0;
    $("b-body")?.classList.remove("noinfo", "rs-hide");
    (async () => {
      let r;
      try { r = await api("proposal.review", req); } catch (e) {
        if (prop !== me) return;
        const close = h("button", {}, "Close");
        close.onclick = () => done(false, "refused");
        card.replaceChildren(card.firstChild, h("p", {}, e.message || String(e)), h("div", { class: "b-mint-row" }, close));
        return;
      }
      if (prop !== me) return;
      const unit = r.unit || q.chain;
      const amt = (v) => `${(Number(v || 0) / 1e8).toLocaleString(undefined, { maximumFractionDigits: 8 })} ${unit}`;
      const site = r.site || {};
      const who = site.name
        ? h("div", {}, h("b", {}, site.name), " on ", h("span", { class: "chip" }, site.chain || "?"),
            site.holder ? [" · held by ", h("span", { class: "mono", title: site.holder }, shortId(site.holder))] : "")
        : h("div", { class: "faint" }, "Not known: a bare inscription, or a page that moved on by itself from the site opened here.");
      const outs = (r.outputs || []).map((o) => h("div", { class: "b-prop-out" },
        h("span", {}, o.n == null ? o.what : `${amt(o.value)} — ${o.what}`),
        // The whole address, never shortened: two addresses can share their first and last letters.
        o.address ? h("div", { class: "mono faint b-prop-addr" }, o.address) : ""));
      const checks = (r.checks || []).map((c) => vouchLine(c.level, c.text));
      const send = h("button", { class: "primary", disabled: true }, r.level === "red" ? "Would pay but not count" : r.can_send ? (q.kind === "mint" ? "Mint" : "Pay") : "Can't send from here");
      const no = h("button", {}, "Decline");
      const msg = h("p", { class: "faint" });
      // After a decline (as after every close: dropProposal) the page can't put another card up for a few seconds.
      no.onclick = () => done(false, "declined");
      // Send wakes a second after the card appears: no click aimed at the page lands on it.
      if (r.can_send && r.level !== "red") wake(send, () => prop === me);
      send.onclick = async () => {
        send.disabled = no.disabled = true; msg.textContent = "Signing with this arcade's wallet…";
        try {
          // The digest of what this card shows: the arcade builds it again and sends only if it is still the same.
          const s = await api("proposal.send", { ...req, digest: r.digest, client_ref: "prop-" + Math.random().toString(36).slice(2, 12) + Date.now().toString(36) });
          if (prop !== me) return;
          replyTo(src, q.seq, true, s.txid);
          if (q.kind === "mint" && s.txid && mintWatch && /^arc/.test(q.chain || "arctest")) mintWatch(s.txid + "i0");
          card.replaceChildren(card.firstChild, h("div", {}, "Sent: ", h("span", { class: "mono", title: s.txid || "" }, shortId(s.txid || "")),
            q.kind === "mint" ? ". The item is yours once a block takes it." : "."));
          prop = null;
          propQuiet = Date.now() + PROP_QUIET;
          setTimeout(() => card.remove(), 15000);
        } catch (e) { if (prop !== me) return; msg.textContent = e.message || String(e); replyTo(src, q.seq, false, "failed"); no.disabled = false; no.textContent = "Close"; no.onclick = () => dropProposal(); }
      };
      card.replaceChildren(...[card.firstChild,
        q.label ? h("div", { class: "faint" }, "The page's words (not checked): ", h("i", {}, q.label)) : "",
        h("div", { class: "faint" }, "Who asks"), who,
        h("div", {}, "On ", h("b", {}, r.chain_name || r.chain), q.kind === "pay" ? ` · pay ${q.amount} ${unit}` : r.price != null ? ` · price ${amt(r.price)}` : ""),
        q.kind === "pay" && r.to ? h("div", {}, "To ", h("span", { class: "mono b-prop-addr" }, r.to)) : "",
        r.gets ? h("div", {}, h("b", {}, "You get: "), r.gets) : "",
        outs.length ? [h("div", { class: "faint" }, "What would be sent"), ...outs] : "",
        r.fee != null ? h("div", { class: "faint" }, `Network fee about ${amt(r.fee)}`) : "",
        h("div", { class: "b-prop-checks" }, ...checks),
        r.why ? h("div", { class: "b-mint-warn" + (r.level === "red" ? " red" : "") }, r.why) : "",
        h("div", { class: "b-mint-row" }, send, no), msg].flat());
    })();
  }
  // A post or comment on the chain's D:// feed, from this arcade's wallet. The card shows the whole text that would be
  // inscribed, what it costs (the registrar's fee, a comment's payout to the post's author, the network fees) and the
  // feed's cautions, all from dogefeed.post without send; only the person's click sends it.
  function postCard(src, q) {
    const feed = FEED_INFO[q.chain] || {};
    const card = h("div", { class: "b-mint b-prop" }, h("h4", {}, q.reply ? `The page asks you to comment on ${feed.name || "the feed"}` : `The page asks you to post on ${feed.name || "the feed"}`),
      h("p", { class: "faint" }, "Building it from this wallet…"));
    const me = { card, src, seq: q.seq };
    prop = me;
    const done = (ok, what) => { if (prop !== me) return; replyTo(src, q.seq, ok, what); dropProposal(); };
    const req = { chain: q.chain, type: q.reply ? "comment" : "post", text: q.text };
    if (q.reply) req.reply = q.reply;
    $("b-info").prepend(card); $("b-info").scrollTop = 0;
    $("b-body")?.classList.remove("noinfo", "rs-hide");
    (async () => {
      let r;
      try { r = await api("dogefeed.post", req); } catch (e) {
        if (prop !== me) return;
        const close = h("button", {}, "Close");
        close.onclick = () => done(false, "refused");
        card.replaceChildren(card.firstChild, h("p", {}, e.message || String(e)), h("div", { class: "b-mint-row" }, close));
        return;
      }
      if (prop !== me) return;
      const unit = feed.coin || q.chain;
      const amt = (v) => `${(Number(v || 0) / 1e8).toLocaleString(undefined, { maximumFractionDigits: 8 })} ${unit}`;
      const send = h("button", { class: "primary", disabled: true }, q.reply ? "Comment" : "Post");
      const no = h("button", {}, "Decline");
      const msg = h("p", { class: "faint" });
      no.onclick = () => done(false, "declined");
      wake(send, () => prop === me);
      send.onclick = async () => {
        send.disabled = no.disabled = true; msg.textContent = "Signing with this arcade's wallet…";
        try {
          const s = await api("dogefeed.post", { ...req, send: true, client_ref: "post-" + Math.random().toString(36).slice(2, 12) + Date.now().toString(36) });
          if (prop !== me) return;
          replyTo(src, q.seq, true, s.commit || "", s.inscription || "");
          card.replaceChildren(card.firstChild, h("div", {}, "Sent: ", h("span", { class: "mono", title: s.inscription || "" }, shortId(s.inscription || "")), ". It shows once a block takes it."));
          prop = null;
          propQuiet = Date.now() + PROP_QUIET;
          setTimeout(() => card.remove(), 15000);
        } catch (e) { if (prop !== me) return; msg.textContent = e.message || String(e); replyTo(src, q.seq, false, "failed"); no.disabled = false; no.textContent = "Close"; no.onclick = () => dropProposal(); }
      };
      const c = r.caution && (r.caution.text || r.caution.why || (typeof r.caution === "string" ? r.caution : ""));
      card.replaceChildren(...[card.firstChild,
        h("div", { class: "faint" }, "Who asks"),
        pageSite && pageSite.name ? h("div", {}, h("b", {}, pageSite.name), pageSite.chain ? [" on ", h("span", { class: "chip" }, pageSite.chain)] : "") : h("div", { class: "faint" }, "Not known: a bare inscription."),
        h("div", { class: "faint" }, "The text, inscribed as written:"),
        h("pre", { class: "b-prop-text" }, q.text),
        q.reply ? h("div", {}, "In reply to ", h("span", { class: "mono", title: q.reply }, shortId(q.reply))) : "",
        h("div", { class: "b-prop-out" }, `${amt(r.fee)} — the feed's registrar (this arcade)`),
        r.payout ? h("div", { class: "b-prop-out" }, `${amt(r.payout.value)} — the post's author`, h("div", { class: "mono faint b-prop-addr" }, r.payout.address)) : "",
        h("div", { class: "faint" }, `Network fees about ${amt(r.network_fee)} · in all ${amt(r.cost)}`),
        c ? h("div", { class: "b-mint-warn" }, c) : "",
        h("div", { class: "b-mint-row" }, send, no), msg].flat());
    })();
  }
  window.addEventListener("message", (ev) => {
    const f = root.querySelector("iframe.b-frame");
    if (!f || ev.source !== f.contentWindow || !ev.data || ev.data.arcade !== "propose") return;
    const q = proposalOf(ev.data);
    if (!q) { if (Number.isSafeInteger(ev.data.seq)) replyTo(ev.source, ev.data.seq, false, "bad proposal"); return; }
    if (prop && !prop.card.isConnected) prop = null;   // its panel was redrawn
    if (prop || Date.now() < propQuiet) { replyTo(ev.source, q.seq, false, "busy"); return; }
    proposalCard(ev.source, q);
  });

  // ---------- the builder library's bridge (arcade-builder: Arcade.names / latest / wallet) ----------
  // {arcade: "ask", v: 1, seq, op} from the page shown here only; the answer goes back to that window only.
  //   resolve {name, chain?}  a name's site: chain, holder, kind, page/deploy ids (what the chain says; no approval)
  //   latest  {name, chain?}  the id of the name's newest deploy or page, and the earlier deploys
  //   connect {chain}         this wallet's address on chain, once the person allows this site (remembered per site)
  //   feed    {chain, type?, limit?, cursor?}       the chain's D:// feed, newest first (explorer.dogefeed)
  //   thread  {chain, id, type?, limit?, cursor?}   a post and what answers it (explorer.dogefeed_inscription)
  //   collection {id}         a matrix collection, checked (explorer.mx_check)
  // Payments and mints stay {arcade: "propose"}: a review card each time.
  const ASK_MAX = 20, ASK_WINDOW = 10000;
  let askTimes = [], askCard = null;
  function replyAsk(src, seq, ok, body) {
    const f = root.querySelector("iframe.b-frame");
    if (!f || f.contentWindow !== src) return;
    try { src.postMessage(ok ? { arcade: "ask", seq, ok: true, ...body } : { arcade: "ask", seq, ok: false, error: String(body || "declined") }, "*"); } catch { /* gone */ }
  }
  const siteKey = () => pageSite && pageSite.name ? `${pageSite.chain ? pageSite.chain + ":" : ""}${pageSite.name}` : null;
  async function answerAsk(src, d) {
    const seq = d.seq;
    const str = (x, max) => typeof x === "string" && x.length <= max ? x.trim() : "";
    const chain = str(d.chain, 24).toLowerCase();
    if (chain && !/^[a-z0-9]+$/.test(chain)) return replyAsk(src, seq, false, "bad chain");
    if (d.op === "resolve" || d.op === "latest") {
      const name = str(d.name, 120).toLowerCase();
      if (!/^([a-z0-9-]+\.)+[a-z0-9-]+$/.test(name)) return replyAsk(src, seq, false, "bad name");
      let r;
      try { r = await api("explorer.browse", { address: name, chain }); } catch (e) { return replyAsk(src, seq, false, e.message || String(e)); }
      if (r.status !== 200) return replyAsk(src, seq, false, r.detail || `no site (${r.status})`);
      const site = { name, chain: r.chain_key || r.chain || "", holder: r.holder || null, kind: r.kind || null, page: r.inscription || r.page || null, deploy: r.deploy || null };
      if (d.op === "resolve") return replyAsk(src, seq, true, { site });
      const deploys = (r.history || []).filter((x) => x.kind === "deploy" && x.id).map((x) => ({ id: x.id, height: x.h ?? null }));
      return replyAsk(src, seq, true, { id: r.deploy || r.inscription || r.page || null, deploys });
    }
    if (d.op === "feed" || d.op === "thread") {
      if (!FEED_INFO[chain]) return replyAsk(src, seq, false, `no D:// feed on ${chain || "that chain"}`);
      const limit = Number.isSafeInteger(d.limit) ? Math.min(Math.max(d.limit, 1), 50) : 20;
      const q = { chain, limit };
      const type = str(d.type, 80);
      if (type) { if (!/^[a-z,]+$/.test(type)) return replyAsk(src, seq, false, "bad type"); q.type = type; }
      const cursor = d.cursor == null ? "" : String(d.cursor).slice(0, 200);
      if (cursor) q.cursor = cursor;
      let cmd = "explorer.dogefeed";
      if (d.op === "thread") {
        const id = str(d.id, 80).toLowerCase();
        if (!IID.test(id)) return replyAsk(src, seq, false, "not an inscription id");
        q.id = id; q.activity = true; cmd = "explorer.dogefeed_inscription";
      }
      try { return replyAsk(src, seq, true, { feed: await api(cmd, q) }); } catch (e) { return replyAsk(src, seq, false, e.message || String(e)); }
    }
    if (d.op === "collection") {
      const id = str(d.id, 80).toLowerCase();
      if (!IID.test(id)) return replyAsk(src, seq, false, "not an inscription id");
      try { return replyAsk(src, seq, true, { collection: await api("explorer.mx_check", { id }) }); } catch (e) { return replyAsk(src, seq, false, e.message || String(e)); }
    }
    if (d.op === "connect") {
      const key = siteKey();
      if (!key) return replyAsk(src, seq, false, "only a site (a name) may connect, not a bare inscription (a site used before it had loaded: reload it)");
      if (!chain) return replyAsk(src, seq, false, "chain required");
      // Remembered for the name while the same address holds it (review of #138): a name that changed hands asks again.
      const holder = pageSite.holder || "";
      const known = holder && perms[key]?.holder === holder ? perms[key]?.chains?.[chain] : null;
      if (known) return replyAsk(src, seq, true, { address: known, chain });
      if (askCard && askCard.isConnected) return replyAsk(src, seq, false, "busy");
      return connectCard(src, seq, key, chain, holder);
    }
    replyAsk(src, seq, false, "unknown op");
  }
  function connectCard(src, seq, key, chain, holder) {
    const card = h("div", { class: "b-mint b-prop" }, h("h4", {}, "The page asks to see your address"),
      h("p", {}, h("b", {}, key), ` wants this wallet's address on ${chain}. It can then show your coins and ask for payments, each of which you still review here.`));
    const yes = h("button", { class: "primary", disabled: true }, "Allow");
    const no = h("button", {}, "Deny");
    const close = () => { card.remove(); askCard = null; };
    no.onclick = () => { close(); replyAsk(src, seq, false, "declined"); };
    // Only while this card is the one up for the site it was asked for: the frame going to another page, or the
    // Browser to another address, takes the card down (and pageSite with it), and nothing is answered.
    const current = () => askCard === card && card.isConnected && siteKey() === key;
    yes.onclick = async () => {
      if (!current()) return;
      yes.disabled = no.disabled = true;
      let addr = "";
      try { const keys = (await api("wallet.keys", { chain })) || []; addr = (keys[0] && keys[0].address) || ""; } catch { /* none */ }
      if (!current()) return;
      close();
      if (!addr) return replyAsk(src, seq, false, `this wallet has no ${chain} address`);
      // Remembered with the name's holder only when it is known; else asked again next time.
      if (holder) {
        const same = perms[key]?.holder === holder;
        perms[key] = { chains: { ...(same ? perms[key].chains || {} : {}), [chain]: addr }, holder, at: Date.now() };
        save(PERMS, perms);
      }
      replyAsk(src, seq, true, { address: addr, chain });
    };
    // As with payments: Allow wakes a second after the card shows, so no click aimed at the page lands on it.
    card.append(h("div", { class: "b-mint-row" }, yes, no));
    askCard = card;
    wake(yes, () => askCard === card);
    $("b-info").prepend(card); $("b-info").scrollTop = 0;
    $("b-body")?.classList.remove("noinfo", "rs-hide");
  }
  window.addEventListener("message", (ev) => {
    const f = root.querySelector("iframe.b-frame");
    const d = ev.data;
    if (!f || ev.source !== f.contentWindow || !d || typeof d !== "object" || d.arcade !== "ask" || d.v !== 1 || !Number.isSafeInteger(d.seq)) return;
    const now = Date.now();
    askTimes = askTimes.filter((t) => now - t < ASK_WINDOW);
    if (askTimes.length >= ASK_MAX) { replyAsk(ev.source, d.seq, false, "too many asks"); return; }
    askTimes.push(now);
    answerAsk(ev.source, d);
  });

  // A site's own links (a kit like the .dgb sites' asks with postMessage({arcadeBrowse: "name.ending/path"})): only from
  // the page shown here, only a name or an inscription id, and it goes through the address bar like a typed one.
  window.addEventListener("message", (ev) => {
    const f = root.querySelector("iframe.b-frame");
    const to = ev.data && typeof ev.data === "object" ? ev.data.arcadeBrowse : null;
    if (!f || ev.source !== f.contentWindow || typeof to !== "string" || to.length > 200) return;
    if (!/^([a-z0-9-]+\.)+[a-z0-9-]+(\/[A-Za-z0-9._~\/-]*)?$/i.test(to) && !IID.test(to)) return;
    const m = cur && cur.match(/^([a-z0-9]+):/i);
    const next = m && !IID.test(to) ? `${m[1]}:${to}` : to;
    // Asked before the page loaded, or within a second of it: no click can have come first. It replaces the address
    // shown (Back still leads to where the user was before) and isn't put in Visited.
    if (!loadedAt || Date.now() - loadedAt < EARLY_MS) { fwd.length = 0; show(next, true); return; }
    go(next);
  });

  // Opening the tab: the homepage the first time (the built-in Home unless one is set), else where it was. Others open
  // it at an address with window.arcadeBrowse.go.
  document.querySelector('nav button[data-tab="browse"]')?.addEventListener("click", () => { if (cur === null) show(homepage(), false, true); });
  // rs.js (the browser layout) also asks for a new tab, and for the page shown, to pin it beside others: its address on
  // this arcade without the site's saves pass (a pass is for one frame), and the one sandbox every page here gets.
  const pinned = () => {
    const f = root.querySelector("iframe.b-frame");
    if (!f || !httpBase) return null;
    const u = new URL(f.src);
    if (u.origin !== new URL(httpBase, location.href).origin) return null;
    u.searchParams.delete("saves");
    return { src: u.href, label: shown(cur) || "Web3 page", sandbox: SANDBOX };
  };
  window.arcadeBrowse = { drawItem, shown, pinned, newTab: (priv, addr, sole) => { build(); newTab(priv, addr, sole); document.querySelector('nav button[data-tab="browse"]')?.click(); },
    go: (addr) => { document.querySelector('nav button[data-tab="browse"]')?.click(); return go(addr); },
    menuList: () => ($("b-menu-box") ? menuList() : []) };
})();
