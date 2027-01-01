// Terminal: every command the arcade answers, typed (or pasted as a script), and this window itself steered.
//
// Commands come from the command table (rpc.help: name, area, parameters with types, what it answers and confirm),
// so a command added to arcaded is here at once. They are typed as `arcade` on the command line types them
// (crates/arcade-cli/src/term.rs, the same rules):
//
//   wallet.send to=@frog amount=1.5PEP chain=pep      named arguments
//   wallet.send pep @frog 1.5PEP                       or bare, in the order help lists them (a chain key first: chain)
//
// An amount may be written in coins with its ticker (1.5PEP: 8 decimals). Before a command that spends, signs, drops
// something or shows secrets (rpc.help's confirm) the Terminal asks: a send is built and shown first (send: false)
// and signed only after you type yes. `view ...` steers the window: which tab, which chain, the Explorer's page, the
// Browser's address, an app, the look; it reads a tab's text, lists its buttons and fields, clicks and fills them.
// Opened from View (a theme's menu bar), Options → Look, or Ctrl+`; it can be docked under the window.
"use strict";

(() => {
  const out = $("t-out"), inp = $("t-in"), hint = $("t-hint"), ps = $("t-ps"), box = $("t-box"), sec = $("terminal");
  const HIST = "arcade.term.hist", DOCK = "arcade.term.dock", HEIGHT = "arcade.term.h";
  const store = { get: (k, d) => { try { return JSON.parse(localStorage.getItem(k)) ?? d; } catch { return d; } }, set: (k, v) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch {} } };
  let hist = store.get(HIST, []), hIdx = hist.length, draft = "";
  let CMDS = null, BY = new Map(), CHAINS = [], jsonDefault = false, busy = false, asking = null, lastTab = "home";
  const CHAIN_KEYS = ["arc", "arctest", "pep", "peptest", "doge", "dogetest", "dgb", "dgbtest", "ltc", "ltctest", "btc", "btctest", "bel", "lky", "shic", "jkc", "kot", "flop", "wjk"];
  const chainKeys = () => [...new Set([...CHAINS.map((c) => c.key), ...CHAIN_KEYS])];

  // --- printing ----------------------------------------------------------------------------------------------------
  // What a line of Kiko's prints, for her (null: not her line). What is typed (cmd: echoes, answers) isn't in it.
  let heard = null;
  function print(text, cls) {
    if (cls !== "cmd") heard?.push(text);
    const d = document.createElement("div");
    if (cls) d.className = cls;
    d.textContent = text;
    out.append(d);
    while (out.childElementCount > 4000) out.firstElementChild.remove();
    out.scrollTop = out.scrollHeight;
    return d;
  }
  // A block of text: wrapped, except a table (tbl), which keeps its columns and scrolls sideways.
  function block(text, cls) { heard?.push(text); const p = document.createElement("pre"); if (cls) p.className = cls; p.textContent = text.replace(/\n$/, ""); out.append(p); out.scrollTop = out.scrollHeight; return p; }

  // --- words -------------------------------------------------------------------------------------------------------
  function tokenize(line) {
    const outw = []; let cur = "", q = null, any = false;
    for (let i = 0; i < line.length; i++) {
      const c = line[i];
      if (!q && /\s/.test(c)) { if (any) { outw.push(cur); cur = ""; any = false; } continue; }
      if (!q && (c === '"' || c === "'")) { q = c; any = true; continue; }
      if (q && c === q) { q = null; continue; }
      if (q === '"' && c === "\\" && i + 1 < line.length) { cur += line[++i]; continue; }
      cur += c; any = true;
    }
    if (q) throw new Error("a quote is not closed");
    if (any) outw.push(cur);
    return outw;
  }
  // "1.5PEP" -> 150000000 (8 decimals, exact), or null. With a chain, the unit must be that chain's ticker or key
  // (1.5PEP on pep or peptest, 2ARCADE on arctest); a unit that names another coin is an error, never converted.
  const tickerOf = (ch) => String((typeof TICKERS !== "undefined" && TICKERS[ch]) || "").toLowerCase();
  function coinAmount(s, chain) {
    const m = /^\s*(\d*)(?:\.(\d*))?\s*([A-Za-z]+)\s*$/.exec(s);
    if (!m || (!m[1] && !m[2])) return null;
    const unit = m[3].toLowerCase();
    if (chain !== undefined) {
      if (!chain) throw new Error(`a coin amount (${s}) needs chain= (or the chain key first)`);
      const ok = [chain, tickerOf(chain), chain.replace(/test$/, ""), ...(chain.startsWith("arc") ? ["arcade"] : [])].filter(Boolean);
      if (!ok.includes(unit)) throw new Error(`${s} is not ${chain}'s coin (${tickerOf(chain) || chain})`);
    }
    const frac = m[2] || "";
    if (frac.length > 8) return null;
    const n = BigInt(m[1] || "0") * 100000000n + BigInt((frac + "00000000").slice(0, 8));
    return n <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(n) : null;
  }
  function valueOf(s, ty) {
    const types = String(ty || "string").split("|");
    const b = { true: true, yes: true, on: true, 1: true, false: false, no: false, off: false, 0: false }[s.toLowerCase()];
    if (types.includes("boolean") && b !== undefined) return b;
    if (types.includes("integer") && /^-?\d+$/.test(s)) { const n = Number(s); if (!Number.isSafeInteger(n)) throw new Error(`${s} is too large`); return n; }
    if (types.includes("number") && s.trim() !== "" && !isNaN(Number(s))) return Number(s);
    if (types.includes("array") || types.includes("object")) {
      if (/^[[{]/.test(s)) { try { return JSON.parse(s); } catch { throw new Error(`${s} is not valid JSON`); } }
      if (types.includes("array") && !types.includes("string")) return s.split(",").map((x) => x.trim()).filter(Boolean);
    }
    if (types.includes("string")) return s;
    if (types.some((t) => ["integer", "number", "boolean"].includes(t))) throw new Error(`${s} is not a ${ty}`);
    try { const v = JSON.parse(s); if (typeof v !== "string") return v; } catch {}
    return s;
  }
  function legOf(k, s) {
    const m = /^\s*(\d+(?:\.\d{1,8})?)\s*([a-z0-9]+)\s*$/i.exec(s), ch = m && m[2].toLowerCase();
    // (The chain, not the ticker: ARCADE may be the test chain's or the main one's.)
    if (!m || !chainKeys().includes(ch)) throw new Error(`${k}: an amount and its chain's short name, such as "10 arctest" or "100 dgbtest" (chains.list), or the leg as JSON`);
    const n = coinAmount(m[1] + ch, ch);
    if (!n) throw new Error(`${k}: ${m[1]} is no amount to swap`);
    return { chain: ch, kind: "coin", amount: String(n) };
  }
  const reqd = (p) => p.required === true || p.one_of_required === true;
  function bareOrder(schema) {
    const ok = (p) => !["send", "client_ref"].includes(p.name) && (!p.one_of || p.one_of[0] === p.name);
    return [...schema.filter((p) => reqd(p) && ok(p)), ...schema.filter((p) => !reqd(p) && ok(p))];
  }
  function buildArgs(c, words) {
    const schema = c.schema || [], of = (k) => schema.find((p) => p.name === k);
    const args = {}, bare = [];
    const once = (k) => { if (k in args) throw new Error(`${k} is given twice`); };
    for (const w of words) {
      const i = w.indexOf("=");
      const k = i > 0 ? w.slice(0, i) : "";
      if (k && of(k)) { once(k); try { args[k] = valueOf(w.slice(i + 1), of(k).type); } catch (e) { throw new Error(`${k}: ${e.message}`); } }
      else if (k && /^[a-z_]+$/.test(k)) throw new Error(`${c.method} has no parameter ${k} (it takes: ${schema.map((p) => p.name).join(", ") || "nothing"})`);
      else bare.push(w);
    }
    let order = bareOrder(schema).filter((p) => !(p.name in args));
    if (bare.length && of("chain") && !("chain" in args) && chainKeys().includes(bare[0])) { args.chain = bare.shift(); order = order.filter((p) => p.name !== "chain"); }
    if (bare.length > order.length) throw new Error(`${c.method} takes ${order.length} bare value${order.length === 1 ? "" : "s"} here, not ${bare.length} (help ${c.method})`);
    bare.forEach((v, i) => { const p = order[i]; try { args[p.name] = valueOf(v, p.type); } catch (e) { throw new Error(`${p.name}: ${e.message}`); } });
    // a coin amount (rpc.help schema coin: the chain's own coin in satoshis): 1.5PEP, once the chain is known
    for (const p of schema) if (p.coin && typeof args[p.name] === "string" && !/^\d+$/.test(args[p.name])) {
      const n = coinAmount(args[p.name], typeof args.chain === "string" ? args.chain : null);
      if (n === null) throw new Error(`${p.name}: ${args[p.name]} is not an amount (satoshis, or coins with the ticker: 1.5PEP)`);
      args[p.name] = n;
    }
    // One side of a swap (swap.place, swap.take): "10 arctest" is 10 coins of that chain, by the chain's own short name.
    if (/^swap\.(?:place|take)$/.test(c.method)) for (const k of ["give", "get"]) if (typeof args[k] === "string") args[k] = legOf(k, args[k]);
    const missing = schema.filter((p) => p.required === true && !(p.name in args)).map((p) => p.name);
    if (missing.length) throw new Error(`${c.method} needs ${missing.join(", ")} (help ${c.method})`);
    return args;
  }

  // --- readable answers --------------------------------------------------------------------------------------------
  const FIRST_COLS = ["key", "name", "method", "id", "tag", "chain", "title", "address", "txid", "height", "state", "amount", "balance"];
  const COINISH = new Set(["amount", "fee", "balance", "pending", "value", "total", "sum", "change", "units_fee", "need", "have"]);
  const cut = (s, n = 44) => (s.length > n ? s.slice(0, n - 1) + "…" : s);
  function cell(v) {
    if (v === null || v === undefined) return "";
    if (typeof v === "string") return cut(v);
    if (Array.isArray(v)) return !v.length ? "(none)" : v.every((x) => typeof x !== "object" || x === null) ? cut(v.join(",")) : `[${v.length} items]`;
    if (typeof v === "object") return "{…}";
    return String(v);
  }
  function readable(v, depth = 0, chain = null, coinAmt = false) {
    const pad = "  ".repeat(depth);
    if (v === null || v === undefined) return pad + "(nothing)\n";
    if (Array.isArray(v)) {
      if (!v.length) return pad + "(none)\n";
      if (v.every((x) => x && typeof x === "object" && !Array.isArray(x))) {
        const flat = (y) => typeof y !== "object" || y === null || Array.isArray(y);
        const cols = FIRST_COLS.filter((k) => v.some((x) => k in x && flat(x[k])));
        for (const x of v) for (const [k, y] of Object.entries(x)) if (!cols.includes(k) && (typeof y !== "object" || y === null || Array.isArray(y)) && cols.length < 8) cols.push(k);
        // What a wallet holds (market.holdings): the coins first, then their tokens, each amount as people count it (the
        // answer counts coins and divisible tokens in their smallest unit, and DigiDollars in cents).
        const held = v.every((x) => x.kind && x.network && "amount" in x);
        const shown = (held ? [...v].sort((a, b) => (b.kind === "coin") - (a.kind === "coin")) : v).slice(0, 200);
        const amount = (x) => (!Number.isInteger(x.amount) ? cell(x.amount) : x.kind === "coin" ? `${coinNum(x.amount)} ${(typeof TICKERS !== "undefined" && Object.hasOwn(TICKERS, x.network) && TICKERS[x.network]) || x.name || ""}`.trim() : x.unit_cents ? `$${(x.amount / x.unit_cents).toFixed(2)}` : x.divisible ? coinNum(x.amount) : String(x.amount));
        const at = (x, c) => (held && c === "amount" ? amount(x) : cell(x[c]));
        const w = cols.map((c) => Math.max(c.length, ...shown.map((x) => at(x, c).length)));
        const row = (cells) => pad + cells.map((c, i) => c.padEnd(w[i])).join("  ").trimEnd() + "\n";
        let s = row(cols.map((c) => c.toUpperCase()));
        for (const x of shown) s += row(cols.map((c) => at(x, c)));
        if (v.length > shown.length) s += `${pad}… ${v.length - shown.length} more (--json for all)\n`;
        return s;
      }
      return v.map((x) => pad + (typeof x === "string" ? x : JSON.stringify(x))).join("\n") + "\n";
    }
    if (typeof v === "object") {
      const ks = Object.keys(v);
      if (!ks.length) return pad + "(empty)\n";
      const ch = chain || (typeof v.chain === "string" ? v.chain : null);
      const w = Math.min(24, Math.max(...ks.map((k) => k.length)));
      let s = "";
      for (const k of ks) {
        const x = v[k];
        if (x && typeof x === "object" && !Array.isArray(x) && Object.keys(x).length && depth < 3) s += `${pad}${k}:\n` + readable(x, depth + 1, ch, coinAmt);
        else if (Array.isArray(x) && x.some((y) => y && typeof y === "object") && depth < 3) s += `${pad}${k}: (${x.length})\n` + readable(x, depth + 1, ch, coinAmt);
        else {
          let t = typeof x === "string" ? x : cell(x);
          // satoshis also in coins, where the answer says its chain (the quote before a send)
          if (ch && COINISH.has(k) && (coinAmt || !["amount", "value", "total", "sum"].includes(k)) && Number.isInteger(x)) t += `  (${coinNum(x)} ${TICKERS[ch] || ch})`;
          s += `${pad}${k.padEnd(w)}  ${t}\n`;
        }
      }
      return s;
    }
    return pad + String(v) + "\n";
  }

  // --- the command table -------------------------------------------------------------------------------------------
  async function table() {
    if (CMDS) return CMDS;
    CMDS = await api("rpc.help");
    BY = new Map(CMDS.map((c) => [c.method, c]));
    cleanHist();
    api("chains.list").then((l) => { CHAINS = l || []; }).catch(() => {});
    return CMDS;
  }
  // in the order of arcaded's commands::AREAS (the CLI's term.rs AREA_ORDER)
  const AREA_ORDER = ["Wallet & sends", "Inscriptions & tokens", "Swaps & trade", "Multisig", "Borrow & DigiDollar", "Chains & indexes", "Earn & mining",
    "ARCADE chain", "Web3: sites, names, feeds", "Apps & services", "People & messages", "Accounts & sign-in", "Explorer", "Mesh & network", "Options & API"];
  const areas = () => [...new Set(CMDS.map((c) => c.area || "Other"))].sort((a, b) => ((AREA_ORDER.indexOf(a) + 1) || 99) - ((AREA_ORDER.indexOf(b) + 1) || 99));
  const mark = (c) => ({ quote: " $", sign: " $", danger: " !", secret: " *" }[c.confirm] || "");
  const first = (s) => cut(String(s || "").split(". ")[0], 96);
  const LEGEND = "\n$ spends or signs (shown first, asked)   ! changes something not easily undone (asked)   * secrets (asked)";
  const lineOf = (c) => "  " + (c.method + mark(c)).padEnd(30) + " " + first(c.summary);

  function helpText(topic) {
    const t = (topic || "").trim();
    if (!t) {
      let s = "Every command the arcade answers, by area. help <area>, help <command>, help <prefix>, help all; help view for the window.\n\n";
      for (const a of areas()) s += `  ${a.padEnd(28)} ${String(CMDS.filter((c) => c.area === a).length).padStart(3)} commands\n`;
      s += `  ${"The window (view …)".padEnd(28)} ${String(VIEW_HELP.length).padStart(3)} commands\n`;
      s += "\nType a command with its arguments: wallet.send to=@frog amount=1.5PEP chain=pep (or bare, in order).\n";
      s += "--json shows the raw answer (json on: always). Tab completes; ↑ ↓ history; paste several lines to run them in turn.\n";
      s += "Terminal: help, clear, history, json on|off, sleep <s>, dock, undock, close.";
      return s;
    }
    if (t === "view" || t === "window") return "The window, steered from here (dock the Terminal to watch it):\n\n" + VIEW_HELP.map(([u, d]) => "  " + u.padEnd(34) + " " + d).join("\n");
    if (t === "all") return areas().map((a) => a + "\n" + CMDS.filter((c) => c.area === a).map(lineOf).join("\n")).join("\n\n") + "\n\n" + "The window\n" + VIEW_HELP.map(([u, d]) => "  " + u.padEnd(30) + " " + d).join("\n") + "\n" + LEGEND;
    const c = BY.get(t);
    if (c) return commandHelp(c);
    const tl = t.toLowerCase(), pre = t.endsWith(".") ? t : t + ".";
    const hit = areas().filter((a) => a.toLowerCase() === tl || a.toLowerCase().split(/[^a-z0-9]+/).includes(tl));
    if (hit.length && !CMDS.some((c) => c.method.startsWith(pre))) return hit.map((a) => a + "\n" + CMDS.filter((c) => c.area === a).map(lineOf).join("\n")).join("\n\n") + "\n" + LEGEND;
    const cs = CMDS.filter((c) => c.method.startsWith(pre) || c.method === t.replace(/\.$/, ""));
    return cs.length ? cs.map(lineOf).join("\n") + "\n" + LEGEND : `No command, area or prefix ${t}. Try help, or help all.`;
  }
  function commandHelp(c) {
    let s = `${c.method}   (${c.area}; needs ${c.needs})\n\n${c.summary}\n\n`;
    const sc = c.schema || [];
    if (!sc.length) s += "No arguments.\n";
    else {
      s += "Arguments (bare values fill: " + (bareOrder(sc).map((p) => p.name).join(", ") || "none") + "):\n";
      for (const p of sc) {
        const bits = [p.type];
        if (p.required) bits.push("required"); else if (p.one_of) bits.push("one of " + p.one_of.join(" | "));
        if (p.default !== undefined && p.default !== null) bits.push("default " + JSON.stringify(p.default));
        if (p.enum) bits.push(p.enum.join(", "));
        if (p.maximum) bits.push("at most " + p.maximum);
        s += `  ${p.name.padEnd(16)} ${bits.join(", ")}  ${p.description || ""}\n`;
      }
    }
    if (c.result?.shape) s += `\nAnswers: ${c.result.shape}\n`;
    s += { quote: "\nA send: it is built and shown first (nothing signed), then sent only when you type yes.", sign: "\nIt signs and broadcasts: you are asked first, with its arguments shown.",
      danger: "\nIt changes something not easily undone: you are asked first.", secret: "\nIts arguments or answer hold secrets: you are asked first, and the line is kept out of the history." }[c.confirm] || "";
    return s;
  }

  // --- asking ------------------------------------------------------------------------------------------------------
  // (halted: Kiko was told to stop; nothing more of her line is asked. wake: ends a sleep.)
  let halted = false, hers = false, wake = null;
  function ask(question) {
    if (halted) return Promise.resolve(false);
    print(question + "  Type yes to go on, anything else stops.", "ask");
    ps.textContent = "yes?>"; ps.classList.add("asking");
    inp.focus();
    // (Kiko's panel says what she waits for.)
    if (hers) document.dispatchEvent(new CustomEvent("kiko-waits", { detail: true }));
    return new Promise((res) => { asking = res; });
  }
  function answer(text) {
    const res = asking; asking = null; ps.textContent = "arcade>"; ps.classList.remove("asking");
    if (hers) document.dispatchEvent(new CustomEvent("kiko-waits", { detail: false }));
    print((text ? "yes?> " : "") + text, "cmd");
    res(/^yes$/i.test(text.trim()));
    // (close or exit typed at the question: a no, and the Terminal closes as it does at its own prompt.)
    if (/^(?:close|exit)$/i.test(text.trim())) shut();
  }
  const shut = () => { if (pane) dock(false); document.querySelector(`nav button[data-tab="${lastTab}"]`)?.click(); };
  const clientRef = () => "term-" + Date.now().toString(16) + "-" + Math.random().toString(16).slice(2, 10);
  const shown = (a) => Object.entries(a).map(([k, v]) => `${k}=${typeof v === "string" ? v : JSON.stringify(v)}`).join(" ");
  const show = (v, json, chain, coinAmt) => block(json ? JSON.stringify(v, null, 2) : readable(v, 0, chain, coinAmt), Array.isArray(v) && !json ? "tbl" : "");

  // asked: the person has said yes to this very line already (Kiko's, below); a send is still built and shown first.
  async function runCommand(c, words, json, asked = false) {
    const args = buildArgs(c, words);
    const takes = (k) => (c.schema || []).some((p) => p.name === k);
    const chain = typeof args.chain === "string" ? args.chain : null;
    const coinAmt = (c.schema || []).some((p) => p.coin);
    // a send's client_ref, shown before it goes: if the answer doesn't come (a timeout), the same ref tells whether it went
    const sending = async (a) => {
      if (a.client_ref) print(`client_ref ${a.client_ref} (if no answer comes: tx.status client_ref=${a.client_ref}; repeating the line makes a new one)`, "dim");
      try { return await api(c.method, a); }
      catch (e) { if (a.client_ref) e.message = `${e.message || e}\nIt may still have gone through: tx.status client_ref=${a.client_ref} (or run ${c.method} again with client_ref=${a.client_ref}: it never pays twice).`; throw e; }
    };
    if (c.confirm === "quote") {
      const q = await api(c.method, { ...args, send: false });
      print("Built, not signed:", "dim");
      show(q, json, chain || q?.chain, coinAmt);
      if (!(await ask(`Sign and send this (${c.method})?`))) { print("Not sent.", "warn"); return; }
      const a = { ...args, send: true };
      if (takes("client_ref") && !a.client_ref) a.client_ref = clientRef();
      const r = await sending(a);
      show(r, json, chain || r?.chain, coinAmt);
      print(r?.txid ? `Sent: ${r.txid}` : "Done.", "ok");
      return;
    }
    if (c.confirm === "sign" || c.confirm === "danger" || c.confirm === "secret") {
      const why = { sign: "signs and broadcasts", danger: "changes something not easily undone", secret: "shows or takes secrets (12 words, keys): make sure no one else sees this screen" }[c.confirm];
      const what = c.confirm === "secret" ? c.method : `${c.method} ${shown(args)}`;
      if (!asked && !(await ask(`${what} ${why}.`))) { print("Not done.", "warn"); return; }
      if (c.confirm === "sign" && takes("client_ref") && !args.client_ref) args.client_ref = clientRef();
      if (c.confirm === "sign") { show(await sending(args), json, chain, coinAmt); return; }
    }
    show(await api(c.method, args), json, chain, coinAmt);
  }

  // --- the window, steered (view ...) -----------------------------------------------------------------------------
  const TAB_ALIAS = { browser: "browse", api: "apitab", chain: "chains", coins: "chains", settings: "options", feed: "home" };
  const tabs = () => [...document.querySelectorAll("nav button[data-tab]")].map((b) => [b.dataset.tab, b.textContent.trim()]);
  const tabOf = (w) => { const k = TAB_ALIAS[w] || w; return tabs().some(([t]) => t === k) ? k : null; };
  const onTab = () => document.querySelector("nav button[data-tab].on")?.dataset.tab || "home";
  const docked = () => !!document.body.dataset.termdock;
  // A theme's desktop layout: every screen its own window, the Terminal one of them, beside the rest.
  const desk = () => document.body.dataset.themed === "desktop";
  // Where view acts: the tab shown (not the Terminal's own); on a desktop, the last other window used.
  const screen = () => { let t = onTab(); if (t === "terminal") { if (!desk()) return null; t = lastTab; } return $(t); };
  const RISKY = /\b(send|sign|pay|tip|remove|delete|uninstall|revoke|burn|claim|publish|inscribe|mint|approve|switch|import|restore|apply|update now|withdraw|transfer|drop|forget|sell|buy|take|place|release)\b/i;
  const VIEW_HELP = [
    ["view", "what the window shows: tab, chain, look, docked"],
    ["view tabs", "every tab"],
    ["view <tab> [chain]", "show a tab (home, wallet, explorer, browser, chains, …), on a chain"],
    ["view chain <key>", "pick the chain every tab follows"],
    ["view explorer [chain] <page> [id]", "an Explorer page: block 1000, tx <txid>, address <a>, …"],
    ["view browse <address>", "the Browser at an address (pond.arcade, an inscription id, …)"],
    ["view app <name or id>", "open an installed app in its own window (several of one name: asked which, by id)"],
    ["view store [words]", "the App Store, searched: each app with its publisher, chain and id"],
    ["view install <id>", "install an app from the App Store (asked first: its name, publisher and chain)"],
    ["view look <theme or default>", "wear an installed theme (the window reloads)"],
    ["view read [n]", "the shown tab's text (first n lines, 120)"],
    ["view buttons", "the shown tab's buttons, numbered"],
    ["view fields", "the shown tab's fields and their values"],
    ["view click <n | #id | text>", "click a button (asked first, every time)"],
    ["view fill <n | #id | label> <value>", "type into a field"],
    ["view scroll <top | bottom | #id>", "scroll the shown tab"],
    ["dock / undock", "the Terminal under the window, or as a tab"],
  ];
  const visible = (e) => !!(e.offsetParent || e.getClientRects().length) && !e.closest("[hidden]");
  const buttons = () => { const s = screen(); return s ? [...s.querySelectorAll("button, a[href], [role=button], summary")].filter(visible) : []; };
  const fields = () => { const s = screen(); return s ? [...s.querySelectorAll("input, select, textarea")].filter((e) => visible(e) && e.type !== "hidden") : []; };
  // a field's name: its label, else what it says of itself, else the short text of the row it sits in
  const rowText = (e) => { const t = (e.closest(".row, .grid > *, td, p, div")?.innerText || "").trim().replace(/\s+/g, " "); return t.length <= 60 ? t : ""; };
  const labelOf = (e) => (e.labels?.[0]?.textContent || e.getAttribute("aria-label") || e.placeholder || e.title || e.name || rowText(e) || "").trim().replace(/\s+/g, " ");
  const textOf = (e) => (e.textContent || e.value || e.title || e.getAttribute("aria-label") || "").trim().replace(/\s+/g, " ");
  function pickEl(list, q, by) {
    if (/^\d+$/.test(q)) return list[Number(q) - 1] || null;
    if (q.startsWith("#")) { const e = screen()?.querySelector(q) || document.querySelector(q); return e && list.includes(e) ? e : null; }
    const ql = q.toLowerCase();
    return list.find((e) => by(e).toLowerCase() === ql) || list.find((e) => by(e).toLowerCase().includes(ql)) || null;
  }
  const flash = (e) => { e.scrollIntoView({ block: "center" }); e.classList.add("term-flash"); setTimeout(() => e.classList.remove("term-flash"), 900); };
  function goTabK(k) {
    if (onTab() === "terminal" && k !== "terminal" && !docked() && !desk()) { dock(true); print("(docked the Terminal under the window, so you see it)", "dim"); }
    document.querySelector(`nav button[data-tab="${k}"]`)?.click();
  }
  function pickChain(k) {
    const c = CHAINS.find((x) => x.key === k);
    if (!c) throw new Error(`no chain ${k} (chains.list)`);
    if (!(c.installed || c.borrowed)) throw new Error(`${c.name} is neither installed nor borrowed here`);
    window.arcadeExplorer?.pickKey?.(k);
  }
  // --- which app: a name isn't enough, since anybody can publish another app of the same name --------------------------
  const SAIDNO = "Not done: the person said no.";
  // (A name is its publisher's words: shown in one line, without marks that hide or turn text.)
  const plainName = (t, n = 60) => cut(String(t ?? "").replace(/[\p{C}\p{Zl}\p{Zp}\s]+/gu, " ").trim(), n);
  const nameOf = (a) => plainName(a.card?.name) || "(no name)";
  const byOf = (a) => `${a.creator_tag ? "@" + plainName(a.creator_tag, 40) + " " : ""}(${a.creator || a.owner || "publisher unknown"})`;
  const appLine = (a) => `"${nameOf(a)}"${a.card?.version ? " v" + plainName(a.card.version, 16) : ""} by ${byOf(a)} on ${plainName(a.chain_name || a.chain)}`;
  const appWarn = (a) => [a.flag ? "! " + plainName(a.flag, 200) : "", a.withdrawn ? "! withdrawn by its publisher" : "", a.trust?.level && a.trust.level !== "green" ? "! " + plainName(a.trust.note || "only one arcade vouches for it", 200) : ""].filter(Boolean);
  const appRows = (list) => list.map((a) => `  ${appLine(a)}${a.installed ? ", installed" : ""}\n    id ${plainName(a.id, 200)}${appWarn(a).map((w) => "\n    " + w).join("")}`).join("\n");
  const appsNamed = (list, q) => { const n = q.trim().toLowerCase(); return list.filter((a) => nameOf(a).toLowerCase() === n); };
  async function storeApps(q) { const r = await api("apps.store", { q: q || "", chain: "" }); return (r?.apps || []).filter((a) => a && a.id); }
  /** The one app `q` means: by its id, or by a name no other app here has. Several: which, for the person to say. */
  function oneApp(list, q) {
    const n = q.trim().toLowerCase(), byId = list.find((a) => String(a.id).toLowerCase() === n);
    if (byId) return byId;
    let hit = appsNamed(list, q);
    if (!hit.length) hit = list.filter((a) => nameOf(a).toLowerCase().includes(n));
    if (hit.length > 1) throw new Error(`${hit.length} apps go by "${plainName(q)}". Say which one, by its id:\n${appRows(hit.slice(0, 12))}`);
    return hit[0] || null;
  }
  /** Everything that tells an app from another, for a yes: its name, publisher, chain, id, warnings, and its namesakes. */
  function appIs(a, list) {
    const same = appsNamed(list, nameOf(a)).filter((x) => x.id !== a.id);
    return [`  Name       ${nameOf(a)}${a.card?.version ? "  (version " + plainName(a.card.version, 16) + ")" : ""}`, `  Publisher  ${byOf(a)}`, `  Chain      ${plainName(a.chain_name || a.chain)}`, `  Id         ${plainName(a.id, 200)}`,
      ...appWarn(a).map((w) => "  " + w), ...(same.length ? [`  ! ${same.length} other app${same.length === 1 ? " has" : "s have"} this name: ${same.slice(0, 4).map((x) => `${byOf(x)} on ${plainName(x.chain_name || x.chain)}`).join("; ")}`] : [])].join("\n");
  }
  async function view(w) {
    const [sub, ...rest] = w;
    if (!sub) {
      const ch = window.arcadeChain?.();
      return block(readable({ tab: onTab(), chain: ch ? `${ch.key} (${ch.name})` : "", look: THEME.current()?.name || "default", layout: document.body.dataset.themed || "default", terminal: docked() ? "docked under the window" : "a tab" }));
    }
    if (sub === "tabs") return block(readable(tabs().map(([k, l]) => ({ tab: k, name: l, shown: k === onTab() }))), "tbl");
    if (sub === "chain") { if (!rest[0]) throw new Error("view chain <key>"); if (!CHAINS.length) CHAINS = await api("chains.list"); pickChain(rest[0]); return print(`Chain: ${rest[0]}`, "ok"); }
    if (sub === "explorer" && rest.length) {
      if (!CHAINS.length) CHAINS = await api("chains.list");
      const ch = chainKeys().includes(rest[0]) ? rest.shift() : null;
      const [page, ...id] = rest;
      goTabK("explorer");
      await window.arcadeExplorer?.open(ch, page, id.length ? id.join(" ") : null);
      return print(`Explorer: ${ch ? ch + " " : ""}${page}${id.length ? " " + id.join(" ") : ""}`, "ok");
    }
    if (sub === "browse" && rest.length) { goTabK("browse"); await window.arcadeBrowse?.go(rest.join(" ")); return print(`Browser: ${rest.join(" ")}`, "ok"); }
    if (sub === "app") {
      const q = rest.join(" ").trim(); if (!q) throw new Error("view app <name or id>");
      const list = (await api("apps.installed")) || [], a = oneApp(list, q);
      if (!a) {
        // Not installed: where it can be got, never something else in its place.
        const store = appsNamed(await storeApps(q), q);
        throw new Error(`no installed app ${plainName(q)}.${store.length ? ` The App Store has:\n${appRows(store)}\nview install <id> installs one.` : " view store <words> looks in the App Store."}`);
      }
      // Kiko's: the person sees which app this is, by everything that tells it from another of its name.
      if (hers && !(await ask(`Kiko wants to open this app:\n${appIs(a, list)}\n`))) throw new Error(SAIDNO);
      const l = await api("apps.launch", { chain: a.chain, txid: a.txid });
      await invoke("open_app", { id: l.id, title: l.title, frame: l.frame });
      if (l.caution) print(`! ${l.caution}`, "warn");
      if (l.withdrawn) print(`Its publisher has withdrawn it${l.withdrawn.reason ? ": " + plainName(l.withdrawn.reason, 200) : "."}`, "warn");
      return print(`Opened ${appLine(a)}.`, "ok");
    }
    if (sub === "store") {
      const q = rest.join(" ").trim();
      goTabK("apps"); document.querySelector('#ap2-views button[data-v="store"]')?.click();
      const box = $("ap2-q"); if (box) { box.value = q; box.dispatchEvent(new Event("input", { bubbles: true })); }
      const list = await storeApps(q);
      if (!list.length) return print(q ? `The App Store has no app for ${plainName(q)}.` : "The App Store is empty here.", "warn");
      return block(appRows(list.slice(0, 12)) + (list.length > 12 ? `\n… ${list.length - 12} more, on the screen` : ""));
    }
    if (sub === "install") {
      const q = rest.join(" ").trim(); if (!q) throw new Error("view install <id> (view store <words> lists apps with their ids)");
      const list = await storeApps(q.includes(":") ? q.split(":").pop() : q), a = oneApp(list, q);
      if (!a) throw new Error(`the App Store has no app ${plainName(q)} (view store <words>)`);
      if (a.installed) return print(`Installed already: ${appLine(a)}. view app ${plainName(a.id, 200)} opens it.`, "ok");
      if (!(await ask(`${hers ? "Kiko wants to install" : "Install"} this app:\n${appIs(a, list)}\nIt follows its publisher's updates.`))) { if (hers) throw new Error(SAIDNO); return print("Not installed.", "warn"); }
      await api("apps.install", { chain: a.chain, txid: a.txid });
      return print(`Installed ${appLine(a)}. view app ${plainName(a.id, 200)} opens it.`, "ok");
    }
    if (sub === "look") {
      const q = rest.join(" ").toLowerCase(); if (!q) throw new Error("view look <theme name or default>");
      if (q === "default") { if (!(await ask("The window reloads in the default look."))) return; THEME.clear(); return; }
      const a = (await THEME.installedThemes()).find((x) => (x.card?.name || "").toLowerCase().includes(q));
      if (!a) throw new Error(`no installed theme ${q}`);
      if (!(await ask(`The window reloads wearing ${a.card.name}.`))) return;
      return THEME.use(a);
    }
    if (sub === "read") {
      const s = screen(); if (!s) throw new Error("the Terminal is the tab shown: view <tab> first");
      const lines = s.innerText.split("\n").map((x) => x.trimEnd()).filter((x, i, a) => x || a[i - 1]);
      const n = Number(rest[0]) || 120;
      block(lines.slice(0, n).join("\n"));
      if (lines.length > n) print(`… ${lines.length - n} more lines (view read ${lines.length})`, "dim");
      return;
    }
    if (sub === "buttons") { const l = buttons(); return block(l.length ? l.map((e, i) => `${String(i + 1).padStart(3)}  ${cut(textOf(e) || "(no text)", 60)}${e.id ? "   #" + e.id : ""}${e.disabled ? "   (off)" : ""}`).join("\n") : "(no buttons shown)"); }
    if (sub === "fields") { const l = fields(); return block(l.length ? l.map((e, i) => `${String(i + 1).padStart(3)}  ${cut(labelOf(e) || e.type, 40).padEnd(40)}  ${e.type === "password" ? "••••" : e.type === "checkbox" ? (e.checked ? "[x]" : "[ ]") : cut(String(e.value), 40)}${e.id ? "   #" + e.id : ""}`).join("\n") : "(no fields shown)"); }
    if (sub === "click") {
      const q = rest.join(" "); if (!q) throw new Error("view click <n | #id | text>");
      const e = pickEl(buttons(), q, textOf); if (!e) throw new Error(`no button ${q} on this tab (view buttons)`);
      // Every click asks (a button may pay, show a key or remove something whatever its text says); RISKY ones say so.
      if (!(await ask(`Click "${textOf(e)}"${e.id ? " (#" + e.id + ")" : ""} on ${onTab()}?${RISKY.test(textOf(e)) ? " It may spend, sign or remove something." : ""}`))) return print("Not clicked.", "warn");
      flash(e); e.click(); return print(`Clicked "${cut(textOf(e), 60)}".`, "ok");
    }
    if (sub === "fill") {
      if (rest.length < 2) throw new Error("view fill <n | #id | label> <value>");
      const value = rest.pop(), q = rest.join(" ");
      const e = pickEl(fields(), q, labelOf); if (!e) throw new Error(`no field ${q} on this tab (view fields)`);
      if (e.type === "checkbox" || e.type === "radio") e.checked = /^(1|true|yes|on|x)$/i.test(value); else e.value = value;
      e.dispatchEvent(new Event("input", { bubbles: true })); e.dispatchEvent(new Event("change", { bubbles: true }));
      flash(e); return print(`${labelOf(e) || q}: ${e.type === "password" ? "••••" : value}`, "ok");
    }
    if (sub === "scroll") {
      const s = screen(); const q = rest[0] || "top";
      const box = scroller(onTab());
      if (q === "top") box.scrollTop = 0; else if (q === "bottom") box.scrollTop = box.scrollHeight;
      else { const e = (s || document).querySelector(q); if (!e) throw new Error(`nothing ${q}`); flash(e); }
      return;
    }
    const k = tabOf(sub);
    if (!k) throw new Error(`no tab or view command ${sub} (help view)`);
    if (rest[0]) { if (!CHAINS.length) CHAINS = await api("chains.list"); pickChain(rest[0]); }
    goTabK(k);
    print(`Showing ${tabs().find(([t]) => t === k)?.[1] || k}${rest[0] ? " on " + rest[0] : ""}.`, "ok");
  }

  // --- docking -----------------------------------------------------------------------------------------------------
  let pane = null;
  function dock(on) {
    if (on && !pane) {
      pane = document.createElement("div"); pane.id = "t-dockpane";
      const grip = document.createElement("div"); grip.className = "t-grip"; grip.title = "Drag to resize";
      grip.addEventListener("pointerdown", (e) => {
        grip.setPointerCapture(e.pointerId);
        const move = (m) => { const hgt = Math.max(140, Math.min(innerHeight - 120, innerHeight - m.clientY)); document.body.style.setProperty("--term-h", hgt + "px"); };
        const up = () => { grip.removeEventListener("pointermove", move); grip.removeEventListener("pointerup", up); store.set(HEIGHT, document.body.style.getPropertyValue("--term-h")); };
        grip.addEventListener("pointermove", move); grip.addEventListener("pointerup", up);
      });
      pane.append(grip, box); document.body.append(pane);
      document.body.dataset.termdock = "1";
      const hgt = store.get(HEIGHT, ""); if (hgt) document.body.style.setProperty("--term-h", hgt);
      $("t-docked").hidden = false; $("t-dock").textContent = "Undock (as a tab)";
      store.set(DOCK, true);
      if (onTab() === "terminal") document.querySelector(`nav button[data-tab="${lastTab}"]`)?.click();
    } else if (!on && pane) {
      sec.prepend(box); pane.remove(); pane = null;
      delete document.body.dataset.termdock;
      $("t-docked").hidden = true; $("t-dock").textContent = "Dock under the window";
      store.set(DOCK, false);
      document.querySelector('nav button[data-tab="terminal"]')?.click();
    }
    showHint();
    setTimeout(() => inp.focus(), 0);
  }
  $("t-dock").onclick = () => dock(!pane);
  $("t-undock").onclick = () => dock(false);
  $("t-clear").onclick = () => { out.replaceChildren(); inp.focus(); };

  // --- one line ----------------------------------------------------------------------------------------------------
  // Which lines the history keeps: never a secret command, a command that takes a secret (rpc.help schema secret)
  // however it was typed, anything typed into a field (it may be a password), a line that names a secret, or one that
  // looks like recovery words or a private key, whatever it was typed after (secretline.js).
  const SECRET_WORDS = /\b(phrase|wif|words|secret|password|pass|pin|login|blob|signature|key|cred|qr|token|seed|mnemonic|priv\w*)=/i;
  function mayKeep(line) {
    let words; try { words = tokenize(line).filter((w) => w !== "--json"); } catch { words = line.trim().split(/\s+/); }
    const [name, sub] = words, c = BY.get(name);
    if ((c && (c.confirm === "secret" || (c.schema || []).some((p) => p.secret))) || SECRET_WORDS.test(line)) return false;
    if ((name === "view" || name === "open") && sub === "fill") return false;
    // Before the command table is here no line is called unknown.
    return !secretLine(line, !CMDS || !!c || BUILTINS.includes(name) || ["?", "cls", "exit"].includes(name));
  }
  // A history saved before these rules: what they don't keep goes from it, on this computer too.
  function cleanHist() {
    const kept = hist.filter((l) => typeof l === "string" && mayKeep(l));
    if (kept.length === hist.length) return;
    hist = kept; hIdx = hist.length;
    store.set(HIST, hist);
  }
  // What people write: in a line of Kiko's its spaces and apostrophes belong to it, quoted or not (text=You've been great).
  const PROSE = ["text", "memo", "note", "bio", "about", "message", "title", "description", "reason", "comment"];
  /** Her line's words: a value of free text runs to the next argument of this command, or to the end. */
  function proseWords(line) {
    const name = /^\s*([a-z0-9_.]+)(?=\s)/i.exec(line)?.[1], sc = BY.get(name)?.schema;
    if (!sc) return tokenize(line);
    const names = sc.map((p) => p.name), first = new RegExp(`\\s(${sc.filter((p) => PROSE.includes(p.name) && /string/.test(p.type || "string")).map((p) => p.name).join("|") || "(?!)"})=`).exec(line);
    if (!first) return tokenize(line);
    const at = first.index, from = at + first[0].length;
    let rest = line.slice(from), tail = "";
    const q = rest[0];
    // Quoted and closed before the next argument (or the end): as it is typed everywhere else.
    if ((q === '"' || q === "'") && new RegExp(`^${q}(?:[^${q}\\\\]|\\\\.)*${q}(?=\\s|$)`).test(rest)) return tokenize(line);
    // (chain= and the like after it are arguments; a word such as a=b in the text is text.)
    const next = new RegExp(`\\s(?:(?:${names.join("|")})=|--json(?:\\s|$))`).exec(rest);
    if (next) { tail = rest.slice(next.index); rest = rest.slice(0, next.index); }
    let v = rest.trim();
    if (/^(["'])[^]*\1$/.test(v) && v.length > 1) v = v.slice(1, -1);
    return [...tokenize(line.slice(0, at)), first[1] + "=" + v, ...(tail ? proseWords(name + tail).slice(1) : [])];
  }
  // The words of a line, and whether its answer is wanted as JSON.
  function wordsOf(line, prose = false) {
    let json = jsonDefault;
    return { words: (prose ? proseWords(line) : tokenize(line)).filter((w) => (w === "--json" ? ((json = true), false) : true)), json };
  }
  // kiko: her line's own { words, json, asked }, as they were decided on (never read from the line again).
  async function run(line, kiko = null) {
    line = line.trim();
    if (!line || line.startsWith("#")) return true;
    if (!kiko) print("arcade> " + line, "cmd");
    let read;
    try { read = kiko || wordsOf(line); } catch (e) { print(e.message, "bad"); return false; }
    const { words, json } = read;
    if (words.some((w) => w === "--yes" || w === "-y")) { print("--yes is for the arcade command line; the window always asks.", "bad"); return false; }
    const [name, ...rest] = words;
    const keep = () => {
      if (!mayKeep(line)) return;
      if (hist[hist.length - 1] !== line) { hist.push(line); if (hist.length > 500) hist = hist.slice(-500); store.set(HIST, hist); }
    };
    try {
      await table();
      keep();
      switch (name) {
        case "help": case "?": block(helpText(rest.join(" "))); return true;
        case "clear": case "cls": out.replaceChildren(); return true;
        case "history": block(hist.slice(-(Number(rest[0]) || 50)).map((l, i, a) => String(hist.length - a.length + i + 1).padStart(4) + "  " + l).join("\n") || "(empty)"); return true;
        case "json": jsonDefault = rest[0] !== "off"; print(`Answers as ${jsonDefault ? "JSON" : "text"}.`, "dim"); return true;
        case "sleep": await new Promise((r) => { const t = setTimeout(r, Math.min(Number(rest[0]) || 1, kiko ? 60 : 3600) * 1000); wake = () => { clearTimeout(t); r(); }; }); wake = null; return true;
        case "echo": print(rest.join(" ")); return true;
        case "dock": dock(true); return true;
        case "undock": dock(false); return true;
        case "close": case "exit": shut(); return true;
        case "view": case "open": await view(rest); return true;
      }
      const c = BY.get(name);
      if (!c) {
        const near = CMDS.filter((x) => x.method.startsWith(name + ".") || x.method.includes(name)).slice(0, 8).map((x) => x.method);
        print(`No command ${name}.${near.length ? " Did you mean: " + near.join(", ") + "?" : " help lists them."}`, "bad");
        return false;
      }
      await runCommand(c, rest, json, !!kiko?.asked);
      return true;
    } catch (e) {
      print(e.message || String(e), "bad");
      return false;
    }
  }
  // Several lines (pasted): one after another, stopping at the first that fails.
  async function script(lines) {
    busy = true;
    try { for (const l of lines) if (!(await run(l))) { print("Stopped: the line above failed.", "warn"); break; } }
    finally { busy = false; inp.focus(); }
  }

  // --- completion and hints ----------------------------------------------------------------------------------------
  const BUILTINS = ["help", "clear", "history", "json", "sleep", "echo", "dock", "undock", "close", "view", "open"];
  const VIEW_SUBS = ["tabs", "chain", "explorer", "browse", "app", "store", "install", "look", "read", "buttons", "fields", "click", "fill", "scroll"];
  function candidates(before) {
    let words; try { words = tokenize(before); } catch { return { stem: "", list: [] }; }
    const ends = /\s$/.test(before) || !before;
    const stem = ends ? "" : words.pop() || "";
    if (!words.length) return { stem, list: [...BUILTINS, ...(CMDS || []).map((c) => c.method)].filter((n) => n.startsWith(stem)) };
    const name = words[0];
    if (name === "help") return { stem, list: [...new Set([...(CMDS || []).map((c) => c.method), ...(CMDS || []).map((c) => c.method.split(".")[0] + "."), "all", "view", ...areas().map((a) => a.split(/[^A-Za-z0-9]+/)[0].toLowerCase())])].filter((n) => n.startsWith(stem)) };
    if (name === "view" || name === "open") {
      if (words.length === 1) return { stem, list: [...VIEW_SUBS, ...tabs().map(([k]) => k)].filter((n) => n.startsWith(stem)) };
      if (["chain", "explorer"].includes(words[1]) || (tabOf(words[1]) && words.length === 2)) return { stem, list: chainKeys().filter((n) => n.startsWith(stem)) };
      if (words[1] === "click") return { stem, list: buttons().map((e) => e.id ? "#" + e.id : "").filter((n) => n && n.startsWith(stem)) };
      if (words[1] === "fill") return { stem, list: fields().map((e) => e.id ? "#" + e.id : "").filter((n) => n && n.startsWith(stem)) };
      return { stem, list: [] };
    }
    const c = BY.get(name); if (!c) return { stem, list: [] };
    const sc = c.schema || [];
    const eq = stem.indexOf("=");
    if (eq > 0) {
      const p = sc.find((x) => x.name === stem.slice(0, eq)); const v = stem.slice(eq + 1);
      let vals = [];
      if (p?.enum) vals = p.enum; else if (p?.name === "chain") vals = chainKeys(); else if (/boolean/.test(p?.type || "")) vals = ["true", "false"];
      return { stem, list: vals.filter((x) => x.startsWith(v)).map((x) => stem.slice(0, eq + 1) + x) };
    }
    // named ones, and as many of the bare order as bare values were typed (a chain key first: chain)
    const used = new Set(words.slice(1).filter((w) => w.includes("=")).map((w) => w.split("=")[0]));
    const bare = words.slice(1).filter((w) => !w.includes("="));
    if (bare.length && chainKeys().includes(bare[0]) && sc.some((p) => p.name === "chain")) { used.add("chain"); bare.shift(); }
    bareOrder(sc).filter((p) => !used.has(p.name)).slice(0, bare.length).forEach((p) => used.add(p.name));
    return { stem, list: sc.filter((p) => !used.has(p.name)).map((p) => p.name + "=").filter((n) => n.startsWith(stem)) };
  }
  function complete() {
    const at = inp.selectionStart, before = inp.value.slice(0, at), after = inp.value.slice(at);
    const { stem, list } = candidates(before);
    if (!list.length) return;
    let common = list[0];
    for (const x of list) while (!x.startsWith(common)) common = common.slice(0, -1);
    if (common.length > stem.length || list.length === 1) {
      const add = common.slice(stem.length) + (list.length === 1 && !common.endsWith("=") && !common.endsWith(".") ? " " : "");
      inp.value = before + add + after; inp.selectionStart = inp.selectionEnd = at + add.length;
    } else {
      block(list.slice(0, 120).join("   ") + (list.length > 120 ? `   … ${list.length - 120} more` : ""), "dim");
    }
    showHint();
  }
  // The Terminal's box is a private one (common.js puts other pages away): any line may take recovery words or a key.
  // Docked, it is marked by the line typed: private while that is one that does, or holds them already.
  function takesSecret(l) {
    const w = l.trim().split(/\s+/), c = BY.get(w[0]);
    return SECRET_WORDS.test(l) || !!(c && (c.schema || []).some((p) => p.secret)) || (/^(view|open)$/.test(w[0]) && w[1] === "fill") || secretLine(l, true);
  }
  function showHint() {
    inp.toggleAttribute("data-private", !pane || takesSecret(inp.value));
    if (asking) { hint.textContent = "yes runs it; anything else stops"; return; }
    let w; try { w = tokenize(inp.value); } catch { w = []; }
    const c = w[0] && BY.get(w[0]);
    if (c) {
      const used = new Set(w.slice(1).map((x) => x.split("=")[0]));
      hint.textContent = c.method + mark(c) + "  " + (c.schema || []).map((p) => (used.has(p.name) ? "✓" : "") + p.name + (p.required ? "" : "?")).join(" ") + "  — " + first(c.summary);
    } else if (w[0] === "view" || w[0] === "open") hint.textContent = "view " + VIEW_SUBS.join(" | ") + " | <tab>";
    else hint.textContent = CMDS ? "help · help <area> · help <command> · help view · Tab completes" : "";
  }

  // --- keys --------------------------------------------------------------------------------------------------------
  inp.addEventListener("keydown", async (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      const line = inp.value; inp.value = "";
      if (asking) { answer(line); return; }
      if (busy) { print("Still running the last command…", "dim"); inp.value = line; return; }
      hIdx = hist.length + 1; draft = "";
      busy = true;
      try { await run(line); } finally { busy = false; hIdx = hist.length; showHint(); }
    } else if (e.key === "Tab") { e.preventDefault(); if (!asking) { await table().catch(() => {}); complete(); } }
    else if (e.key === "ArrowUp") { e.preventDefault(); if (hIdx === hist.length) draft = inp.value; if (hIdx > 0) { hIdx--; inp.value = hist[hIdx] || ""; } showHint(); }
    else if (e.key === "ArrowDown") { e.preventDefault(); if (hIdx < hist.length - 1) { hIdx++; inp.value = hist[hIdx]; } else { hIdx = hist.length; inp.value = draft; } showHint(); }
    else if (e.key === "l" && e.ctrlKey) { e.preventDefault(); out.replaceChildren(); }
    else if ((e.key === "c" && e.ctrlKey && !inp.value.slice(inp.selectionStart, inp.selectionEnd)) || e.key === "Escape") {
      if (asking) { answer(""); e.preventDefault(); } else if (inp.value) { print("arcade> " + inp.value + " ^C", "dim"); inp.value = ""; showHint(); e.preventDefault(); }
    }
  });
  inp.addEventListener("input", showHint);
  inp.addEventListener("paste", (e) => {
    const t = e.clipboardData?.getData("text") || "";
    if (!t.includes("\n") || asking) return;
    e.preventDefault();
    if (busy) return print("Still running the last command…", "dim");
    script((inp.value + t).split(/\r?\n/)); inp.value = ""; showHint();
  });
  out.addEventListener("click", () => { if (!getSelection().toString()) inp.focus(); });

  // --- opening -----------------------------------------------------------------------------------------------------
  let greeted = false;
  async function greet() {
    if (greeted) return; greeted = true;
    print("Arcade terminal. Every command the arcade answers, by name; view steers this window.", "ok");
    try { await table(); print(`${CMDS.length} commands in ${areas().length} areas. Type help to begin.`, "dim"); } catch (e) { greeted = false; print(e.message, "bad"); }
    showHint();
  }
  function open() { if (pane) { greet(); inp.focus(); return; } document.querySelector('nav button[data-tab="terminal"]')?.click(); }
  document.querySelector('nav button[data-tab="terminal"]').addEventListener("click", () => { greet(); setTimeout(() => inp.focus(), 0); });
  // the tab the Terminal came from (Close, docking and view go back there)
  document.addEventListener("click", (e) => { const b = e.target.closest?.("nav button[data-tab]"); if (b && b.dataset.tab !== "terminal") lastTab = b.dataset.tab; }, true);
  document.addEventListener("keydown", (e) => {
    if (e.ctrlKey && (e.key === "`" || e.code === "Backquote")) {
      e.preventDefault();
      if (pane || onTab() !== "terminal") open(); else document.querySelector(`nav button[data-tab="${lastTab}"]`)?.click();
    }
  });
  $("o-terminal")?.addEventListener("click", open);
  cleanHist();
  if (store.get(DOCK, false)) { dock(true); greet(); }

  // --- Kiko's lines (kiko.js, when she is on and told to do it) ---------------------------------------------------
  // She types one line at a time here, shown as kiko> with what it printed. Whoever runs her model gives the orders, so
  // only the plain reads below run at once: any other line is asked of the person first, shown whole, and only their typed
  // yes at this prompt runs it (she has no way to answer). A send is then built, shown and asked as for anyone. She never
  // runs a command that takes or shows secrets, and never reads or fills the window's fields (they may hold a password).
  // What a line printed goes back to her (and so to the model's seller), cut short, unless it looks like wallet words or a
  // private key. Reads that tell of the person (messages, contacts, groups, folders, addresses, a tab's text) are asked.
  const KIKO_READS = new Set(["status", "start.status", "update.status", "chains.list", "chains.status", "chains.queue", "chains.offers", "chains.default",
    "market.holdings", "borrow.status", "tx.status", "tx.fee", "inscribe.status", "inscribe.estimate", "ord.inscribe_status", "ord.inscribe_estimate",
    "mine.status", "stake.status", "arc.status", "arc.block", "arc.pool", "arc.earning", "tag.check", "tag.resolve", "dunes.name_check",
    "explorer.summary", "explorer.blocks", "explorer.block", "explorer.tx", "explorer.address", "explorer.tag", "explorer.name", "explorer.token",
    "explorer.tokens", "explorer.search", "explorer.find_sha"]);
  const KIKO_WINDOW = ["view <tab> [chain]  show a tab: home, wallet, apps, messages, explorer, browse, chains, options",
    "view store <words>  open the App Store on a search; it prints each app with its publisher and id", "view app <name or id>  open an installed app in its own window  [asks]", "view install <id>  install an app, by the id view store printed  [asks]"];
  const KIKO_VIEWS = ["", "tabs", "chain", "explorer", "scroll"];
  // The 12 words are on the screen (a new wallet's, or Options' Back up).
  const wordsShown = () => [...document.querySelectorAll(".phrase, .o-bk-words")].some((e) => visible(e) && e.textContent.trim());
  // Her line's words as shown and asked: one that isn't plain in quotes, what can't be seen in it (a line break, a mark
  // that turns the text around) as its code.
  const lineShown = (w) => w.map((x) => (/^[^\s"'\p{C}]+$/u.test(x) ? x : JSON.stringify(x))).join(" ")
    .replace(/[\p{C}\p{Zl}\p{Zp}]/gu, (c) => "\\u{" + c.codePointAt(0).toString(16) + "}");
  /** Her swap offer in plain words, for the yes (thrown when it is none). */
  function offerIs(words) {
    const a = buildArgs(BY.get("swap.place"), words.slice(1));
    const leg = (l) => {
      if (l?.kind !== "coin" || !/^\d+$/.test(l.amount || "") || Object.keys(l).some((k) => !["chain", "kind", "amount", "asset"].includes(k))) throw new Error('Kiko offers coins only: swap.place give="10 arctest" get="100 dgbtest". The Swap app does the rest.');
      return `${coinNum(Number(l.amount))} ${TICKERS[l.chain] || l.chain} (${CHAINS.find((c) => c.key === l.chain)?.name || l.chain}${/test/.test(l.chain) ? ", test coins" : ", REAL coins"})`;
    };
    return `Kiko wants to place a swap offer for you:\n  You give  ${leg(a.give)}\n  You get   ${leg(a.get)}\nAnybody may take it, whole, until you cancel it in the Swap app (My orders). Your side is then locked by itself, without asking again, and network fees come on top. Keep this arcade on until a swap has finished.\n`;
  }
  // What becomes of her line, by its words: { no: why it isn't run } or { ask: whether the person is asked first }.
  function kikoRule(w) {
    const name = w[0], sub = (w[1] || "").toLowerCase(), c = BY.get(name);
    if (w.some((x) => x === "--yes" || x === "-y")) return { no: "--yes isn't taken here; the person answers every ask." };
    // (key= with a chain's own short name says which chain, no secret.)
    // An offer from this wallet's own coins takes no key: the arguments that do are never hers.
    const offer = name === "swap.place" && !w.some((x) => /^(?:key|payout|payout_dd|maker_fee)=/.test(x)) && w.slice(1).every((x) => /^(?:give|get)=/.test(x));
    if (offer) return { ask: true, swap: true };
    // By a transaction id nobody can tell one app from another: the window's own commands say which it is.
    if (/^apps\.(?:install|launch|open)$/.test(name || "")) return { no: "use view install <id> or view app <id>: they show the person which app it is, and by whom. view store <words> lists apps with their ids." };
    const told = w.filter((x) => !(/^key=[a-z0-9]{2,12}$/.test(x) && Object.hasOwn(TICKERS, x.slice(4))));
    if ((c && (c.confirm === "secret" || (c.schema || []).some((p) => p.secret))) || SECRET_WORDS.test(told.join(" ")) || secretLine(told.join(" "), true))
      return { no: `${name} takes or shows secrets (12 words, keys, passwords). The person runs it themselves, here or in its tab.` };
    // (Whoever runs her model gives these lines: what she remembers is the person's to read and change, in Options.)
    if (/^kiko\./.test(name || "")) return { no: "what Kiko remembers is kept, read and deleted by the person: Options, Kiko." };
    if (name === "view" || name === "open") {
      if (sub === "fields" || sub === "fill") return { no: "Kiko doesn't read or fill the window's fields. Ask the person to type it." };
      if ((sub === "read" || sub === "buttons") && wordsShown()) return { no: "wallet words are on the screen. The person puts them away first." };
      // (A click and a look ask by themselves, saying which button or theme it is.)
      // (So do an app opened and one installed.)
      if (["click", "look", "app", "install"].includes(sub)) return { ask: false };
      if (sub === "store") return { ask: false };
      return { ask: !(KIKO_VIEWS.includes(sub) || (tabOf(sub) && !(sub === "browse" && w.length > 2))) };
    }
    if (c) return { ask: !(KIKO_READS.has(name) && c.confirm === "" && (c.needs === "public" || c.needs === "read")) };
    if (name === "help" || name === "?" || name === "sleep") return { ask: false };
    return BUILTINS.includes(name) ? { ask: true } : { no: `there is no command ${name} (help lists them).` };
  }
  // The Terminal brought back where the person sees it: they may have closed it, gone to another tab, or shut its window
  // while she was at work or waited for their yes. It is the same one, with all that was printed.
  function kikoShow() {
    if (!pane && (onTab() !== "terminal" || !visible(box))) dock(true);
    if (asking) inp.focus();
  }
  async function kikoLine(line) {
    line = String(line || "").split(/\r?\n/)[0].trim();
    if (!line || line.startsWith("#")) return { ok: false, text: "(empty line)" };
    if (asking) { kikoShow(); return { ok: false, text: "Not run: the Terminal still waits for the person's own yes or no to an earlier line. Ask them to answer it there first." }; }
    if (busy) return { ok: false, text: "The terminal is busy with another line; wait for it." };
    busy = hers = true; halted = false;
    const got = [];
    let ok = false;
    try {
      await table();
      const { words, json } = wordsOf(line, true);
      const may = words.length ? kikoRule(words) : { no: "the line is empty." };
      if (may.no) return { ok: false, text: "Not run: " + may.no };
      kikoShow();
      await greet();
      print("kiko> " + lineShown(words), "kiko");
      if (may.ask) {
        const what = may.swap ? offerIs(words) : `Kiko wants to run: ${lineShown(words)}\n`;
        if (!(await ask(what))) { print("Not done.", "warn"); return { ok: false, text: "Not done: the person said no." }; }
        // (The screen may have changed while they thought about it.)
        const now = kikoRule(words);
        if (now.no) { print("Not run: " + now.no, "warn"); return { ok: false, text: "Not run: " + now.no }; }
      }
      heard = got;
      ok = await run(line, { words, json, asked: may.ask });
    } catch (e) {
      return { ok: false, text: e.message || String(e) };
    } finally { heard = null; busy = hers = halted = false; showHint(); }
    const text = got.join("\n");
    if (!window.arcadeKiko || window.arcadeKiko.secretIn(text)) return { ok, text: "(Not given to you: what it printed looks like wallet words or a private key. Go on without it.)" };
    return { ok, text: text.length > 2400 ? text.slice(0, 2400) + `\n… (cut here: ${text.length - 2400} more characters that you can't see. What you look for may be in them: say so, or ask with a narrower line.)` : text };
  }
  // Whether her line would change something (a send, a setting, a click), by its words: not for somebody who only asked.
  async function kikoChanges(line) {
    await table();
    let w; try { w = wordsOf(String(line).split(/\r?\n/)[0].trim(), true).words; } catch { return false; }
    const c = BY.get(w[0]);
    if (c) return !(c.confirm === "" && (c.needs === "public" || c.needs === "read"));
    return ["view", "open"].includes(w[0]) && ["click", "look", "install"].includes((w[1] || "").toLowerCase());
  }
  // Her Stop: a line waiting for its yes isn't run, a sleep ends, and nothing more is asked for her.
  function kikoStop() {
    if (!hers) return;
    halted = true;
    if (asking) answer("");
    wake?.();
  }
  // The commands a question may need, for her prompt: by name and area, with their parameters and what is asked first.
  async function kikoCommands(q, n = 40) {
    await table();
    const ws = String(q || "").toLowerCase().match(/[a-z0-9_]{3,}/g) || [];
    const score = (c) => ws.reduce((s, w) => s + (c.method.includes(w) ? 3 : 0) + ((c.area || "").toLowerCase().includes(w) ? 1 : 0) + ((c.summary || c.does || "").toLowerCase().includes(w) ? 1 : 0), 0);
    // What the window itself does comes first when something is to be opened, shown or found.
    const win = /\b(?:open|show|pull|bring|go to|launch|start|view|find|where|install|download|app|apps|store|screen|tab|page|window)\b/i.test(q) ? KIKO_WINDOW : [];
    const sw = /\b(?:swap|trade|exchange|offer)\b/i.test(q) ? ['swap.place give="<amount> <chain>" get="<amount> <chain>"  offer coins for coins, e.g. swap.place give="10 arctest" get="100 dgbtest"  [asks]'] : [];
    return [...win, ...sw, ...CMDS.map((c) => [score(c), c]).filter(([s, c]) => s > 0 && !kikoRule([c.method]).no).sort((a, b) => b[0] - a[0] || kikoRule([a[1].method]).ask - kikoRule([b[1].method]).ask).filter(([, c]) => !(sw.length && c.method === "swap.place")).slice(0, n)
      .map(([, c]) => `${c.method} ${(c.schema || []).map((p) => p.name + (p.required ? "" : "?")).join(" ")}${kikoRule([c.method]).ask ? "  [asks" + (c.confirm ? ": " + c.confirm : "") + "]" : ""}`)];
  }

  window.arcadeTerminal = { open, dock: () => dock(true), undock: () => dock(false), docked, run: (l) => script(String(l).split(/\r?\n/)), kiko: { show: kikoShow, waits: () => !!(hers && asking), line: kikoLine, changes: kikoChanges, commands: kikoCommands, stop: kikoStop }, parse: { tokenize, coinAmount, valueOf, buildArgs, readable } };
})();
