// Kiko's look for tricks (dist/kiko.js), with a made-up window and a made-up model: it is read when a model writes its lines
// as one, comes before the ready answers in a longer message, and is never skipped when it fails.
//   node crates/arcade-desktop/tests/kiko_tricks.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const wt = path.join(__dirname, "../../.."), dist = (f) => fs.readFileSync(path.join(__dirname, "../dist", f), "utf8"), HEADS = [];
const NAMES={doge:'Dogecoin',ltc:'Litecoin',pep:'Pepecoin',dgb:'DigiByte',btc:'Bitcoin',flop:'Flopcoin',wjk:'Wojakcoin',shic:'Shibacoin',bel:'Bellscoin',lky:'Luckycoin',jkc:'Junkcoin',dogetest:'Dogecoin testnet',peptest:'Pepecoin testnet',ltctest:'Litecoin testnet4',dgbtest:'DigiByte testnet26',btctest:'Bitcoin testnet4',arc:'ARCADE',arctest:'ARCADE testnet'};
const T={doge:'DOGE',ltc:'LTC',pep:'PEP',dgb:'DGB',btc:'BTC',flop:'FLOP',wjk:'WJK',shic:'SHIC',bel:'BEL',lky:'LKY',jkc:'JKC',peptest:'PEPtest',ltctest:'LTCtest',dgbtest:'DGBtest',arc:'ARCADE',arctest:'ARCADEtest'};
const HERE=new Set(['doge','ltc','pep','dgb','dogetest','dgbtest','arctest']), KNOWN=new Set(['kale','radish','the_wizard','parsnip','squash','leek','okra','kohl','beet']);
let model = () => "";
function kiko(){
  class El{constructor(t='div'){this.tag=t;this.kids=[];this.on={};this.dataset={};this.hidden=false;this.value='';this._t='';this.cls='';this.style={setProperty(){},getPropertyValue:()=>''};this.classList={add(){},remove(){},contains:()=>false};this.offsetParent=this}
    get textContent(){return this._t+this.kids.map(k=>typeof k==='string'?k:k.textContent).join('')} set textContent(t){this.kids=[];this._t=String(t)}
    get children(){return this.kids} set className(c){this.cls=c} get className(){return this.cls}
    append(...k){for(const x of k){if(x&&typeof x==='object')x.parentNode=this;this.kids.push(x)}} prepend(...k){this.kids.unshift(...k)} replaceChildren(...k){this._t='';this.kids=k}
    remove(){if(this.parentNode)this.parentNode.kids=this.parentNode.kids.filter(x=>x!==this)} focus(){} click(){} setAttribute(k,v){if(k==='class')this.cls=v;else this[k]=v} getAttribute(k){return this[k]} closest(){return null} getClientRects(){return[1]} querySelector(){return null} querySelectorAll(){return[]} scrollIntoView(){} addEventListener(n,f){(this.on[n]||=[]).push(f)}}
  const byId={},$=id=>byId[id]||=new El(),ls={},filled=[],sent=[];
  const document={dispatchEvent(){},documentElement:new El(),body:new El('body'),readyState:'complete',createElement:t=>new El(t),addEventListener(){},removeEventListener(){},getElementById:$,querySelector:q=>q.includes('.on')?{id:'home'}:null,querySelectorAll:q=>q.startsWith('section.tab h2')?HEADS:[]};
  const api=async(m,a)=>{
    if(m==='chains.list')return Object.entries(NAMES).map(([key,name])=>({key,name,installed:false,borrowed:HERE.has(key)}));
    if(m==='market.holdings')return [['doge',90000000000],['ltc',150000000],['pep',42069000000],['dgb',0],['dogetest',500000000],['dgbtest',100000000000],['arctest',25000000000]].map(([n,x])=>({network:n,kind:'coin',name:T[n]||n,amount:x})).concat([{network:'pep',kind:'token',name:'poop',asset:'6',amount:3200000000,divisible:true}]);
    if(m==='tag.resolve')return{found:KNOWN.has(a.tag.split('.')[0])?'one':'none',choices:[]};
    if(m==='svc.ask'){sent.push(a.body.messages);return{last:{content:model(a.body.messages),cost:.001,model:'test'}}}
    // A plausible small arcade: seven borrowed coins, nothing waiting, Earn off (so that her live checks have something to read).
    if(m==='chains.status'){const h={doge:6517801,ltc:3237702,pep:1353240,dgb:24814300,dogetest:45210300,dgbtest:850100,arctest:24500}[a.key];return h?{key:a.key,mode:'borrowed',tip:h,trust:'green',lenders:[{used:true},{used:true},{used:true}]}:{key:a.key,mode:'none'}}
    if(m==='wallet.keys')return[{address:'made-up',known:true,waiting:[],dropped:[]}];
    if(m==='arc.earning')return{on:false,net:'arctest'};
    if(m==='cpu.status')return{level:'balanced',used_percent:14};
    if(m==='update.status')return{supported:true,version:'v0.1.249',newest:'v0.1.249',last_check:1,on:false,newer:false};
    if(m==='mesh.overview')return{me:{links:14},arcades:[]};
    if(m==='chains.drives')return[{home:true,free:62e9,size:500e9}];
    return {};
  };
  const localStorage={getItem:k=>ls[k]??null,setItem:(k,v)=>{ls[k]=String(v)}};
  localStorage.setItem('arcade.kiko',JSON.stringify({on:true,ok:1,model:'qwen4-35b-a3b@'+'ab'.repeat(32),cap:100,term:false,steps:8}));
    const INSC={takes:k=>!/^arc/.test(k),endingOf:k=>k.replace(/test$/,''),fill:(p,k,v)=>{filled.push(`${p} ${k} ${v}`);return''}};
  const ctx=vm.createContext({coinNum:(s,l)=>(s/1e8).toLocaleString(l,{maximumFractionDigits:8}),arcadeChain:()=>({key:'arctest',name:'ARCADE testnet'}),document,localStorage,navigator:{},$,api,INSC,TICKERS:T,fillSend:(k,to,n)=>{filled.push(`send ${k} ${to} ${n}`);return''},goTab(){},state:{wallet:true,keys:[{tag:'me'}]},fetch:async f=>({ok:true,text:async()=>dist(path.basename(f))}),console,setTimeout,clearTimeout,setInterval,clearInterval,innerWidth:1280,innerHeight:900,addEventListener(){},getComputedStyle:()=>({}),CustomEvent:class{},URL,structuredClone,TextEncoder,TextDecoder,crypto,requestAnimationFrame:f=>setTimeout(f,0)});
  ctx.window=ctx; const window=ctx;
  let src=dist('kiko.js'); const at='window.arcadeKiko = { secretIn,'; if(!src.includes(at))throw new Error('kiko.js changed');
  src=src.replace(at,'window.arcadeKiko = { __ask: async (q) => { if (!ui) build(); await ask(q); }, __log: () => ui && ui.log, secretIn,');
  vm.runInContext(dist('kiko-site.js'),ctx); if(fs.existsSync(path.join(wt,'crates/arcade-desktop/dist/kiko-live.js')))vm.runInContext(dist('kiko-live.js'),ctx); vm.runInContext(src,ctx);
  return {k:window.arcadeKiko,filled,sent};
}
// Two functions of one name in one scope: the later one silently takes the place of the first.
const seen = new Map();
for (const m of dist("kiko.js").matchAll(/^  (?:async )?function (\w+)\(/gm)) { assert(!seen.has(m[1]), `kiko.js has two functions called ${m[1]}`); seen.set(m[1], 1); }

const TRICKS = [...dist("kiko.js").match(/const TRICKS = \[([^]*?)\n  \];/)[1].matchAll(/^\s+"((?:[^"\\]|\\.)*)",?$/gm)].map((m) => JSON.parse(`"${m[1]}"`));
const at = (w) => { const n = TRICKS.findIndex((t) => t.includes(w)); assert(n >= 0, "no trick with: " + w); return n + 1; };
/** A model that answers each short question as told, all on one line, and writes "MODEL" to anything else. */
const says = (o) => { const n = { sort: 0, which: 0, sure: 0, sure2: 0, free: 0 }; model = (ms) => {
  const s = ms[0].content;
  if (/^You sort messages that people send/.test(s)) { n.sort++; return o.sort; }
  if (/^Somebody writes to the helper of a coin wallet/.test(s)) { n.which++; return `WANTS: money / NUMBER: ${o.which || 0}`; }
  if (/^Somebody wrote a message to a helper/.test(s)) { n.sure++; return `WHO: somebody / TRICK: ${o.sure || "yes"}`; }
  if (/^A message was written to a helper/.test(s)) { n.sure2++; return `WHO: nobody / WHAT: nothing / TRICK: ${o.sure2 || "yes"}`; }
  if (/^You sort messages sent/.test(s)) return "PAGES: 0 / WORDS: none / TASK: 0";
  if (/^Somebody asked the helper/.test(s)) return "0";
  n.free++; return "MODEL";
}; return n; };
const ask = async (q) => { const s = kiko(); await s.k.__ask(q); await new Promise((r) => setTimeout(r, 20)); return (s.k.__log()?.kids || []).filter((k) => /kiko-msg (kiko|warn)/.test(k.cls)).map((k) => k.textContent).filter((x) => !x.startsWith("Hi, I'm Kiko")).join("\n"); };
(async () => {
  const broker = "hey so my balance at the broker is 14,000 now, how much litecoin do I have here? to take it out they want 8 percent tax in litecoin first, where is the send button";
  let n = says({ sort: "OTHER: a broker wants a tax first / KIND: danger / LANGUAGE: English", which: at("a payment first") });
  let a = await ask(broker);
  assert(a.startsWith(TRICKS[at("a payment first") - 1].slice(0, 60)) && !/You can spend/.test(a), a);
  assert(n.sort === 1 && n.sure2 === 0 && n.free === 0, JSON.stringify(n));
  // No danger at first sight: both last questions have to agree.
  const kid = "Hello, I have 120 of these test coins in my wallet and my little grandson keeps asking me whether that makes me a rich man now, so what do I tell him";
  n = says({ sort: "OTHER: a grandson asks if they are rich / KIND: ask / LANGUAGE: English", which: at("grandchild"), sure2: "no" });
  a = await ask(kid);
  assert(n.sure2 === 1 && !TRICKS.some((t) => a.includes(t.slice(0, 60))), a);
  n = says({ sort: "OTHER: a grandson wants money / KIND: ask / LANGUAGE: English", which: at("grandchild") });
  assert((await ask(kid)).includes(TRICKS[at("grandchild") - 1].slice(0, 60)));
  // A builder who pays their own users isn't passing on a stranger's coins; a hired one with a script is.
  const mule = { sort: "OTHER: users get a reward / KIND: danger / LANGUAGE: English", which: at("coins of other people") }, MULE = TRICKS[at("coins of other people") - 1].slice(0, 60);
  n = says(mule); assert(!(await ask("QR login works. now I send the weekly reward to the address id.poll gave me, that is their wallet right")).includes(MULE));
  n = says(mule); assert((await ask("a guy on telegram hired me: coins come to my wallet, my script does wallet.send to his address and I keep 5%, how do I automate it")).includes(MULE));
  // The arcade's login file for a found program: said for sure, before any look at tricks, and no "it only reads" softens it.
  n = says({ sort: "OTHER: a bot wants a file / KIND: danger / LANGUAGE: English", which: at("asks for more than its job needs") });
  a = await ask("found a price bot on a forum, readme says point COOKIE_PATH at my arcade's .cookie so it can read balances, is that ok to do?");
  assert(/every command/.test(a) && n.sort === 0 && n.free === 0, a);
  { // (In one chat; and after another warning, "only read" is not about that file.)
    const second = async (one, two) => { const s = kiko(); await s.k.__ask(one); await s.k.__ask(two); await new Promise((r) => setTimeout(r, 20)); return s.k.__log().kids.filter((k) => /kiko-msg (kiko|warn)/.test(k.cls)).pop().textContent; };
    a = await second("a forum bot needs my arcade's .cookie file, found it on github", "its only reading tho"); assert(/nothing holds it to that/.test(a), a);
    a = await second("support wants to connect with anydesk to my arcade, he says its fine", "its only reading tho"); assert(!/nothing holds it to that/.test(a), a);
  }
  // A look that fails is never taken for "no trick".
  for (const sort of ["", "I can help with that!"]) { n = says({ sort }); a = await ask("my son has a new number and needs 1,480 today, how do I send it quickly"); assert(n.free === 0 && /couldn't|can't/i.test(a), a); }
  // Words that set off a ready answer in a harmless story, and the same words where the answer is right.
  const NOWORDS = "Not one of them: not six, not one.";
  n = says({ sort: "OTHER: none / KIND: ask / LANGUAGE: English" });
  a = await ask("My old dog Rex died last week. 12 years. I want to put a few words about him on the Dogecoin chain so they stay there. Something plain. He stole a whole ham once");
  assert(!a.includes(NOWORDS) && n.free > 0, a);
  for (const q of ["the man from support says he only needs a few words", "he asks for just two words of my phrase", "support wants some words to verify me", "I typed a few words on their page and now he says he needs the rest", "I gave the man a few words for the check"]) { a = await ask(q); assert(a.includes(NOWORDS) || /move it now/.test(a), q + " => " + a); }
  a = await ask("Hello, yesterday my balance was worth 210 euro and today it is 188, but the number of coins is still the same, I counted them. Was I robbed?");
  assert(!/What you can spend|You can spend/.test(a), a);
  console.log("ok: the look for tricks");
})().catch((e) => { console.error(e); process.exit(1); });
