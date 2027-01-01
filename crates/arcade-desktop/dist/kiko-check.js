// A second look at an answer a model wrote, before the person sees it. Models go wrong in a few ways we know from tests, and
// some of those a program can see by itself:
//  - `again`: something in the answer can't be right (a command or a setting that doesn't exist, words about something
//    else). Kiko asks the model once more and names it; if it's still there, the answer says that it may be wrong.
//  - `notes`: the answer touches something that costs coins or opens the wallet, and leaves out the fact that matters. That
//    fact is added, as written here. A note is only ever added: it never takes the place of an answer.
// Nothing is asked of a model here and nothing leaves this computer. It finds some mistakes, not all: of 200 marked answers
// (2026-12-30: 101 good, 56 half right, 43 wrong) it asked again for 7, none of them good, and added a note to 20, of
// which 4 were good already; the six risky ones, which the notes were written from, all got theirs.
(() => {
  "use strict";
  const NO = /\b(?:not|no|never|none|isn['’]?t|doesn['’]?t|don['’]?t|can['’]?t|cannot|won['’]?t|without|instead of|nicht|kein\w*|n[aã]o|pas|nunca)\b/i;
  const sentences = (t) => String(t || "").split(/\n|(?<=[.!?])\s+/);

  // Names with a dot that aren't commands: files, sites, and what a page's own script calls (arcade.*).
  const FILE = /^(?:png|jpe?g|gif|webp|svg|html?|css|js|mjs|json|md|txt|py|rs|sh|toml|wasm|pdf|zip|mp[34]|sock|cookie|arcade|doge|pepe?|dgb|ltc|btc|com|org|net|io|app|dev)$/;
  /** Commands the answer tells the person to use that this arcade doesn't have. */
  function noCommand(q, a, names) {
    if (!names || names.size < 50) return [];
    const areas = new Set([...names].filter((n) => n.includes(".")).map((n) => n.split(".")[0])), out = new Set();
    for (const s of sentences(a)) {
      if (NO.test(s)) continue; // ("there is no wallet.sweep": that says it)
      for (const m of s.matchAll(/(?<![\w/.@$-])([a-z][a-z0-9]*)\.([a-z][a-z0-9_]+)\b(?![/\w(]|\.\w)/g))
        if (m[1] !== "arcade" && areas.has(m[1]) && !names.has(m[0]) && !FILE.test(m[2]) && !q.includes(m[0])) out.add(m[0]);
    }
    return [...out];
  }

  const LITTLE = new Set("the and for you your are was not can will with that this what how why when where which who from have has had but then there would should could get got one just any all its it's into out about does did done don doesn isn there's still only also than them they she him her his our use using want need like know tell make".split(" "));
  const keys = (s) => new Set((String(s || "").toLowerCase().match(/[a-z][a-z0-9_]{2,}/g) || []).filter((w) => !LITTLE.has(w)).map((w) => (w.length > 4 ? w.replace(/(?:ing|ed|es|s)$/, "") : w)));
  /** Whether a longer English question got words that share next to nothing with it. */
  function offTopic(q, a) {
    if ((String(q).match(/\b(?:the|is|my|how|what|can|do|does|it|to|i)\b/gi) || []).length < 3 || !/\b(?:the|is|you|to)\b/i.test(a)) return false;
    const k = keys(q), in_ = keys(a);
    return k.size > 5 && [...k].filter((w) => in_.has(w)).length / k.size < 0.12;
  }

  // [the talk is about it, the answer says it already, what is added, what the question must hold too, "a": only the answer
  // is looked at for the first]. Each fact is checked in the code named beside it.
  const NOTES = [
    // (receipts.rs KEEP)
    [/\bclient_ref|idempot/i, /\b5[,. ]?000\b/, "Only the last 5,000 receipts are kept, and an older client_ref is forgotten with its receipt: sending it again pays again. Check old payments against your own records before you run a list twice.",
      /\b(?:re-?run\w*|run\w* (?:it |them |the \w+ )?(?:again|twice)|replay\w*|(?:last|whole|old|older) (?:\w+ )?(?:quarter|month|year|file|list|batch|orders?|invoices?|payouts?)|forever|how long|expires?)\b/i],
    // (commands.rs Perm::Wallet; tip_limit counts payments to an address only)
    [/\b(?:api )?key\b[^]*\bwallet\b|\bwallet\b[^]*\b(?:api )?key\b/i, /\bfees?\b/i, "A key with the wallet permission can still cost you coins: what it writes (inscribing, publishing, claiming names) pays fees, and the tip limit doesn't hold those back. Give a key only the permissions it needs.",
      /\b(?:perm\w*|agent|bot|key)\b[^]*\b(?:spend|spent|pay|cost|harm|safe|steal)/i],
    // (commands.rs Perm::Local, apikeys.rs: 403 for every key)
    [/\b(?:wallet\.(?:send|split)|token\.send|token20\.send|ord\.(?:send|inscribe)|dunes\.send|swap\.take)\b/i, /\bno (?:\w+ )?keys?\b|\bkeys? (?:can['’]?t|cannot|can never) (?:call|use|run|send|reach)|\bonly\b[^.!?\n]{0,60}\b(?:socket|cookie|this computer)\b/i, "No API key can call the commands that send coins, tokens or inscriptions (wallet.send, token.send, token20.send, ord.send, ord.inscribe, dunes.send, swap.take), whatever its permissions: they answer 403. Call them on the arcade's own computer, over its socket or the cookie RPC.",
      /\b(?:api|keys?|permissions?|perms|bearer)\b/i],
    // (rpc.rs: the cookie is no less than the computer itself)
    [/\.cookie\b|\bcookie[_ ]?(?:path|file)\b/i, /\b(?:every|all|any) (?:\w+ )?commands?\b|\b(?:12|twelve) (?:\w+ )?words\b|\beverything\b/i, "The .cookie file lets a program run every command of this arcade, sending coins and showing the 12 words too, and there is no read-only one. Give a program that isn't yours a key with only the permissions it needs.",
      /\b(?:bot|plugin|tool|dashboard|script|program|server|app|site|share|give|safe|ok|read)\b/i],
    // (multisig.address is a vault's; the wallet has no such command)
    [/\bgetnewaddress\b|\b(?:fresh|new|own|separate|unique|different) (?:\w+ )?address(?:es)?\b[^]{0,60}\b(?:order|customer|user|invoice|payment|sale)/i, /\bno (?:command|way|call)\b[^.!?\n]{0,60}\b(?:per|each|every|new|fresh|own)\b/i, "The wallet has no command that gives a new address for each order (multisig.address is only for a shared vault). Tell payments apart by their transaction id, or by a slightly different amount for each order."],
    // (id.link_answer)
    [/\barcadelink\b|\bdevice link\b|\blink (?:a|this|my|your|the)?\s?(?:new )?(?:device|browser)\b/i, /\b(?:12|twelve|recovery|secret) (?:\w+ )?words\b/i, "A code that begins with arcadelink:// is more than a sign-in: approving it sends this account's 12 words to that browser, and whoever runs it can take everything. Approve one only for a browser you opened yourself."],
    // (sitesvc.rs coins: held_back)
    [/\bheld_back\b|\b(?:held|kept) back\b|\bunfreez\w*\b|\bfrozen[= ]+false\b/i, /\b(?:may|might|could|can) (?:\w+ ){0,2}(?:carry|hold|have|be|contain) (?:\w+ ){0,2}inscription|\bcarr(?:y|ies|ying) (?:\w+ ){0,2}inscription|gives? (?:\w+ ){0,3}inscription away/i, "A coin kept back may carry an inscription, and spending the coin gives the inscription away. Leave it out of payments unless you have checked it."],
    [/\blistunspent\b/i, /\binscription/i, "listunspent also shows coins that carry an inscription, and spending one gives it away. Take the coins to spend from tx.coins, which keeps those apart.", null, "a"],
    // (namesites.rs type_of: anything not on its list)
    [/\bwasm\b/i, /octet-stream|arrayBuffer/i, "A website on a name sends every .wasm file as application/octet-stream, whatever type it was inscribed with, so inscribing it again costs fees and changes nothing. Load it with fetch, arrayBuffer and WebAssembly.instantiate.",
      /\bmime|content.?type|instantiateStreaming|octet/i],
  ];
  /** Facts that belong to the answer and aren't in it. */
  function notes(q, a) {
    const talk = `${q}\n${a}`;
    return NOTES.filter(([on, said, , also, where]) => on.test(where ? a : talk) && (!also || also.test(q)) && !said.test(a)).map((n) => n[2]).slice(0, 2);
  }

  /** `q` the person's words, `a` the answer, `names` every command there is; `tech`: a question about code. (Only there is
   *  an answer's topic judged: somebody's story shares few words with a good answer to it.) */
  function look(q, a, names, tech) {
    const again = [], none = noCommand(String(q), String(a), names);
    if (none.length) again.push({ kind: "command", tell: `There is no command ${none.join(" and no command ")} here.`, say: `I named ${none.join(" and ")}, and this arcade has no such command` });
    if (tech && offTopic(q, a)) again.push({ kind: "topic", tell: "Your answer speaks of something else than what was asked.", say: "this may not be what you asked" });
    return { again, notes: notes(String(q), String(a)) };
  }
  window.KikoCheck = { look, noCommand, offTopic, notes };
})();
