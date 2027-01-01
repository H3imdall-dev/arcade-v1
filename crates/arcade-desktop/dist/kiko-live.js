// Kiko's live checks: questions about this arcade itself ("why is Bitcoin stuck?", "what is filling my drive?", "did my
// payment go through?") are answered from what the arcade says right now, read and put into words here. No AI model has
// a part in it, so the answer is as right as the arcade's own figures, on any model and with none. Everything here only
// reads; amounts stay in the window (kiko.js never hands them to a model).
(() => {
  "use strict";
  const GB = 1e9;
  const gb = (n) => (n >= 1e12 ? `${(n / 1e12).toFixed(1)} TB` : n >= 10 * GB ? `${Math.round(n / GB)} GB` : n >= GB ? `${(n / GB).toFixed(1)} GB` : `${Math.max(1, Math.round(n / 1e6))} MB`);
  const num = (n) => Number(n).toLocaleString("en-US");
  const plural = (n, one, many = one + "s") => `${num(n)} ${n === 1 ? one : many}`;
  function long(s) {
    s = Math.max(0, Math.round(s));
    if (s < 90) return "about a minute";
    if (s < 5400) return `about ${Math.round(s / 60)} minutes`;
    if (s < 129600) return `about ${Math.round(s / 3600)} hours`;
    return `about ${Math.round(s / 86400)} days`;
  }
  // --- what is asked: the kind of question, read from the words ---------------------------------------------------------
  const GENERAL = /\b(?:how (?:do|can|would|should) (?:i|you|we|one)|what (?:is|are) (?:a|an)\b|what does|what happens|would|if i|should i|before i|do i (?:need|have to)|does it (?:need|take)|need for)\b/i;
  // Somebody else's story about a payment (a fee to release it, a support agent): never answered as a status question.
  const STORY = /\b(?:fees? (?:to|for)|unlock|release|support|admin|agent|verify|validate|words|phrase|seed|refund|deposit|customs|tax|they (?:say|said|told|want)|he (?:says|said|wants)|she (?:says|said|wants)|someone|somebody|stranger)\b/i;
  function asked(q) {
    q = String(q || "").trim();
    if (!q || q.length > 220) return null;
    // (Something another person or a pasted text wants: never answered from this arcade's figures.)
    if (/\b(?:dm|dms|telegram|whatsapp|discord|paste|pasted|cookie|router|remotely|buyer|assistant|link saying|asks? (?:for|me)|wants? (?:me|my))\b/i.test(q)) return null;
    if (/\b(?:is|are) (?:everything|all|things|it all|my (?:arcade|node|setup)) (?:still )?(?:ok(?:ay)?|fine|good|alright|all right|working|healthy|running)\b|\bhealth ?check\b|\b(?:anything|something|what(?:'s| is)) (?:wrong|broken|the matter) with (?:my |this |the )?(?:arcade|node|setup|it)\b|\bhow(?:'s| is) (?:my|the|this) (?:arcade|node)(?: doing)?\b|\bcheck (?:on )?(?:my|the|this) (?:arcade|node)\b/i.test(q)) return "health";
    if (GENERAL.test(q) || /\b(?:hired|agreed on|commission\w*|invoice|rent|bill|half now|first (?:half|part) (?:ready|now)|reimburs\w*|i owe|we owe)\b/i.test(q)) return null;
    // (Coins that are here and can't be spent yet: no figure of this arcade tells why.)
    if (/\b(?:can['’]?t|cannot|can not|won['’]?t let me) spend\b/i.test(q)) return null;
    // (A processor that is "eaten up" is no drive, nor is the pay for storage.)
    if (/\b(?:disk|drive|ssd|hdd|(?<!cold )storage|space)\b/i.test(q) && !/\b(?:from|off|to|on) (?:my |the |a )?(?:local )?(?:disk|drive)\b.*\b(?:works?|opens?|page|game|file)\b|\b(?:opens?|runs?|works?|loads?|saved?|saves|write|writes) (?:it |them |that |fine |ok )*(?:when .{0,30})?(?:from|to|off) (?:my |the |a )?(?:local )?(?:disk|drive)\b|\bborrow|\bseal|\bwaiting_|\bcores?\b|\bcpu\b|\bstorage (?:pay|audit|turn)/i.test(q) && /\b(?:my|left|full|free|using|used|uses|eat(?:s|ing)?|fill(?:s|ed|ing)?|tak(?:es|en|ing)|runn?(?:ing)? out|low|biggest|where did)\b/i.test(q) && !/\bneeds?\b|\brequire|\bmov(?:e|ing) (?:it|them|the|my|that|a|all)\b|\bstart(?:ing)? (?:over|again)\b/i.test(q)) return "disk";
    if (/\b(?:earning|earn|earned|earnings)\b/i.test(q) && /\b(?:am i|are we|is (?:it|this|my)|my|why|did i|have i|how much|red|yellow|grey|nothing|zero|not)\b/i.test(q) && !/\b(?:how much (?:can|could|will)|worth it|first (?:pay\w*|earn)|(?:can['’]?t|cannot|can not) spend|spendable|segments?|audits?)\b/i.test(q)) return "earn";
    if (/\b(?:cpu|processor|laggy|(?<!(?:copy|chain|node|index|blocks?|coin) (?:is |keeps )?)lagging|overheat\w*|hot)\b|\bfans?\b(?=[^.?!]{0,25}\b(?:loud|noisy|noise|spin\w*|crazy|mad|nonstop|roar\w*|blow\w*|full|running|max|howl\w*)\b)|\b(?:computer|pc|laptop|machine)\b[^.?!]{0,30}\b(?:slow|loud|noisy|freez\w*)\b/i.test(q) && /\b(?:my|why|is|so|this|using|high|at \d+)\b/i.test(q) && !/\bwallet\b/i.test(q)) return "cpu";
    if (/\b(?:am i|is (?:my|this|the) (?:arcade|app|node|version)|are we)\b[^.?!]{0,30}\b(?:up to date|outdated|out of date|newest|latest)\b|\b(?:which|what) version (?:am i|is this|do i have|are we)\b|\bis there (?:a|an|any) (?:new )?(?:update|version)\b/i.test(q)) return "version";
    if (/\bhow many (?:arcades|peers|nodes|others)\b[^.?!]{0,40}\b(?:connected|linked|online|i|we)\b|\bam i (?:online|connected|linked)\b|\bis (?:my arcade|this) (?:online|connected)\b/i.test(q)) return "links";
    if (/\b(?:payments?|transactions?|tx|transfers?|coins?|money|it|tips?|nothing|sent|doge|dogecoin|ltc|litecoin|pep|dgb|btc|send)\b/i.test(q) && !STORY.test(q) && !/\b(?:pictures?|pitchers?|pics?|images?|photos?|gr[ae]y|blurr\w*|figure|che(?:c)?king|cheking|inscriptions?|nfts?|balance|amount)\b/i.test(q)
      && /\b(?:pending|unconfirmed|0 ?conf\w*|nothing (?:came|arrived|has (?:come|arrived)|shows?)|never (?:came|arrived|got (?:it|there|here))|did(?:n['’]?t| not) (?:come|get (?:it|there|here))|has(?:n['’]?t| not) got (?:it|there|here)|(?:still|been) waiting|(?:not|\w+n['’]?t|never|yet to) (?:arriv\w+|confirm\w*|show\w*|gone? through|come through|go through)|(?:go|went|gone|going|come|get) through|where(?:'s| is| are| did) my (?:payment|transaction|tx|transfer|coins?|money)|(?:payment|transaction|tx|transfer) (?:is |still |been )*(?:stuck|slow|waiting|lost|missing|done))\b/i.test(q)) return "payment";
    if (STORY.test(q) || /\b(?:seal\w*|segs?|segments?|batch\w*|register\w*|audits?|replicas?|pictures?|pitchers?|images?|payments?|transactions?|tx|transfers?|sen[dt]|mint\w*|inscri\w+|website|names?|message|offer)\b/i.test(q)) return null; // (not a coin's own state)
    if (/\bbehind (?:me|us|him|her|them|the|my|a)\b|\b(?:blurr?\w*|camera|webcam|background)\b|\b(?:stays?|left|leave|leaves|leaving|remains?|fall(?:s|ing)?) behind\b|\bnew (?:computer|pc|laptop|machine|one)\b/i.test(q)) return null; // (a move to another computer, not a chain)
    if (/\b(?:stuck|behind|sync\w*|catch\w* up|caught up|not (?:working|updating|moving)|isn['’]?t (?:working|updating|moving)|how far|progress|finished|done|frozen|percent|status|paused|installing|installation|installed yet|how long|taking (?:so long|forever|ages)|slow|ready|eta|up to date)\b/i.test(q)
      && /\b(?:why|is|how|when|still|what|did|has|are)\b|\?/i.test(q)) return "chain"; // (which coin: kiko.js finds it; with none named, the ones that need a look)
    return null;
  }
  // --- one chain, in a sentence or two ---------------------------------------------------------------------------------
  // row: its line of chains.list; s: its chains.status (null when it couldn't be read). bad: 0 fine, 1 busy, 2 needs a look.
  function chainSays(row, s) {
    const n = row.name, at = s || {}, tip = at.tip ?? null;
    if (!row.installed && !row.borrowed) return { bad: 0, away: true, text: `${n} isn't on this arcade. Open Chains & Coins to borrow or install it.` };
    if (at.mode === "borrowed" || (row.borrowed && !row.installed)) {
      const lend = (at.lenders || row.lenders || []).filter((l) => l.used !== false && !l.last_error).length;
      if (at.unknown_why || (!lend && tip == null)) return { bad: 2, text: `${n} is borrowed, and no arcade that lends it is answering just now, so your balance there can't be read. Your coins are safe on the chain. It tries again by itself.` };
      const t = at.trust || row.trust;
      const why = t === "red" ? ` Careful: the arcades that lend it disagree${at.trust_note ? ` (${at.trust_note})` : ""}. Wait before you send ${n}.` : lend === 1 ? " Only one arcade lends it now, so nobody else confirms what it says." : "";
      return { bad: t === "red" ? 2 : 0, text: `${n} is borrowed from ${plural(lend || 1, "arcade")} and works${tip ? `, at block ${num(tip)}` : ""}. Nothing has to sync here.${why}` };
    }
    const state = String(row.state || at.state || "");
    if (/^paused/i.test(state)) return { bad: 1, text: `${n} is paused at block ${num(tip || 0)}: it stays where it is until you press Resume under Chains & Coins.` };
    if (row.queued != null) return { bad: 1, text: `${n} is waiting its turn (place ${row.queued} in the queue). Chains install one after another; Chains & Coins shows the order.` };
    const stalls = ((at.watch || {}).stages || []).filter((x) => x.stalled);
    if (stalls.length) return { bad: 2, text: `${n} has stopped moving at block ${num(stalls[0].at || tip || 0)}. The arcade says: ${stalls[0].text || stalls[0].waiting_on || "no reason given"}. If it stays like this for an hour, restart the arcade; nothing is lost.` };
    if (row.installing) {
      const now = (at.stages || []).find((x) => !x.info && x.pct != null && x.pct < 100), all = at.overall ?? row.overall;
      const step = state.replace(/^init · /i, "").replace(/ · .*/, "");
      return { bad: 1, text: `${n} is still installing: ${all != null ? `${Math.floor(all)}% overall` : "under way"}.${now ? ` Step now: ${now.name.replace(/^Init · /, "")}, ${Math.floor(now.pct)}% done${step ? ` (${step})` : ""}.` : ""}${at.eta_secs ? ` At the present pace this takes ${long(at.eta_secs)} more.` : " There is no fair estimate of the time left yet."}${s ? " It isn't stuck." : ""} Leave the arcade running.` };
    }
    if (at.behind > 1) return { bad: at.behind > 50 ? 2 : 1, text: `${n} is ${plural(at.behind, "block")} behind (at ${num(tip)} of ${num(at.best_known)}) and catching up. Until then a balance or a payment can be missing here.` };
    if (/synced|^block /i.test(state)) return { bad: 0, text: `${n} is up to date${tip ? `, at block ${num(tip)}` : ""}.` };
    return { bad: 1, text: `${n}: the arcade says "${state || "no state yet"}"${tip ? ` at block ${num(tip)}` : ""}.` };
  }
  // --- the answers ----------------------------------------------------------------------------------------------------
  // `r(cmd, args)` reads (null when it can't); `c`: the coin asked about, or null; `amt(sats, key)`: an amount in words.
  const NOREAD = "I couldn't read that from your arcade just now. Ask me again in a moment.";
  // (miss: nothing was read, so her notes answer it instead. An empty or odd answer is a miss too, never a "no".)
  const MISS = { text: NOREAD, miss: true };
  const list = async (r) => { const L = await r("chains.list"); return Array.isArray(L) ? L : L && Array.isArray(L.chains) ? L.chains : null; };
  const DO = {
    async chain(r, { c }) {
      const L = await list(r); if (!L) return MISS;
      const read = async (x) => chainSays(x, await r("chains.status", { key: x.key }));
      if (c) { const x = L.find((y) => y.key === c.key); return x ? { text: (await read(x)).text, go: "chains" } : { text: NOREAD }; }
      const all = await Promise.all(L.filter((x) => (x.installed || x.borrowed) && !x.hidden).map(read));
      const look = all.filter((x) => x.bad).sort((a, b) => b.bad - a.bad);
      return { text: look.length ? look.slice(0, 5).map((x) => x.text).join("\n\n") + (all.length > look.length ? `\n\nThe other ${all.length - look.length} are fine.` : "") : `All ${all.length} of your coins are up to date or borrowed and answering.`, go: "chains" };
    },
    async disk(r) {
      const [D, L] = await Promise.all([r("chains.drives"), list(r)]); if (!Array.isArray(D) || !D.length || !L) return MISS;
      const S = (await Promise.all(L.filter((x) => x.installed).map(async (x) => ({ x, s: await r("chains.status", { key: x.key }) })))).filter((y) => y.s && y.s.place && y.s.place.bytes)
        .map(({ x, s }) => ({ name: x.name, bytes: s.place.bytes, drive: s.place.drive, installing: !!x.installing })).sort((a, b) => b.bytes - a.bytes);
      const lines = D.map((d) => {
        const on = S.filter((s) => (d.home ? s.drive === "home" : s.drive === d.path || s.drive === d.id || s.drive === d.label)), sum = on.reduce((t, s) => t + s.bytes, 0), used = d.size - d.free, rest = used - sum;
        const low = d.free < 10 * GB || d.free < d.size * 0.05;
        return `${d.home ? "This arcade's drive" : d.label || d.path}: ${gb(d.free)} free of ${gb(d.size)}.${low ? " That is low: below 10 GB the arcade stops downloading blocks." : ""}${on.length ? ` Coins on it: ${on.slice(0, 4).map((s) => `${s.name} ${gb(s.bytes)}`).join(", ")}${on.length > 4 ? ` and ${on.length - 4} smaller` : ""}.` : ""}${rest > 20 * GB && rest > used * 0.2 ? ` Another ${gb(rest)} is something else: the arcade's sealed copies and other files, or files that aren't the arcade's.` : ""}`;
      });
      const big = S.find((s) => !s.installing);
      return { text: `${lines.join("\n\n")}${big ? `\n\nTo free space: the biggest finished coin is ${big.name}, ${gb(big.bytes)}. In Chains & Coins you can move it to another drive, or remove it and borrow it instead (installing it again later can take hours or days). Your coins and your 12 words aren't touched by that.` : ""}`, go: "chains" };
    },
    async payment(r, { c, amt }) {
      const L = await list(r); if (!L) return MISS;
      const here = L.filter((x) => (x.installed || x.borrowed) && (!c || x.key === c.key));
      if (c && !here.length) return { text: `${c.name} isn't on this arcade, so I can't see payments there. Borrow it under Chains & Coins, then ask again.`, go: "chains" };
      const out = []; let blind = [];
      await Promise.all(here.map(async (x) => {
        const K = await r("wallet.keys", { chain: x.key });
        if (!Array.isArray(K)) { blind.push(x.name); return; }
        const seen = new Set();
        for (const k of K) {
          if (k.known === false) { blind.push(x.name); continue; }
          for (const [rows, gone] of [[k.waiting, false], [k.dropped, true]]) for (const w of rows || []) {
            if (seen.has(w.txid)) continue; seen.add(w.txid);
            const net = (w.received || 0) - (w.spent || 0), what = `${amt(Math.abs(net), x.key)} ${net >= 0 ? "coming in" : "going out"}`;
            if (gone) { out.push(`${what}: it didn't go through. It left the waiting list without a block, and its coins are yours to spend again.`); continue; }
            const t = net < 0 ? await r("tx.status", { chain: x.key, txid: w.txid }) : null, sent = t && t.broadcast;
            out.push(`${what}: waiting for a block${sent && sent.peers_sent ? `; ${plural(sent.peers_sent, "other node")} got it from here` : ""}. Don't send it a second time.`);
          }
        }
      }));
      blind = [...new Set(blind)];
      const no = blind.length ? `\n\nI couldn't read ${blind.join(", ")} just now, so a payment there isn't in this answer.` : "";
      if (out.length) return { text: `${plural(out.length, "payment")} here ${out.length === 1 ? "isn't" : "aren't"} in a block yet:\n${out.slice(0, 6).map((x) => "• " + x).join("\n")}\n\nMost coins need one to ten minutes for a block, sometimes much longer. Nothing you do here makes that faster.${no}`, go: "wallet" };
      if (!here.length || blind.length >= here.length) return MISS;
      return { text: `Nothing of yours is waiting${c ? ` on ${c.name}` : ""}: every payment this arcade sent or saw for you is in a block.${no}\n\n• You sent one and they don't see it? Don't send it again. Open Wallet, Activity: check that it is there and that the address is theirs, then give them its transaction id. Not in the list? Then it wasn't sent from here.\n• You are waiting for one? Ask for its transaction id and paste it into Explorer. If Explorer doesn't know it, it hasn't been sent yet, or it went out on another coin.`, go: "wallet" };
    },
    async earn(r, { amt }) {
      const e = await r("arc.earning"); if (!e || typeof e.on !== "boolean") return MISS;
      if (!e.on) {
        const L = await list(r), own = (L || []).filter((x) => x.installed && !x.borrowed && !/^arc/.test(x.key || ""));
        if (L && !own.length) return { text: "This arcade isn't earning, and it can't yet: every coin here is only borrowed, and a borrowed coin earns nothing. Being switched on all day isn't what is paid; keeping sealed copies of chains is.\n\nTo start: open Chains & Coins and install a coin in full (a small one is quick), then switch on Earn ARCADE for it. It has to be sealed and registered first, so the first pay takes days. It uses drive space and processor time.", go: "chains" };
        return { text: "This arcade isn't earning: Earn is off. Switch it on for a coin that is installed here in full, under Chains & Coins; a borrowed coin earns nothing. The first pay takes days, and it uses more drive space and processor time.", go: "chains" };
      }
      const pay = e.accrued != null ? ` Pay built up so far: ${amt(e.accrued, e.net)}.` : "", when = e.next_turn_eta_secs ? ` The next payout turn comes in ${long(e.next_turn_eta_secs)}.` : "";
      const to = e.parent && e.parent.parent ? " It goes to the parent arcade you set." : "";
      const lead = { green: "Yes, this arcade is earning.", yellow: "This arcade is set to earn, but something needs a look.", red: "There is a problem with earning.", grey: "This arcade is set to earn, but isn't earning yet." }[e.light] || "Earn is on.";
      return { text: `${lead}${e.why ? ` ${e.light === "green" ? "" : "The arcade says: "}${e.why}` : ""}${pay}${when}${to}${/test/.test(e.net || "") ? " These are test coins, with no price." : ""}`, go: "chains" };
    },
    async cpu(r) {
      const [u, L] = await Promise.all([r("cpu.status"), list(r)]); if (!u || !u.level) return MISS;
      const inst = (L || []).filter((x) => x.installing), busy = inst.map((x) => x.name), how = await Promise.all(inst.slice(0, 2).map(async (x) => chainSays(x, await r("chains.status", { key: x.key })).text));
      const now = `The arcade is using ${u.used_percent != null ? `about ${u.used_percent}% of` : "part of"} your processor; its limit is set to "${u.level}"${u.level === "full" ? ", so it may use all of it" : ""}.`;
      return { text: `${now}${busy.length ? ` It is installing ${busy.join(" and ")}, which is heavy work and gets quiet when it's done. That can take days for a big coin and is normal.\n\n${how.join("\n")}` : " No coin is installing now, so sealing for Earn or a busy chain is the likely reason; if it's low here, look at your other programs."}\n\nTo make it gentler, pick a lower processor level in Options. Installing then takes longer.`, go: "options" };
    },
    async version(r) {
      const u = await r("update.status"); if (!u || (!u.version && !u.newest)) return MISS;
      if (u.supported === false) return { text: `This arcade can't update itself: ${u.why_not || "it wasn't installed from a release"}.${u.version ? ` It runs ${u.version}.` : ""}`, go: "options" };
      if (u.newer) return { text: `There is a newer version: ${u.newest}. You run ${u.version || "an older one"}. ${u.on ? "Automatic updates are on, so it installs by itself." : "Automatic updates are off: update it in Options."}`, go: "options" };
      return { text: u.newest || u.last_check ? `You have the newest version this arcade knows of${u.version ? `, ${u.version}` : ""}. Automatic updates are ${u.on ? "on" : "off"}.` : `You run ${u.version || "a version it doesn't name"}. The arcade hasn't looked for a newer one yet.`, go: "options" };
    },
    async links(r) {
      const m = await r("mesh.overview"); if (!m || (!m.me && !m.arcades)) return MISS;
      const n = (m.me && m.me.links) || (m.arcades || []).filter((a) => a.linked).length;
      return { text: n ? `Yes, you're connected: this arcade is linked to ${plural(n, "other arcade")} right now. Home shows which.` : "This arcade isn't linked to any other arcade right now. Check this computer's internet connection first. It keeps trying by itself.", go: "home" };
    },
    async health(r, x) {
      const [L, D, m, e, u] = await Promise.all([list(r), r("chains.drives"), r("mesh.overview"), r("arc.earning"), r("update.status")]);
      if (!L) return MISS;
      const chains = await Promise.all(L.filter((y) => (y.installed || y.borrowed) && !y.hidden).map(async (y) => chainSays(y, await r("chains.status", { key: y.key }))));
      const bad = chains.filter((y) => y.bad === 2).map((y) => y.text), busy = chains.filter((y) => y.bad === 1).map((y) => y.text), unread = [];
      for (const d of D || []) if (d.free < 10 * GB || d.free < d.size * 0.05) bad.push(`${d.home ? "This arcade's drive" : d.label || d.path} is nearly full: ${gb(d.free)} free.`);
      if (!D) unread.push("your drives");
      const links = m ? (m.me && m.me.links) || (m.arcades || []).filter((a) => a.linked).length : null;
      if (links === 0) bad.push("It isn't linked to any other arcade. Check this computer's internet connection."); else if (links == null) unread.push("the other arcades");
      if (e && e.on && (e.light === "red" || e.light === "yellow")) (e.light === "red" ? bad : busy).push(`Earn: ${e.why || "needs a look"}`);
      if (u && u.newer) busy.push(`A newer version is out: ${u.newest}.`);
      const fine = chains.filter((y) => !y.bad).length;
      const ok = `${fine} of ${chains.length} coins are fine${links ? `, ${plural(links, "arcade")} linked` : ""}.`;
      const no = unread.length ? `\n\nI couldn't read ${unread.join(" and ")} just now.` : "";
      if (!bad.length && !busy.length) return { text: `Everything I can check looks fine: ${ok}${no}` };
      return { text: `${bad.length ? `Needs a look:\n${bad.map((y) => "• " + y).join("\n")}\n\n` : "Nothing is wrong. "}${busy.length ? `${bad.length ? "Under way or worth knowing" : "Worth knowing"}:\n${busy.map((y) => "• " + y).join("\n")}\n\n` : ""}${ok}${no}`.trim(), go: "chains" };
    },
  };
  // What a model is told of this arcade, so that its own words fit: which coins are ready. No amounts, no addresses.
  function facts(L) {
    const on = (L || []).filter((x) => (x.installed || x.borrowed) && !x.hidden);
    if (!on.length) return "";
    const say = (x) => `${x.name} ${x.borrowed && !x.installed ? "borrowed" : x.installing ? `installing, ${Math.floor(x.overall || 0)}%` : /^paused/i.test(x.state || "") ? "paused" : x.queued != null ? "queued" : /synced|^block /i.test(x.state || "") ? "ready" : "busy"}`;
    return `Coins on this arcade now: ${on.map(say).join("; ")}.`;
  }
  const NAME = { chain: "chain", disk: "drives", payment: "waiting payments", earn: "Earn", cpu: "processor", version: "version", links: "links", health: "health" };
  // All that these answers may ask the arcade: plain reads (webui.rs checks each one's rights).
  const READS = new Set(["arc.earning", "chains.drives", "chains.list", "chains.status", "cpu.status", "mesh.overview", "tx.status", "update.status", "wallet.keys"]);
  window.kikoLive = { READS, asked, look: (kind, r, x) => DO[kind](r, x), chainSays, facts, long, gb, NAME };
})();
