// Before Send: a look at who a payment goes to, shown in the review box above the Send button. Three things people
// lose coins to: an address that only looks like one they pay (its first and last characters copied), a first payment
// to somebody, and sending nearly everything. It warns and never refuses. Plain code: no AI model has a part in it.
//
// "Paid before" is read from the chains, not remembered: a transaction this wallet sent that is also in the receiver's
// history. A history can be long, and arcades that lend a chain answer with the newest part only, so when either was cut
// short it says "in the newest payments it could read" instead of "never".
const SC = { outs: new Map(), run: 0 };

// The part of an address every address of its kind shares ("D", "ltc1q"), left out of a comparison.
const scCore = (a) => String(a || "").replace(/^[a-z]{2,5}1[qp]/, "").replace(/^[A-Za-z1-9]/, (c, i, s) => (s === a ? "" : c));
// The known address `to` could be mistaken for: another one, with the same first and last characters.
function scLookAlike(to, known) {
  const t = scCore(to).toLowerCase();
  if (t.length < 20) return "";
  for (const k of known) {
    if (!k || k === to) continue;
    const c = scCore(k).toLowerCase();
    if (c.length < 20 || c === t) continue;
    let a = 0, b = 0;
    while (a < 12 && t[a] === c[a]) a++;
    while (b < 12 && t[t.length - 1 - b] === c[c.length - 1 - b]) b++;
    if (a >= 2 && b >= 2 && a + b >= 6) return k;
  }
  return "";
}

// What to say, from what could be read. mine, theirs: {txids, whole} (whole: the full history) or null when unread;
// paid: addresses paid lately; book: [{name, address}]; own: this wallet's addresses.
function scNotes({ to, amount = 0, fee = 0, balance = null, own = [], mine = null, theirs = null, paid = [], book = [] }) {
  const out = [], say = (level, text) => out.push({ level, text });
  if (own.includes(to)) say("grey", "This is an address of your own wallet: the coins stay yours, less the fee.");
  else {
    const who = book.find((b) => b.address === to);
    const like = scLookAlike(to, [...new Set([...paid, ...book.map((b) => b.address), ...own])]);
    if (like) {
      const b = book.find((x) => x.address === like);
      say("red", `Stop and compare: this address looks like ${b ? `${b.name}'s` : own.includes(like) ? "your own" : "one you paid before"}, but it is a different one. That one is ${like}. Scammers make addresses with the same first and last characters. Ask the person for their address again, and compare every character.`);
    }
    const before = paid.includes(to) || (!!mine && !!theirs && mine.txids.some((t) => theirs.txids.has(t)));
    if (before) say("ok", `You have paid this address before.${who ? ` It is ${who.name} in your address book.` : ""}`);
    else if (mine && theirs) {
      const sure = mine.whole || theirs.whole;
      say("caution", `${sure ? "This is your first payment to this address." : "This arcade finds no earlier payment of yours to this address in the newest ones it could read."}${who ? ` It is ${who.name} in your address book.` : ""} Check it with the person another way than the message it came in. For a large amount, send a little first.`);
    } else say("grey", `This arcade couldn't tell whether you have paid this address before.${who ? ` It is ${who.name} in your address book.` : ""} Check it with the person.`);
  }
  if (amount > 0 && balance > 0 && !own.includes(to)) {
    const left = balance - amount - fee;
    if (left < balance * 0.1) say("caution", left > 0 ? `This is nearly everything this wallet has here: {left} stays.` : "This is everything this wallet has here.");
  }
  return out;
}

// Reads what scNotes needs. Nothing here signs or sends anything.
async function scRead(ch, w, to) {
  const own = [...new Set([w.address, ...((w.own && w.kinds) || []).map((k) => k.address)].filter(Boolean))];
  const addr = (address) => api("explorer.address", { chain: ch.key, address, inscriptions: false, history_limit: 500 }).catch(() => null);
  const paid = new Set(), known = { own, paid, mine: null, theirs: null, book: [] };
  const sentRows = [];
  const mineP = Promise.all(own.map(addr)).then((all) => {
    if (all.some((v) => !v || !v.history)) return;
    for (const v of all) for (const r of v.history) if (r.sent > 0 && r.txid) sentRows.push(r);
    known.mine = { txids: sentRows.map((r) => r.txid), whole: all.every((v) => v.tx_count != null && v.history.length >= v.tx_count) };
  });
  const theirsP = own.includes(to) ? null : addr(to).then((v) => {
    if (v && v.history) known.theirs = { txids: new Set(v.history.map((r) => r.txid)), whole: v.tx_count != null && v.history.length >= v.tx_count };
  });
  const bookP = api("a.contacts").then((r) => {
    for (const c of r.contacts || []) for (const a of Object.values(c.addresses || {})) if (typeof a === "string") known.book.push({ name: c.name || "somebody", address: a });
  }).catch(() => {});
  // Who the newest payments went to, for the look-alikes (each transaction is read once).
  const outsP = mineP.then(async () => {
    const rows = sentRows.sort((a, b) => (b.height || 1e12) - (a.height || 1e12)).slice(0, 25);
    await Promise.all(rows.map(async (r) => {
      const k = ch.key + "|" + r.txid;
      if (!SC.outs.has(k)) {
        const t = await api("explorer.tx", { chain: ch.key, txid: r.txid }).catch(() => null);
        if (!t || !t.outputs) return;
        SC.outs.set(k, t.outputs.map((o) => o.address).filter(Boolean));
      }
      for (const a of SC.outs.get(k)) if (!own.includes(a)) paid.add(a);
    }));
  });
  await Promise.all([mineP, theirsP, bookP, outsP]);
  return { ...known, paid: [...paid] };
}

// Shows them in the review box for the payment just built. Send waits for the look, 5 seconds at most; one that takes
// longer still shows when it comes, while the same review is open.
async function beforeSend(ch, w, { to, amount, fee, balance }) {
  const run = ++SC.run, box = $("w-confirm-checks"), send = $("w-sendnow");
  box.replaceChildren(); box.hidden = true;
  if (!w || !/^[A-Za-z0-9]{20,100}$/.test(String(to || ""))) { send.disabled = false; return; }
  const show = (notes) => {
    if (run !== SC.run) return;
    box.hidden = !notes.length;
    box.replaceChildren(...notes.map((n) => h("p", { class: n.level === "ok" ? "s" : "caution" + (n.level === "caution" ? "" : " " + n.level), role: n.level === "ok" ? "note" : "alert" },
      n.text.replace("{left}", () => coins(balance - amount - fee, ch.key)))));
  };
  const base = { to, amount, fee, balance };
  send.disabled = true;
  box.hidden = false; box.replaceChildren(h("p", { class: "s" }, "Checking who this goes to…"));
  let done = false;
  const read = scRead(ch, w, to).then((k) => { done = true; show(scNotes({ ...base, ...k })); }, () => { done = true; show(scNotes(base)); });
  await Promise.race([read, new Promise((r) => setTimeout(r, 5000))]);
  if (run !== SC.run) return;
  if (!done) show(scNotes(base));
  send.disabled = false;
}
if (typeof module === "object" && module.exports) module.exports = { scCore, scLookAlike, scNotes };
