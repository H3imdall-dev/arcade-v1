// Kiko's website maker: a small site for a chain, laid out here from what the person typed, and handed to the browser's own
// Inscribe page (web3/makers.js), which checks the name, shows the cost and asks for the signature. Nothing is signed,
// paid or sent from this file.
//
// A model only drafts words, as JSON, and only from the person's notes. The page itself is always made by `html()` below, so
// every site keeps the rules of a page on chain: nothing loaded from the web, no script, styles as files of their own, a
// title, a description and a license, readable colours in light and dark. The two stylesheets are the same bytes for
// every site: once one is on a chain, the next site there reuses it. Several pictures become one sheet, each shown by where
// it sits in it (the matrix way): one inscription instead of many. Drawing them again also leaves out where a photo was taken.
'use strict';
const KikoSite = (() => {
  // [its name, what is asked about it, the headings of its parts, an example title]
  const KINDS = {
    business: ['A small business', 'What do you do, what does it cost, where and when? One thing a line.', 'What we offer, Prices, Where and when', 'Happy Paws Dog Walking'],
    me: ['Me', 'Who are you, and what do you do or make?', 'About me, What I do, Find me', 'Kale draws frogs'],
    project: ['A project', 'What is it, who is it for, and how can people join?', 'What it is, How it works, Join in', 'Pond Frogs'],
    shop: ['A shop', 'What do you offer, and how does someone order?', 'What we offer, How to order, Find us', 'The Frog Shop'],
    art: ['Art', 'What is the work, and who made it?', 'The work, How it is made, The artist', 'Night Pond'],
    event: ['An event', 'What happens, when, where, and how do people come?', 'What happens, When and where, How to come', 'Summer Field Day'],
  };
  const THEMES = { green: 'Green', gold: 'Gold', berry: 'Berry', sea: 'Sea', plum: 'Plum' };
  const LICENSES = { 'All rights reserved': 'All rights reserved', 'CC BY 4.0': 'Free to reuse with credit (CC BY 4.0)', 'CC0 1.0': 'Free to reuse (CC0)' };
  const ENDING = { pep: 'pepe', peptest: 'pepe', dogetest: 'doge', dgbtest: 'dgb', ltctest: 'ltc', btctest: 'btc', wjk: 'wojak', shic: 'shib' };
  const PICS = 12, CELLS = 480;
  const ending = (c) => ENDING[c] || c;
  /** The chains whose names and sites arcades keep: to practise on first, then for real. */
  const chains = (test) => CHAINS.filter((c) => !!c.test === test && !/^arc/.test(c.key) && / names /.test(` ${c.ix || ''} `));
  const slug = (t) => String(t || '').normalize('NFKD').toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 30).replace(/-+$/, '');
  const nameOk = (n) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(n);
  const sizeOf = (n) => (n < 1000 ? `${n} bytes` : `${(n / 1000).toFixed(1)} kB`);

  const fresh = (tag) => ({ step: 1, kind: 'project', title: '', notes: '', line: '', parts: [], links: '', pics: [], theme: 'sea', license: 'All rights reserved', chain: 'dgbtest', name: '', named: false, tag: slug(tag), state: '', wrote: false });
  /** The name it proposes until the person types their own. */
  const propose = (d) => { if (!d.named) d.name = `${slug(d.title) || d.tag || 'mysite'}.${ending(d.chain)}`; };

  /** "Label https://…" or an address alone, one a line: [label, address] and the lines that aren't one. "shop.example/x" is
   * taken as https://shop.example/x. */
  function links(text) {
    const good = [], bad = [];
    for (const l of String(text || '').split('\n').map((x) => x.trim()).filter(Boolean)) {
      const m = l.match(/^(.*?)\s*(https:\/\/[^\s"'<>\\]+)$/i) || (/:\/\/|@/.test(l) ? null : (l.match(/^(?:(.*?)\s+)?((?:[a-z0-9-]+\.)+[a-z]{2,}(?:\/[^\s"'<>\\]*)?)$/i) || []).map((x, i) => (i === 2 ? 'https://' + x : x || '')));
      let u = null;
      try { u = m && m[2] && new URL(m[2]); } catch (_) { /* not one */ }
      if (u && u.hostname.includes('.') && !u.username) good.push([m[1].replace(/[:\s-]+$/, '') || u.hostname.replace(/^www\./, ''), u.href]); else bad.push(l);
    }
    return { good: good.slice(0, 12), bad };
  }

  const para = (t) => String(t).split(/\n+/).map((x) => x.trim()).filter(Boolean).map((x) => `<p>${esc(x)}</p>`).join('\n  ');
  /** The page's inside. `src` is the pictures' address: their file on the chain, or what is shown before that. */
  function inside(d, src) {
    const n = d.pics.length, cap = (p, i) => esc(p.cap || `${d.title}, picture ${i + 1}`), s = d.sheet;
    const pics = !n || !s ? '' : n === 1 ? `<div class="part"><img class="one" src="${src}" width="${s.w}" height="${s.h}" alt="${cap(d.pics[0], 0)}"></div>`
      : `<div class="pics">${d.pics.map((p, i) => `<figure><svg viewBox="${(i % s.cols) * s.cell} ${Math.floor(i / s.cols) * s.cell} ${s.cell} ${s.cell}" role="img" aria-label="${cap(p, i)}"><image href="${src}" width="${s.w}" height="${s.h}"/></svg>${p.cap ? `<figcaption>${esc(p.cap)}</figcaption>` : ''}</figure>`).join('')}</div>`;
    const go = links(d.links).good;
    return `<main class="wrap">
  <div class="hero"><h1>${esc(d.title)}</h1>${d.line ? `<p>${esc(d.line)}</p>` : ''}</div>
  ${[pics, ...d.parts.filter((p) => p.text.trim()).map((p) => `<section class="part">${p.title.trim() ? `<h2>${esc(p.title.trim())}</h2>` : ''}\n  ${para(p.text)}</section>`),
    go.length ? `<nav class="go" aria-label="Links">${go.map(([a, u]) => `<a class="btn ghost" href="${esc(u)}" rel="noopener">${esc(a)}</a>`).join('')}</nav>` : ''].filter(Boolean).join('\n  ')}
  <p class="foot">${esc(d.title)} · ${esc(d.license)}</p>
</main>`;
  }
  const lang = () => (/^[a-z]{2,3}(-[A-Za-z0-9]+)*$/.test(navigator.language || '') ? navigator.language : 'en');
  const html = (d) => `<!doctype html>
<html lang="${lang()}" class="t-${d.theme}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>${esc(d.title)}</title>
<meta name="description" content="${esc((d.line || d.title).slice(0, 200))}">
<meta name="license" content="${esc(d.license)}">
<link rel="stylesheet" href="base.css">
<link rel="stylesheet" href="kiko-page.css">
</head>
<body>
${inside(d, 'pictures.webp')}
</body>
</html>
`;

  let sheets = null;
  /** The two shared stylesheets, byte for byte as they are inscribed. */
  const css = async () => sheets || (sheets = await Promise.all(['kiko-base.css', 'kiko-page.css'].map((f) => fetch(f).then((r) => { if (!r.ok) throw new Error('the page styles didn\'t load'); return r.text(); }))));
  const bytes = (t) => new TextEncoder().encode(t);
  async function files(d) {
    const [base, page] = await css();
    return [{ name: 'index.html', bytes: bytes(html(d)) }, { name: 'base.css', bytes: bytes(base), shared: true }, { name: 'kiko-page.css', bytes: bytes(page), shared: true }]
      .concat(d.pics.length && d.sheet ? [{ name: 'pictures.webp', bytes: d.sheet.bytes }] : []);
  }

  /** The pictures as one WebP: one kept whole, several cut square into cells of one sheet. */
  // (One at a time: two choices in a row would leave a sheet that isn't the list's.)
  let turnOf = Promise.resolve();
  const sheet = (d) => (turnOf = turnOf.catch(() => {}).then(() => sheetNow(d)));
  async function sheetNow(d) {
    const n = d.pics.length;
    if (!n) { if (d.sheet) URL.revokeObjectURL(d.sheet.url); d.sheet = null; return; }
    const c = document.createElement('canvas'), g = c.getContext('2d');
    let made;
    if (n === 1) {
      const p = d.pics[0].bmp, k = Math.min(1, 1000 / Math.max(p.width, p.height));
      c.width = Math.max(1, Math.round(p.width * k)); c.height = Math.max(1, Math.round(p.height * k));
      g.drawImage(p, 0, 0, c.width, c.height);
      made = { w: c.width, h: c.height };
    } else {
      const cols = Math.min(4, Math.ceil(Math.sqrt(n))), cell = n > 6 ? 320 : CELLS;
      c.width = cols * cell; c.height = Math.ceil(n / cols) * cell;
      d.pics.forEach(({ bmp }, i) => { const m = Math.min(bmp.width, bmp.height); g.drawImage(bmp, (bmp.width - m) / 2, (bmp.height - m) / 2, m, m, (i % cols) * cell, Math.floor(i / cols) * cell, cell, cell); });
      made = { w: c.width, h: c.height, cols, cell };
    }
    let blob = null;
    // (Small first: a phone screen shows no difference, and every byte is paid for.)
    for (const q of [0.8, 0.65, 0.5, 0.35]) { blob = await new Promise((ok) => c.toBlob(ok, 'image/webp', q)); if (blob && blob.size <= 150000) break; }
    if (!blob || blob.type !== 'image/webp') throw new Error('this phone couldn\'t make the picture sheet');
    if (d.sheet) URL.revokeObjectURL(d.sheet.url);
    d.sheet = Object.assign(made, { bytes: new Uint8Array(await blob.arrayBuffer()), url: URL.createObjectURL(blob) });
  }
  async function addPics(d, list) {
    let left = 0;
    for (const f of list) {
      if (d.pics.length >= PICS) { left++; continue; }
      try { d.pics.push({ bmp: await createImageBitmap(f), cap: '' }); } catch (_) { left++; }
    }
    await sheet(d);
    return left;
  }

  // ---- what is checked before it goes on a chain (arcade-site-kit's rules)
  const SECRET = /-----BEGIN [A-Z ]*PRIVATE KEY-----|\b(?:[a-zA-Z]prv|[a-zA-Z]{2}pv)[1-9A-HJ-NP-Za-km-z]{100,}|(?<![1-9A-HJ-NP-Za-km-z])(?=[a-z1-9]*[A-Z])[1-9A-HJ-NP-Za-km-z]{50,52}(?![1-9A-HJ-NP-Za-km-z])/;
  const EMAIL = /\b[\w.+-]+@[\w-]+\.[a-z]{2,}\b/i, PHONE = { test: (t) => (t.replace(/\b\d{4}-\d\d-\d\d\b|\b\d{1,2}[./-]\d{1,2}[./-](?:\d{4}|\d\d)\b|\b\d{4}\s?[-–]\s?\d{4}\b|https?:\/\/\S+/g, ' ').match(/(?<![\w.,])[+(]{0,2}\d(?:[\s()./-]{0,3}\d){7,14}(?![\w]|[.,]\d)/g) || []).length > 0 };
  /** [['bad' | 'look' | 'ok', text]]: a 'bad' one stops it. `secret` says whether text holds wallet words. */
  function checks(d, made, secret) {
    const out = [], said = [d.title, d.line, ...d.parts.flatMap((p) => [p.title, p.text]), ...d.pics.map((p) => p.cap), d.links].join('\n');
    if (!d.title.trim()) out.push(['bad', 'It needs a title.']);
    if (!nameOk(d.name)) out.push(['bad', 'The name needs one dot, and only letters, digits and inner hyphens, such as frog.doge.']);
    if (secret(said) || SECRET.test(said)) out.push(['bad', 'It holds what looks like wallet words or a private key. Take it out: everyone could read it.']);
    if (ASKS.test(said)) out.push(['bad', 'It asks visitors for wallet words, a key or a password. Nobody honest needs those: take it out.']);
    if (PROMISE.test(said)) out.push(['look', 'It promises profit. Nobody can promise that, and the page can never be taken down.']);
    if (!d.parts.some((p) => p.text.trim()) && !d.pics.length && !links(d.links).good.length) out.push(['bad', 'The page is empty: add some words, a picture or a link.']);
    for (const l of links(d.links).bad.slice(0, 3)) out.push(['bad', `This link needs a full address starting with https://: ${l.slice(0, 60)}`]);
    if (EMAIL.test(said) || PHONE.test(said)) out.push(['look', 'It holds an email address or a phone number, and it can never be taken down. Fine for a business number you will keep, not for your private one.']);
    if (links(d.links).good.length) out.push(['look', 'Its links leave the chain, so they can stop working one day.']);
    const own = made.filter((f) => !f.shared), n = own.reduce((a, f) => a + f.bytes.length, 0);
    if (d.taken) out.push(['look', `${d.name} is taken. It works only if your own wallet holds it.`]);
    const both = (made || []).filter((f) => f.shared).reduce((x, f) => x + f.bytes.length, 0);
    out.push(['ok', `Small: your page is ${sizeOf(n)}${d.pics.length > 1 ? `, with all ${d.pics.length} pictures in one file` : ''}.${both ? ` Its style files (${sizeOf(both)}) are added only where the chain doesn't have them yet.` : ''}`]);
    out.push(['ok', 'It needs nothing from the web, so it keeps working.']);
    return out;
  }

  // ---- words from a model
  const ask = (d) => [
    { role: 'system', content: `You write the words of a small website. Use only the facts in the person's notes: never invent a name, date, place, price, number, contact or claim, and never promise profit. Write plainly, in the language of the notes. Answer with JSON only: {"line": "one sentence saying what this is, at most 110 characters", "parts": [{"title": "at most 4 words", "text": "one to three short sentences"}]}. Use 1 to 3 parts, such as: ${KINDS[d.kind][2]}. Put prices and opening hours one a line. Leave out a part the notes say nothing about. No links, no markdown.` },
    { role: 'user', content: `Title: ${d.title.slice(0, 80)}\nNotes: ${d.notes.slice(0, 2400)}\n\nWrite it in the language these notes are in.` },
  ];
  /** What it wrote, or null when it isn't what was asked for. */
  /** An address, @name, site, email or number the person didn't give: a sentence with one is left out of a page that stays for good. */
  /** A page asking its visitors for their wallet words, a key or a password. "Never share your words" is fine: a no
   * straight before the asking word; "Don't wait: enter your words" is not. */
  const THING = "(?:(?:your|wallet|tu|su|deine?n?|ta|votre) (?:seeds?|semilla)|seed[ -](?:words?|phrase)|(?:12|24|twelve|secret|recovery|wallet)[ -](?:words?|phrase)|recovery|private keys?|passwords?|(?:12|24|doce|zwölf|douze|dodici|doze)\\s+(?:palabras|w[öo]e?rter|mots|parole|palavras)|frase (?:semilla|secreta|de recuperaci[oó]n)|clave privada|contraseña|passwort|privaten? schl[üu]e?ssel|mot de passe|cl[ée] priv[ée]e|chiave privata|senha)(?![\\p{L}])";
  const ASK = "(?:enter|type|send|give|provid\\p{L}*|submit\\p{L}*|share|paste|need\\p{L}*|requir\\p{L}*|confirm|verify|import|dm|escrib\\p{L}*|introdu\\p{L}*|env[ií]\\p{L}*|ingres\\p{L}*|comparte|gib|gebt|eingeben|sende\\p{L}*|schick\\p{L}*|entre[zr]?|saisi\\p{L}*|envoy\\p{L}*|donne\\p{L}*|inseri\\p{L}*|invi\\p{L}*|digite)";
  const ASKS = new RegExp(`(?<![\\p{L}])(?<!(?:never|not|don['’]?t|nobody(?: will)?|without|no|nunca|nie|nicht|jamais|mai|n[ãa]o|won['’]?t)(?: (?:ever|to|please|will|should))? )${ASK}(?![\\p{L}])[^.!?\\n]{0,50}(?<![\\p{L}\\d])${THING}|(?<![\\p{L}\\d])${THING}[^.!?\\n]{0,25}(?<![\\p{L}])(?:needed|required|necessary|eingeben)(?![\\p{L}])`, 'iu');
  /** Profit nobody can promise. */
  const PROMISE = /\b\d{2,}\s?x\b(?! ?\d)|guaranteed?\b[^.!?\n]{0,20}\b(?:returns?|profits?|gains?|income)|\bdouble your\b|\brisk[- ]free\b/i;
  const added = (s, given) => (s.match(/@[\w-]+|[\w-]+(?:\.[\w-]+)*\.[a-z]{2,}(?![\w])|[A-Za-z0-9]{25,}|\d+(?:[.,:]\d+)*/gi) || []).some((x) => !given.includes(x.toLowerCase()));
  function read(text, given = '') {
    given = given.toLowerCase();
    const m = String(text || '').match(/\{[\s\S]*\}/);
    let v;
    try { v = JSON.parse(m[0]); } catch (_) { return null; }
    const t = (x, n) => (typeof x === 'string' ? x.replace(/\*\*|`|https?:\/\/\S+/g, '').split('\n').map((l) => l.split(/(?<=[.!?])\s+/).filter((x) => x.trim() && !added(x, given) && !ASKS.test(x) && !PROMISE.test(x)).join(' ').replace(/[ \t]+/g, ' ').trim()).filter(Boolean).join('\n').slice(0, n) : '');
    const parts = (Array.isArray(v.parts) ? v.parts : []).slice(0, 4).map((p) => ({ title: t(p && p.title, 60).replace(/\n/g, ' '), text: t(p && p.text, 1200) })).filter((p) => p.text);
    return parts.length ? { line: t(v.line, 160).replace(/\n/g, ' '), parts } : null;
  }
  /** The facts of the notes a draft left out, in the person's own words: whatever holds a number, a day, an @name or a site. */
  const FACT = /@[\w-]+|(?:[\w-]+\.)+[a-z]{2,}\b|\d+(?:[.,:]\d+)*|\b(?:mon|tues?|wed(?:nes)?|thu(?:rs)?|fri|satur|sun)(?:day)?s?\b|\b(?:montag|dienstag|mittwoch|donnerstag|freitag|samstag|sonntag|lunes|martes|mi[ée]rcoles|jueves|viernes|s[áa]bado|domingo|lundi|mardi|mercredi|jeudi|vendredi|samedi|dimanche)s?/gi;
  const flat = (t) => String(t).toLowerCase().normalize('NFKD').replace(/\p{M}/gu, '');
  function lost(d) {
    const page = flat([d.title, d.line, ...d.parts.flatMap((p) => [p.title, p.text])].join('\n'));
    const has = (f) => { f = flat(f); return /^\d/.test(f) ? new RegExp(`(?<![\\d.,])${f.replace(/[.]/g, '\\.')}(?![\\d]|[.,]\\d)`).test(page) : page.includes(f.replace(/s$/, '')); };
    return d.notes.split(/[\n;]+|,(?!\d)|(?<=[.!?])\s+/).map((x) => x.trim()).filter((x) => x && (x.match(FACT) || []).some((f) => !has(f)));
  }
  /** Without a model: the person's own words, as they are. */
  const own = (d) => { d.line = ''; d.parts = d.notes.trim() ? [{ title: '', text: d.notes.trim() }] : []; };

  // ---- the card in the chat
  const opts = (o, v) => Object.entries(o).map(([k, n]) => `<option value="${esc(k)}"${k === v ? ' selected' : ''}>${esc(n)}</option>`).join('');
  const field = (l, h) => `<label class="kiko-f"><span>${l}</span>${h}</label>`;
  const text = (k, v, max, more = '') => `<input class="field" id="ks_${k}" data-ks="${k}" value="${esc(v)}" maxlength="${max}" ${more}>`;
  const area = (k, v, rows, max, more = '') => `<textarea class="field" id="ks_${k}" data-ks="${k}" rows="${rows}" maxlength="${max}" ${more}>${esc(v)}</textarea>`;
  const act = (k, t, c = '') => `<button class="btn ${c}" data-kact="${k}">${t}</button>`;
  /** The draft before this one, kept when a new one is started. */
  const kept = () => { const v = S.settings.kikoOld; return v && typeof v.title === 'string' ? v : null; };
  const old = () => (kept() ? `<button class="kiko-text" data-kact="old">Go back to “${esc(kept().title || 'your other draft')}”</button>` : '');
  const thumb = (d, i) => { const s = d.sheet; return !s ? '' : `<svg class="kiko-thumb" viewBox="${s.cols ? `${(i % s.cols) * s.cell} ${Math.floor(i / s.cols) * s.cell} ${s.cell} ${s.cell}` : `0 0 ${s.w} ${s.h}`}" aria-hidden="true"><image href="${s.url}" width="${s.w}" height="${s.h}"/></svg>`; };
  function card(d) {
    if (d.step === 1) return `<div class="kiko-card"><b>Your website</b>${old()}
      ${field('What is it for?', `<select class="field" id="ks_kind" data-ks="kind">${opts(Object.fromEntries(Object.entries(KINDS).map(([k, v]) => [k, v[0]])), d.kind)}</select>`)}
      ${field('Title', text('title', d.title, 60, `placeholder="Such as ${esc(KINDS[d.kind][3])}" autocomplete="off"`))}
      ${field(esc(KINDS[d.kind][1]), area('notes', d.notes, 4, 2400, 'placeholder="A few rough lines are enough."'))}
      ${d.msg ? `<div class="kiko-bad">${esc(d.msg)}</div>` : ''}
      ${d.busy ? `<div class="kiko-row"><span class="kiko-busy">Writing your page…</span>${act('stop', 'Stop', 'grey')}</div>` : `${act('draft', 'Make my draft', 'full')}<button class="kiko-text" data-kact="mine">Use my words as they are</button>`}</div>`;
    const list = (t) => chains(t).map((c) => `<option value="${c.key}"${c.key === d.chain ? ' selected' : ''}>${esc(c.name)}</option>`).join('');
    const test = (CHAINS.find((c) => c.key === d.chain) || {}).test;
    return `<div class="kiko-card"><b>Your draft</b><div class="kiko-view${d.all ? ' all' : ''}" aria-label="How the page looks"></div><button class="kiko-text" data-kact="all">${d.all ? 'Show less of it' : 'Show the whole page'}</button>
      ${field('Colour', `<select class="field" id="ks_theme" data-ks="theme">${opts(THEMES, d.theme)}</select>`)}
      ${d.wrote ? '<div class="muted">An AI wrote these words from your notes. Read them: once on the chain they stay for good.</div>' : ''}
      <details class="kiko-edit"${d.open ? ' open' : ''}><summary>Change the page</summary>
        ${field('Title', text('title', d.title, 60))}${field('One line about it', text('line', d.line, 160))}
        ${d.parts.map((p, i) => `${field(`Part ${i + 1}`, text(`pt${i}`, p.title, 60, 'aria-label="Its heading"'))}${area(`px${i}`, p.text, 3, 1200, `aria-label="The words of part ${i + 1}"`)}<button class="kiko-text" data-kact="nopart" data-n="${i}">Remove part ${i + 1}</button>`).join('')}
        ${d.parts.length < 6 ? '<button class="kiko-text" data-kact="part">Add a part</button>' : ''}
        ${field('Links, one a line', area('links', d.links, 2, 2000, 'placeholder="My shop example.com" autocapitalize="off"'))}
        ${field('What others may do with it', `<select class="field" id="ks_license" data-ks="license">${opts(LICENSES, d.license)}</select>`)}</details>
      <div class="kiko-pics">${d.pics.map((p, i) => `<div>${thumb(d, i)}${text(`pc${i}`, p.cap, 80, `placeholder="Words under it" aria-label="Words under picture ${i + 1}"`)}<button class="btn grey" data-kact="nopic" data-n="${i}" aria-label="Remove picture ${i + 1}">✕</button></div>`).join('')}
        ${d.gone ? '<button class="kiko-text" data-kact="unpic">Bring back the picture you removed</button>' : ''}${d.pics.length < PICS ? `<label class="btn grey full">Add pictures<input type="file" accept="image/*" multiple hidden data-ks="pics"></label>` : ''}</div>
      ${field('Where', `<select class="field" id="ks_chain" data-ks="chain"><optgroup label="Practise first, with test coins">${list(true)}</optgroup><optgroup label="For real, with real coins">${list(false)}</optgroup></select>`)}
      <div class="muted">${test ? 'I suggest a practice run: the same page, with coins that have no price. When you like it, pick a real chain here and go again.' : `This spends real ${esc((CHAINS.find((c) => c.key === d.chain) || {}).name || 'coins')} and can never be deleted.`}</div>
      ${field('Name', text('name', d.name, 80, 'autocapitalize="off" autocomplete="off" spellcheck="false"'))}<div class="muted" data-kstate>${esc(d.state)}</div>${(d.ideas || []).length ? `<div class="kiko-under">${d.ideas.map((n) => `<button class="kiko-chip" data-kact="name" data-n="${esc(n)}">${esc(n)}</button>`).join('')}</div>` : ''}
      <ul class="kiko-checks">${(d.checks || []).map(([k, t]) => `<li class="${k}">${esc(t)}</li>`).join('')}</ul>
      ${d.msg ? `<div class="kiko-bad">${esc(d.msg)}</div>` : ''}
      ${act('inscribe', 'Take it to Inscribe', 'full')}<div class="muted">Next you see the full cost. Nothing is paid until you approve it there.</div><button class="kiko-text" data-kact="restart">Start a new page</button>${old()}</div>`;
  }
  /** Draws the page in its box: its own styles, shut off from the app's, and nothing in it can be pressed. */
  async function view(d, box) {
    const [base, page] = await css();
    if (!box.isConnected) return;
    const r = box.shadowRoot || box.attachShadow({ mode: 'open' });
    r.innerHTML = `<style>${base.replace(/:root/g, ':host').replace(/(^|\n)body \{/g, '$1.pg {')}\n${page}\na{pointer-events:none}:host{background:#f6f7f4}.pg{min-height:328px}@media (prefers-color-scheme:dark){:host{background:#111512}}</style><div class="t-${d.theme}"><div class="pg">${inside(d, d.sheet ? d.sheet.url : '')}</div></div>`;

  }

  // ---- kept on this phone, with its sheet of pictures (150 kB at most), and the draft before it
  const KEEP = ['step', 'kind', 'title', 'notes', 'line', 'parts', 'links', 'theme', 'license', 'chain', 'name', 'named', 'wrote'];
  let saveT = 0;
  const later = () => { clearTimeout(saveT); saveT = setTimeout(saveSettings, 1200); };
  const packed = (d) => {
    const s = d.sheet;
    if (!s.b64) { let t = ''; for (let i = 0; i < s.bytes.length; i += 8192) t += String.fromCharCode(...s.bytes.subarray(i, i + 8192)); s.b64 = btoa(t); }
    return { b64: s.b64, w: s.w, h: s.h, cols: s.cols || 0, cell: s.cell || 0, caps: d.pics.map((p) => p.cap) };
  };
  /** Cuts the kept sheet into its pictures again, so more can be added or one taken away. */
  async function pictures(d) {
    const s = d.late;
    if (!s) return false;
    try {
      const b = Uint8Array.from(atob(s.b64), (c) => c.charCodeAt(0)), all = await createImageBitmap(new Blob([b], { type: 'image/webp' }));
      const got = [];
      for (let i = 0; i < Math.min(PICS, s.caps.length); i++) got.push({ cap: String(s.caps[i] || '').slice(0, 80), bmp: s.cols ? await createImageBitmap(all, (i % s.cols) * s.cell, Math.floor(i / s.cols) * s.cell, s.cell, s.cell) : all });
      d.pics = got;
      d.sheet = { w: s.w, h: s.h, bytes: b, b64: s.b64, url: URL.createObjectURL(new Blob([b], { type: 'image/webp' })), ...(s.cols ? { cols: s.cols, cell: s.cell } : {}) };
    } catch (_) { d.msg = 'I couldn\'t bring back this draft\'s pictures: add them again.'; }
    d.late = null;
    return true;
  }
  /** Puts this draft aside and gives the one put aside before, or none. */
  const swap = (d, back) => { const v = kept(); S.settings.kikoOld = d && (d.title.trim() || d.notes.trim()) ? S.settings.kikoSite : back ? null : v; S.settings.kikoSite = back ? v : null; later(); };
  const save = (d, secret) => { if (secret && secret([d.title, d.notes, ...d.parts.map((p) => p.text), ...d.pics.map((p) => p.cap)].join(' '))) return forget(); try { S.settings.kikoSite = JSON.parse(JSON.stringify(Object.fromEntries(KEEP.map((k) => [k, d[k]])))); if (d.late) S.settings.kikoSite.sheet = d.late; else if (d.sheet && d.pics.length) S.settings.kikoSite.sheet = packed(d); later(); } catch (_) { /* not kept */ } };
  const forget = () => { if (S.settings.kikoSite) { S.settings.kikoSite = null; later(); } };
  function load(tag) {
    const d = fresh(tag);
    try { const v = S.settings.kikoSite; for (const k of KEEP) if (v && typeof v[k] === typeof d[k]) d[k] = v[k]; } catch (_) { /* none kept */ }
    const s = S.settings.kikoSite && S.settings.kikoSite.sheet;
    if (s && typeof s.b64 === 'string' && Array.isArray(s.caps) && s.w > 0 && s.h > 0) d.late = s;
    if (!KINDS[d.kind]) d.kind = 'project';
    if (!THEMES[d.theme]) d.theme = 'sea';
    if (!LICENSES[d.license]) d.license = 'All rights reserved';
    if (!CHAINS.some((c) => c.key === d.chain)) d.chain = 'dgbtest';
    d.parts = (Array.isArray(d.parts) ? d.parts : []).filter((x) => x && typeof x.title === 'string' && typeof x.text === 'string').slice(0, 6);
    return d;
  }

  return { SECRET, save, forget, load, swap, kept, pictures, KINDS, chains, slug, ending, nameOk, fresh, propose, links, inside, html, files, sheet, addPics, checks, ask, read, lost, own, card, view };
})();
