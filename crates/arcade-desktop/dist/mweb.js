/* Wallet → MWEB (Litecoin chains): the account's MWEB address and the MWEB coins sent to it (arcaded mwebwallet.rs,
 * docs/MWEB.md). The tab shows only on chains whose MWEB the operator turned on (Options → Chains). */
const MW = { index: 2, timer: null, on: new Set() };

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

async function drawMweb(ch) {
  clearTimeout(MW.timer);
  const box = $("w-mweb");
  if (!mwChain(ch)) { box.replaceChildren(h("p", { class: "wl-hint" }, "MWEB is on Litecoin only.")); return; }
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
  const unspent = c.coins.filter((x) => x.spent == null), spent = c.coins.filter((x) => x.spent != null);
  const row = (x) => h("div", { class: "wl-row", title: x.id },
    h("span", { class: "amt" }, coins(x.value, ch.key)),
    h("span", { class: "where" }, x.index === 0 ? "change" : x.index === 1 ? "peg-in" : `address ${x.index - 1}`),
    h("span", { class: "when" }, x.spent != null ? `block ${num(x.height)} · spent in ${num(x.spent)}` : `block ${num(x.height)}`));
  const copy = h("button", { class: "small" }, "Copy");
  copy.onclick = () => mwCopy(addr, copy);
  box.replaceChildren(
    h("p", { class: "wl-hint" }, "MWEB keeps amounts and addresses out of sight on the chain. This wallet can receive MWEB coins and show them; sending from MWEB is not built yet."),
    h("div", { class: "wl-recv" },
      h("span", { class: "lbl" }, MW.index === 2 ? "MWEB address" : `MWEB address ${MW.index - 1}`),
      h("div", {}, h("code", { class: "mw-addr" }, addr), " ", copy),
      qrImg(addr),
      h("div", { class: "row" },
        h("button", { class: "small", onclick: () => { MW.index = Math.min(MW.index + 1, 1001); drawMweb(ch); } }, "New address"),
        MW.index !== 2 ? h("button", { class: "small", onclick: () => { MW.index = 2; drawMweb(ch); } }, "First address") : null)),
    h("p", {}, h("b", {}, "MWEB balance: "), coins(c.balance, ch.key)),
    h("p", { class: "wl-hint" }, scan),
    h("div", { class: "wl-rows" }, ...(unspent.length ? unspent.map(row) : [h("div", { class: "x-empty" }, s.done ? "No MWEB coins yet." : "None found so far.")])),
    ...(spent.length ? [h("details", {}, h("summary", {}, `Spent (${spent.length})`), h("div", { class: "wl-rows" }, ...spent.map(row)))] : []),
    h("p", { class: "wl-hint" }, "The same 12 words show these MWEB coins in Cake Wallet."),
    h("div", { class: "row" }, h("button", { class: "small", onclick: async (e) => {
      e.target.disabled = true;
      await api("mweb.rescan", { chain: ch.key }).catch(() => null);
      drawMweb(ch);
    } }, "Look through again")));
  if (!s.done) MW.timer = setTimeout(() => { if (picked().key === ch.key && W.tab === "mweb") drawMweb(ch); }, 5000);
}

mwRefreshOn();
document.querySelector('nav button[data-tab="wallet"]')?.addEventListener("click", () => mwRefreshOn());
