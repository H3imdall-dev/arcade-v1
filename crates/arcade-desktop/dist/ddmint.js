/* Wallet → DigiDollar (DigiByte and its test chain): mint DigiDollars by locking DGB in a vault, see your vaults, and
 * redeem one once it unlocks to take the DGB back (arcaded ddmint.rs: dd.stats, dd.mint, dd.vaults, dd.redeem). The
 * price and the system's health are read from DigiByte's own blocks; no DigiByte Core is needed. */
const DDM = { review: null, timer: null };

const ddmChain = (ch) => ch.key === "dgb" || ch.key === "dgbtest";

// DigiByte makes a block about every 15 seconds.
function ddmAbout(blocks) {
  const s = blocks * 15;
  if (s < 3600) return `about ${Math.max(1, Math.round(s / 60))} min`;
  if (s < 172800) return `about ${Math.round(s / 3600)} h`;
  return `about ${Math.round(s / 86400)} days`;
}

// Review → build without sending (send: false), show what it does, then do it for real.
function ddmForm(ch, title, hint, fields, build, done) {
  const note = h("p", { class: "msg" });
  const confirm = h("div", { class: "mw-confirm", hidden: true });
  const review = h("button", { class: "primary" }, build.label || "Review");
  review.onclick = async () => {
    note.textContent = ""; note.className = "msg";
    let req;
    try { req = build(); } catch (e) { note.textContent = e.message; note.className = "msg bad"; return; }
    review.disabled = true;
    try {
      const r = await api(req.cmd, { ...req.args, send: false });
      DDM.review = req;
      const go = h("button", { class: "primary" }, req.go || "Send");
      const cancel = h("button", {}, "Cancel");
      cancel.onclick = () => { DDM.review = null; confirm.hidden = true; };
      go.onclick = async () => {
        go.disabled = true;
        try {
          // What the Review showed is the most the Send may lock or burn (the price and health can move in between).
          const pin = req.cmd === "dd.mint" ? { max_collateral: r.collateral } : req.cmd === "dd.redeem" ? { max_burn: r.burn_cents } : {};
          const s = await api(req.cmd, { ...req.args, ...pin, send: true });
          DDM.review = null; confirm.hidden = true;
          for (const f of fields) for (const i of f.tagName === "INPUT" ? [f] : f.querySelectorAll("input")) i.value = "";
          note.textContent = `${done} ${s.txid}. It shows as waiting until a block carries it.`; note.className = "msg ok";
          W.ddAt = 0;
          setTimeout(() => drawDigiDollar(ch), 2000);
        } catch (e) { go.disabled = false; note.textContent = e.message; note.className = "msg bad"; }
      };
      confirm.replaceChildren(...req.describe(r).filter(Boolean), h("div", { class: "row" }, go, cancel));
      confirm.hidden = false;
    } catch (e) { note.textContent = e.message; note.className = "msg bad"; }
    review.disabled = false;
  };
  return h("div", { class: "mw-form" }, title ? h("h3", {}, title) : null, hint ? h("p", { class: "wl-hint" }, hint) : null, ...fields, h("div", { class: "row" }, review), confirm, note);
}

async function drawDigiDollar(ch) {
  clearTimeout(DDM.timer);
  const box = $("w-dd");
  if (!ddmChain(ch)) { box.replaceChildren(h("p", { class: "wl-hint" }, "DigiDollar is on DigiByte only.")); return; }
  const again = () => { DDM.timer = setTimeout(() => { if (picked().key === ch.key && W.tab === "digidollar") drawDigiDollar(ch); }, 30000); };
  // While a form is being filled in or reviewed, the page is left as it is.
  if (DDM.review || (box.contains(document.activeElement) && ["INPUT", "SELECT"].includes(document.activeElement.tagName))) { again(); return; }
  if (!box.firstChild) box.replaceChildren(h("p", { class: "wl-hint" }, "Reading DigiDollar from the chain…"));
  const [st, vs] = await Promise.all([
    api("dd.stats", { chain: ch.key }).catch((e) => ({ error: e.message })),
    api("dd.vaults", { chain: ch.key }).catch((e) => ({ error: e.message })),
  ]);
  if (picked().key !== ch.key || W.tab !== "digidollar") return;
  if (DDM.review) { again(); return; }
  if (st.error) { box.replaceChildren(h("p", { class: "msg bad" }, st.error)); again(); return; }

  // Now: price, health, whether minting is open.
  const p = st.price, hl = st.health || {};
  const lentNote = (x) => x.from && x.from.length > 1 ? x.from.map((f) => `${num(f.health)}% at block ${num(f.as_of)}`).join(" · ") : "";
  const healthText = hl.state === "lent" ? `${num(hl.health)}%${hl.health >= 30000 ? " (the most it counts)" : ""} backed · ${num(hl.vaults)} open vault${hl.vaults === 1 ? "" : "s"} · added up by ${hl.from.length === 1 ? "the arcade lending DigiByte" : `${hl.from.length} arcades lending DigiByte`}${hl.trust === "red" ? ": they disagree, so the lowest is used" : ""}`
    : hl.state === "read" ? `${num(hl.health)}%${hl.health >= 30000 ? " (the most it counts)" : ""} backed · ${num(hl.vaults)} open vault${hl.vaults === 1 ? "" : "s"}`
    : hl.state === "reading" ? (hl.as_of ? `${num(hl.health)}% at block ${num(hl.as_of)}; catching up with the newest blocks…`
      : `adding up every vault since DigiDollar began${/ of /.test(hl.progress || "") ? ` (${hl.progress} blocks)` : ""}…`)
    : (hl.why || "not read here");
  const now = h("div", { class: "wl-rows" },
    h("div", { class: "wl-row" }, h("span", { class: "ic" }, "$"), h("div", { class: "mid" }, h("div", {}, "Price"),
      h("div", { class: "s" }, p ? `signed by ${p.signers} of 35 oracles · in block ${num(p.height)}${p.may_change ? " · a newer price may come with the next block" : ""}${st.borrowed ? " · read from lenders' blocks, each checked against the headers this arcade follows" : ""}` : "no oracle price in the last 240 blocks")),
      h("span", { class: "amt" }, p ? `$${p.usd.toFixed(6)} a DGB` : "—")),
    h("div", { class: "wl-row" }, h("span", { class: "ic" }, "♥"), h("div", { class: "mid" }, h("div", {}, "System health"), h("div", { class: "s" }, healthText)),
      h("span", { class: "amt" }, hl.state === "lent" ? trustDot(hl.trust, lentNote(hl) || (hl.trust === "yellow" ? "One lender's figure" : ""), hl.from.length) : null,
        hl.state === "read" || hl.state === "lent" ? `${num(Math.min(hl.health, 30000))}%` : "—")),
    h("div", { class: "wl-row" }, h("span", { class: "ic " + (st.minting && st.minting.open ? "in" : "") }, st.minting && st.minting.open ? "✓" : "×"),
      h("div", { class: "mid" }, h("div", {}, st.minting && st.minting.open ? "Minting is open" : "Minting is closed"), h("div", { class: "s" }, (st.minting && st.minting.why) || `${st.bundles_last_240} of the last 240 blocks carried a price: a mint goes in one of those`))));

  // Your dollars.
  const dd = W.dd && !W.dd.error ? W.dd : null;
  const mine = h("div", { class: "wl-recv" }, h("span", { class: "lbl" }, "Your DigiDollars"),
    h("div", {}, h("b", {}, dd && !dd.unread ? usd(dd.cents) : "—"), dd ? h("span", { class: "wl-hint" }, ` · ${dd.address}`) : null));

  // Mint.
  const amt = h("input", { placeholder: "dollars, $100 to $100,000", inputmode: "decimal", autocomplete: "off" });
  const tiers = (st.tiers || []).filter((t) => ch.key === "dgbtest" || t.tier > 0);
  const tier = h("select", {}, tiers.map((t) => h("option", { value: t.tier }, `${t.name} · ${t.ratio}% collateral`)));
  if (tiers.some((t) => t.tier === 1)) tier.value = ch.key === "dgbtest" ? "0" : "1";
  const build = () => {
    const m = amt.value.trim().replace(/[$,]/g, "").match(/^(\d+)(?:\.(\d{1,2}))?$/);
    if (!m) throw new Error("Enter dollars, for example 100");
    const cents = Number(m[1]) * 100 + Number((m[2] || "").padEnd(2, "0"));
    if (cents < 10000 || cents > 10000000) throw new Error("A mint is $100 to $100,000.");
    return { cmd: "dd.mint", go: "Mint", args: { chain: ch.key, cents, tier: Number(tier.value) }, describe: (r) => [
      h("div", {}, `Mint ${usd(r.cents)} DigiDollar: lock ${coins(r.collateral, ch.key)} until block ${num(r.lock_height)} (${r.tier_name}, ${ddmAbout(r.lock_height - st.tip)})`),
      h("div", { class: "s" }, `the least it needs is ${coins(r.least_collateral, ch.key)} at $${(r.price_micro_usd / 1e6).toFixed(6)} a DGB; ${r.margin_pct}% more is locked in case the next block carries a new price · network fee ${coins(r.fee, ch.key)}`),
      h("div", { class: "s" }, `The dollars come to ${r.to}. The DGB stays locked until block ${num(r.lock_height)}; then Redeem burns ${usd(r.cents)} of DigiDollars and gives all of it back. If no block takes the mint by block ${num(r.valid_until)}, it lapses and nothing is spent.`),
      r.health_assumed ? h("div", { class: "s warn" }, "This arcade can't add up the system's health (DigiByte is borrowed here), so the collateral assumes 150% or more. If it is lower, the network turns the mint away and nothing is lost.") : null,
      r.health_from === "lent" ? h("div", { class: "s" + (r.health_trust === "green" ? "" : " warn") }, `The price is from lenders' blocks, checked against the headers this arcade follows; the health (${num(r.health)}%) is ${r.health_trust === "green" ? "what two lending arcades agree on" : r.health_trust === "red" ? "the lowest of lending arcades that disagree" : "one lending arcade's figure"}. If it is too high, the network turns the mint away; if too low, more DGB is locked, and all of it comes back at redeem.`) : null] };
  };
  const mintForm = ddmForm(ch, "Mint DigiDollars",
    "Lock DGB in a vault only your key opens, and get dollars for it. The longer the lock, the less DGB each dollar needs.",
    [amt, tier], build, "Minted:");

  // Vaults.
  const list = vs.error ? [] : vs.vaults || [];
  const rows = list.map((v) => {
    const when = v.open === false ? "redeemed" : v.unlocked ? "unlocked: you can redeem it" : `unlocks at block ${num(v.lock_height)}, ${ddmAbout(v.blocks_left)}`;
    let action = null;
    if (v.open !== false && v.unlocked) {
      action = ddmForm(ch, null, null, [], Object.assign(() => ({ cmd: "dd.redeem", go: "Redeem", args: { chain: ch.key, vault: v.id }, describe: (r) => [
        h("div", {}, `Redeem: burn ${usd(r.burn_cents)} DigiDollar and take back ${coins(r.collateral, ch.key)}`),
        h("div", { class: "s" }, `network fee ${coins(r.fee, ch.key)} from your DGB${r.dollars_back ? ` · ${usd(r.dollars_back)} DigiDollar back to you` : ""}${r.burn_cents > r.minted_cents ? " · the system is under 100% backed, so a redeem burns more than was minted" : ""}`),
        r.health_assumed ? h("div", { class: "s warn" }, "The system's health isn't read here; this assumes 100% or more. If it is lower, the network turns the redeem away and nothing is lost.") : null] }), { label: "Redeem" }), "Redeemed:");
    }
    return h("div", { class: "wl-row" + (v.open === false ? " dim" : "") },
      h("span", { class: "ic" }, v.open === false ? "✓" : v.unlocked ? "🔓" : "🔒"),
      h("div", { class: "mid" }, h("div", {}, `${usd(v.cents)} · ${coins(v.collateral, ch.key)} locked · ${v.tier_name || "tier " + v.tier}`),
        h("div", { class: "s" }, `${when} · ${v.txid}`), action),
    );
  });
  const vaults = h("div", {}, h("h3", {}, "Your vaults"),
    vs.error ? h("p", { class: "msg bad" }, vs.error) : rows.length ? h("div", { class: "wl-rows" }, rows) : h("p", { class: "wl-hint" }, "No vaults yet. A mint makes one."));

  box.replaceChildren(
    h("p", { class: "wl-hint" }, "DigiDollar is DigiByte's own dollar. Lock DGB in a vault to mint dollars; when the lock ends, burn the dollars to take every DGB back. Read from DigiByte's blocks on this arcade."),
    now, mine, mintForm, vaults);
  again();
}
