/* Wallet → MWEB (Litecoin chains): the account's MWEB address and coins (arcaded mwebwallet.rs), sending from MWEB to
 * an MWEB address or back to a Litecoin address (a peg-out), and moving the wallet's Litecoin into MWEB (a peg-in;
 * mwebsend.rs, docs/MWEB.md). The tab shows only on chains whose MWEB the operator turned on (Options → Chains). */
const MW = { index: 2, timer: null, on: new Set(), review: null };

const mwChain = (ch) => (ch.key === "ltc" || ch.key === "ltctest") && MW.on.has(ch.key);

// Which chains have MWEB on (mweb.status); the tab follows when that changed.
async function mwRefreshOn() {
  let st;
  try { st = await api("mweb.status"); } catch { return; }
  const on = new Set((st.chains || []).filter((c) => c.on).map((c) => c.chain));
  const changed = on.size !== MW.on.size || [...on].some((k) => !MW.on.has(k));
  MW.on = on;
  if (changed && typeof drawPane === "function" && $("w-mweb")) drawPane(picked());
}

function mwCopy(text, btn) {
  navigator.clipboard.writeText(text).then(() => { btn.textContent = "Copied"; setTimeout(() => { btn.textContent = "Copy"; }, 1500); });
}

// An arcade error in litoshis, said in the coin ("not enough coins: have X, need Y", "not enough MWEB coins: X for Y and a fee of Z").
function mwSays(ch, m) {
  let x = m.match(/not enough MWEB coins: (\d+) for (\d+) and a fee of (\d+)/);
  if (x) return `Not enough in MWEB: you have ${coins(+x[1], ch.key)}, this needs ${coins(+x[2] + +x[3], ch.key)} (${coins(+x[2], ch.key)} and a fee of ${coins(+x[3], ch.key)}).`;
  x = m.match(/have (\d+), need (\d+)/);
  if (x) return `Not enough Litecoin in this wallet: you have ${coins(+x[1], ch.key)}, this needs ${coins(+x[2], ch.key)} (the amount and its fees).`;
  return m;
}

// A form's Review: build without sending (send: false), show what it costs, then Send for real.
function mwForm(ch, title, hint, fields, build) {
  const note = h("p", { class: "msg" });
  const confirm = h("div", { class: "mw-confirm", hidden: true });
  const review = h("button", { class: "primary" }, "Review");
  review.onclick = async () => {
    note.textContent = ""; note.className = "msg";
    let req;
    try { req = build(); } catch (e) { note.textContent = e.message; note.className = "msg bad"; return; }
    review.disabled = true;
    try {
      const r = await api(req.cmd, { ...req.args, send: false });
      MW.review = req;
      const send = h("button", { class: "primary" }, "Send");
      const cancel = h("button", {}, "Cancel");
      cancel.onclick = () => { MW.review = null; confirm.hidden = true; };
      send.onclick = async () => {
        send.disabled = true;
        try {
          const s = await api(req.cmd, { ...req.args, send: true });
          MW.review = null; confirm.hidden = true;
          for (const f of fields) for (const i of f.tagName === "INPUT" ? [f] : f.querySelectorAll("input")) i.value = "";
          note.textContent = `Sent: ${s.txid}. It shows below until a block carries it.`; note.className = "msg ok";
          setTimeout(() => drawMweb(ch), 1500);
        } catch (e) { send.disabled = false; note.textContent = mwSays(ch, e.message); note.className = "msg bad"; }
      };
      confirm.replaceChildren(...req.describe(r), h("div", { class: "row" }, send, cancel));
      confirm.hidden = false;
    } catch (e) { note.textContent = mwSays(ch, e.message); note.className = "msg bad"; }
    review.disabled = false;
  };
  return h("div", { class: "mw-form" }, h("h3", {}, title), h("p", { class: "wl-hint" }, hint), ...fields, h("div", { class: "row" }, review), confirm, note);
}

async function drawMweb(ch) {
  clearTimeout(MW.timer);
  const box = $("w-mweb");
  if (!mwChain(ch)) { box.replaceChildren(h("p", { class: "wl-hint" }, "MWEB is on Litecoin only.")); return; }
  // While a form is being filled in or reviewed, the page is left as it is.
  if (MW.review || (box.contains(document.activeElement) && document.activeElement.tagName === "INPUT")) {
    MW.timer = setTimeout(() => { if (picked().key === ch.key && W.tab === "mweb") drawMweb(ch); }, 5000);
    return;
  }
  const r = await api("mweb.wallet", { chain: ch.key }).catch((e) => ({ error: e.message }));
  if (picked().key !== ch.key || W.tab !== "mweb") return;
  if (r.error) { box.replaceChildren(h("p", { class: "msg bad" }, r.error)); return; }
  if (!r.on) {
    box.replaceChildren(h("p", { class: "wl-hint" }, "MWEB is off for this chain on this arcade. Whoever runs it can turn it on in Options → Chains."));
    return;
  }
  const c = r.chains[0];
  let addr = c.address;
  if (MW.index !== 2) {
    const a = await api("mweb.address", { chain: ch.key, index: MW.index }).catch(() => null);
    if (a) addr = a.address;
  }
  const s = c.scan;
  const scan = s.done
    ? `Every MWEB block looked through, to block ${num(s.at)}.`
    : s.at == null
      ? `Looking through the MWEB blocks from block ${num(s.from)}…`
      : `Looking through the MWEB blocks: ${s.pct.toFixed(1)}% (block ${num(s.at)} of ${num(s.tip)}). Coins sent before that show up when it gets there.`;
  const held = new Set(c.held || []);
  const unspent = c.coins.filter((x) => x.spent == null), spent = c.coins.filter((x) => x.spent != null);
  const row = (x) => h("div", { class: "wl-row", title: x.id },
    h("span", { class: "amt" }, coins(x.value, ch.key)),
    h("span", { class: "where" }, x.index === 0 ? "change" : x.index === 1 ? "peg-in" : `address ${x.index - 1}`),
    h("span", { class: "when" }, x.spent != null ? `block ${num(x.height)} · spent in ${num(x.spent)}` : held.has(x.id) ? `block ${num(x.height)} · being spent` : `block ${num(x.height)}`));
  const kinds = { send: "MWEB send", pegout: "Back to Litecoin", pegin: "Into MWEB" };
  const waiting = (c.pending || []).map((p) => h("div", { class: "wl-row", title: p.txid },
    h("span", { class: "amt" }, coins(p.amount, ch.key)),
    h("span", { class: "where" }, `${kinds[p.kind] || p.kind}${p.kind === "pegin" ? "" : ` to ${p.to.slice(0, 14)}…`}`),
    h("span", { class: "when" }, `waiting for a block · fee ${coins(p.fee, ch.key)}`)));
  const copy = h("button", { class: "small" }, "Copy");
  copy.onclick = () => mwCopy(addr, copy);

  const to = h("input", { placeholder: "an MWEB address, or a Litecoin address to move coins back", autocomplete: "off", spellcheck: "false" });
  const amt = h("input", { placeholder: "amount, for example 0.5, or all", inputmode: "decimal", autocomplete: "off" });
  const allBtn = h("button", { class: "small", onclick: () => { amt.value = "all"; } }, "All");
  const sendForm = mwForm(ch, "Send from MWEB",
    "To an MWEB address, the amount stays private. To an ordinary Litecoin address it leaves MWEB (a peg-out): it arrives in the block that carries it and can be spent 6 blocks later.",
    [to, h("div", { class: "row" }, amt, allBtn)], () => {
      const all = amt.value.trim().toLowerCase() === "all";
      const sats = all ? "all" : toSats(amt.value), dest = to.value.trim();
      if (!dest) throw new Error("Enter where it goes.");
      if (!sats) throw new Error("Enter an amount, for example 0.5, or all");
      return { cmd: "mweb.send", args: { chain: ch.key, to: dest, amount: sats }, describe: (r) => [
        h("div", {}, `${r.kind === "pegout" ? "Move" : "Send"} ${coins(r.amount, ch.key)} to ${r.to}`),
        h("div", { class: "s" }, `fee ${coins(r.fee, ch.key)} · spends ${r.inputs} MWEB coin${r.inputs === 1 ? "" : "s"}${all ? " · everything, no change" : ` · ${coins(r.change, ch.key)} change back to MWEB`}`),
        r.note ? h("div", { class: "s" }, r.note) : null] };
    });
  const pin = h("input", { placeholder: "amount, for example 1", inputmode: "decimal", autocomplete: "off" });
  const pegForm = mwForm(ch, "Move Litecoin into MWEB",
    "From this wallet's Litecoin on this chain into its MWEB address (a peg-in). It arrives less a small MWEB fee once a block carries it.",
    [pin], () => {
      const sats = toSats(pin.value);
      if (!sats) throw new Error("Enter an amount, for example 1");
      return { cmd: "mweb.pegin", args: { chain: ch.key, amount: sats }, describe: (r) => [
        h("div", {}, `Move ${coins(r.amount, ch.key)} from ${r.from} into MWEB`),
        h("div", { class: "s" }, `${coins(r.arrives, ch.key)} arrives in MWEB · fees ${coins(r.fee, ch.key)} in all`)] };
    });

  box.replaceChildren(
    h("p", { class: "wl-hint" }, "MWEB keeps amounts and addresses out of sight on the chain."),
    h("div", { class: "wl-recv" },
      h("span", { class: "lbl" }, MW.index === 2 ? "MWEB address" : `MWEB address ${MW.index - 1}`),
      h("div", {}, h("code", { class: "mw-addr" }, addr), " ", copy),
      qrImg(addr),
      h("div", { class: "row" },
        h("button", { class: "small", onclick: () => { MW.index = Math.min(MW.index + 1, 1001); drawMweb(ch); } }, "New address"),
        MW.index !== 2 ? h("button", { class: "small", onclick: () => { MW.index = 2; drawMweb(ch); } }, "First address") : null)),
    h("p", {}, h("b", {}, "MWEB balance: "), coins(c.balance, ch.key)),
    h("p", { class: "wl-hint" }, scan),
    ...(waiting.length ? [h("h3", {}, "Waiting for a block"), h("div", { class: "wl-rows" }, ...waiting)] : []),
    h("div", { class: "wl-rows" }, ...(unspent.length ? unspent.map(row) : [h("div", { class: "x-empty" }, s.done ? "No MWEB coins yet." : "None found so far.")])),
    ...(spent.length ? [h("details", {}, h("summary", {}, `Spent (${spent.length})`), h("div", { class: "wl-rows" }, ...spent.map(row)))] : []),
    sendForm,
    pegForm,
    h("p", { class: "wl-hint" }, "The same 12 words show these MWEB coins in Cake Wallet."),
    h("div", { class: "row" }, h("button", { class: "small", onclick: async (e) => {
      e.target.disabled = true;
      await api("mweb.rescan", { chain: ch.key }).catch(() => null);
      drawMweb(ch);
    } }, "Look through again")));
  if (!s.done || waiting.length) MW.timer = setTimeout(() => { if (picked().key === ch.key && W.tab === "mweb") drawMweb(ch); }, s.done ? 20000 : 5000);
}

mwRefreshOn();
document.querySelector('nav button[data-tab="wallet"]')?.addEventListener("click", () => mwRefreshOn());
