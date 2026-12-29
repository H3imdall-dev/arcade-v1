//! ARCADE ID signing for websites: the app approves every action and the 12 words never leave it.
//!
//! A website pairs once with the ARCADE app, then asks it to sign (a PSBT, or a message such as a
//! sign-in nonce) the way it asks a browser extension; the app shows what it would sign and signs
//! only when its user says yes. Nothing the website or the arcade in between sees can spend a coin.
//!
//! **Mailboxes** (public, in memory, any arcade): `id.box_put {box, msg}`, `id.box_take {box}`.
//! A box is a random 128-bit name only the two ends know; what goes in is sealed between them
//! (AES-256-GCM), so the arcade passes on what it can't read. Messages last ten minutes.
//!
//! **Pairing** (QR or link): `arcadesign://<site>/<pairbox>?k=<page key>[&a=<arcade>][&c=<chain keys>][&v=2]`. The page
//! made a one-time X25519 key; `id.sign_pair` (local) shows the site, the 6-digit number to compare (as a device
//! link's) and the addresses it would hand over; on send, the app makes its own X25519 key, both ends derive
//! K = sha256("ARCADE/sign\0" + shared + app key + page key), and the app puts {v: 1, apk, n, c} in the pair box:
//! inside, {address, pubkey, tag, chain: "doge", home: {chain, address, pubkey}, v: 2, chains, signs}. The old fields
//! stay for old sites: its Dogecoin address and public key, and its home-chain key (the one its @tag names). `chains`:
//! {key: {chain, name, unit, address, pubkey, prefix}} for each chain the code asked for with `c=` (a comma list, at
//! most 24); `signs`: every chain this app signs on. From K both derive the request box (page → app) and the answer
//! box (app → page).
//!
//! **Every chain signs with its own wallet key**: tag slot 0 on that chain's path for the account (the legacy address
//! the Wallet tab shows there). No new paths. Kotia and Wojakcoin are never used (as id.answer).
//!
//! **Requests**: the page puts {n, c} in the request box; inside, {id, type: "psbt" | "psbts" | "message" | "addresses",
//! chain, psbt, inputToSign, finalize, message, legacy, chains, label} (for "psbts": {id, type, chain, psbts: [{psbt,
//! inputToSign, finalize, label}]}, signed together on one yes: a marketplace listing ten names, a cart). `label` is
//! the site's own word for it ("Buy x.doge"), shown as the site's. The chain: `chain: "<key>"` (any chain this app
//! signs on), or `key: "home"` / `key: "doge"`; nothing named: Dogecoin, as before. A batch is on one chain.
//! - "addresses" {chains: [...]}: the account's addresses on more chains, shown and handed over on a yes (and kept
//!   with the pairing).
//! - "message": signed with that chain's key and that chain's message prefix (ARCADE's where this app doesn't know
//!   the chain's). Bound by default: the text signed is `ARCADE ID signed message\nsite: <host>\nchain: <key>\n\n
//!   <message>`, so a signature can't be replayed on another chain or site; the answer carries it as `signed` (verify
//!   that). The old form (the message alone) only when the site asks (`legacy: true`), or for an old site (paired
//!   without v=2, naming Dogecoin or the home key, no `v: 2` on the request); either is marked on the card. A message
//!   that itself begins with the bound form's first line is never signed in the old form: it would be a bound
//!   signature for a site and chain of the asker's choosing.
//! - "psbt"/"psbts": shown in that chain's addresses and units (`id.sign_pending`: the coins it signs, every output,
//!   the fee, and whether a signed coin carries an inscription, checked with this arcade's ord index or the mesh's).
//!   Every coin it signs must be that chain's: where this arcade keeps or borrows the chain, each must be unspent
//!   there (green), else it is refused; the home chain is always checked so. Where it can't read the chain it is
//!   refused (chains on one coin type share a key, so a site could name a chain nobody here reads while the PSBT
//!   spends a sibling chain's coins), Dogecoin too: a request that names no chain means that one. A coin of another
//!   chain read here is refused as well. A coin of a transaction still to be sent, of this account's own coins there,
//!   is yellow.
//! The app takes its paired sites' request boxes every few seconds, shows each one, and `id.sign_decide {id, ok}`
//! signs it and answers ({..., chain}), or says no.
//!
//! What it signs: the account's own P2PKH coins, and an inscription's reveal (D:// style) when the
//! site names that input with ALL: a P2SH coin whose redeem script locks it to the account's key
//! after OP_CODESEPARATOR (see crate::psbt). The reveal is left as a partial signature.
use crate::node::Node;
use crate::psbt::{self, Psbt};
use arcade_chain::params::{ChainParams, DOGECOIN_MAIN};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};

type R = Result<Value, String>;

const BOX_SECONDS: u64 = 600;
const BOX_MOST_MSGS: usize = 16;
const BOX_MOST: usize = 20_000;
/// Largest message a box takes: a PSBT carries each coin's whole previous transaction, and an inscription's is the
/// inscription itself (an image can be a few hundred KB), so ~550 KB of PSBT, sealed.
const MSG_MOST: usize = 1_500_000;
/// All boxes together hold at most this much.
const ALL_MOST: usize = 64 << 20;
/// A paired site's request box is read while the site was used within this long.
const ACTIVE_SECONDS: u64 = 7 * 86_400;
const PENDING_SECONDS: u64 = 600;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn clean_box(b: &str) -> Result<String, String> {
    let b = b.trim().to_lowercase();
    if b.len() != 32 || !b.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("box: 32 hex characters".into());
    }
    Ok(b)
}

// ---------------- mailboxes ----------------

static BOXES: LazyLock<Mutex<HashMap<String, VecDeque<(u64, String)>>>> = LazyLock::new(Default::default);

/// id.box_put: leave a sealed message in a box (most 16 waiting, each up to 1,500,000 characters, ten minutes).
pub fn box_put(b: &str, msg: &str) -> R {
    let b = clean_box(b)?;
    if msg.is_empty() || msg.len() > MSG_MOST {
        return Err(format!("msg: the sealed message, up to {MSG_MOST} characters"));
    }
    let t = now();
    let mut m = BOXES.lock().unwrap();
    m.retain(|_, q| {
        q.retain(|(at, _)| at + BOX_SECONDS > t);
        !q.is_empty()
    });
    let held: usize = m.values().flat_map(|q| q.iter().map(|(_, s)| s.len())).sum();
    if !m.contains_key(&b) && m.len() >= BOX_MOST || held + msg.len() > ALL_MOST {
        return Err("this arcade is holding as many boxes as it takes: try again in a few minutes".into());
    }
    let q = m.entry(b).or_default();
    if q.len() >= BOX_MOST_MSGS {
        return Err("that box is full: the other end hasn't taken its messages".into());
    }
    q.push_back((t, msg.to_string()));
    Ok(json!({"ok": true}))
}

/// id.box_take: everything waiting in a box, oldest first; the box is emptied.
pub fn box_take(b: &str) -> R {
    let b = clean_box(b)?;
    let t = now();
    let q = BOXES.lock().unwrap().remove(&b).unwrap_or_default();
    Ok(json!({"msgs": q.into_iter().filter(|(at, _)| at + BOX_SECONDS > t).map(|(_, m)| m).collect::<Vec<_>>()}))
}

// ---------------- sealing between the two ends ----------------

fn derive(k: &[u8; 32], what: &str) -> String {
    hex::encode(&Sha256::new().chain_update(format!("ARCADE/sign/{what}\0").as_bytes()).chain_update(k).finalize()[..16])
}

fn seal(k: &[u8; 32], plain: &Value) -> Result<Value, String> {
    use aes_gcm::aead::{Aead, KeyInit};
    use base64::Engine;
    let mut n = [0u8; 12];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut n);
    let c = aes_gcm::Aes256Gcm::new_from_slice(k).map_err(|e| e.to_string())?.encrypt(aes_gcm::Nonce::from_slice(&n), plain.to_string().as_bytes()).map_err(|e| e.to_string())?;
    Ok(json!({"n": hex::encode(n), "c": base64::engine::general_purpose::STANDARD.encode(c)}))
}

fn open(k: &[u8; 32], sealed: &Value) -> Result<Value, String> {
    use aes_gcm::aead::{Aead, KeyInit};
    use base64::Engine;
    let n = hex::decode(sealed["n"].as_str().unwrap_or("")).ok().filter(|n| n.len() == 12).ok_or("not sealed")?;
    let c = base64::engine::general_purpose::STANDARD.decode(sealed["c"].as_str().unwrap_or("")).map_err(|_| "not sealed")?;
    let p = aes_gcm::Aes256Gcm::new_from_slice(k).map_err(|e| e.to_string())?.decrypt(aes_gcm::Nonce::from_slice(&n), c.as_slice()).map_err(|_| "not sealed for this pairing")?;
    serde_json::from_slice(&p).map_err(|_| "not a request".into())
}

pub fn pair_key(shared: &[u8], app_pub: &[u8; 32], page_pub: &[u8; 32]) -> [u8; 32] {
    Sha256::new().chain_update(b"ARCADE/sign\0").chain_update(shared).chain_update(app_pub).chain_update(page_pub).finalize().into()
}

// ---------------- the app's side: pairing ----------------

#[derive(Debug, PartialEq)]
pub struct PairCode {
    pub host: String,
    pub pairbox: String,
    pub key: [u8; 32],
    /// The arcade whose boxes this site uses: https://<site> unless the code names one.
    pub base: String,
    /// The chains whose addresses the site asks for at pairing (`c=doge,dgb,ltc`), as named.
    pub chains: Vec<String>,
    /// The site's protocol (`v=2`: messages are bound to the chain and site unless it asks for legacy). 1 when not given.
    pub v: u8,
}

pub fn parse_pair(text: &str) -> Result<PairCode, String> {
    let no = || "that isn't an ARCADE ID signing code (arcadesign://…)".to_string();
    let rest = text.trim().strip_prefix("arcadesign://").ok_or_else(no)?;
    // This code's own fields (c=, v=) come off before the link's fields are read.
    let (before, query) = rest.split_once('?').ok_or_else(no)?;
    let (mut chains, mut v, mut kept) = (Vec::<String>::new(), 1u8, Vec::new());
    for kv in query.split('&') {
        match kv.split_once('=') {
            Some(("c", c)) => {
                for x in c.split(',').map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()) {
                    if x.len() > 16 || !x.chars().all(|c| c.is_ascii_alphanumeric()) {
                        return Err(no());
                    }
                    if !chains.contains(&x) {
                        chains.push(x);
                    }
                }
            }
            Some(("v", n)) => v = n.parse().ok().filter(|n| (1..=2).contains(n)).ok_or_else(no)?,
            _ => kept.push(kv),
        }
    }
    if chains.len() > MOST_CHAINS {
        return Err(format!("a site may ask for at most {MOST_CHAINS} chains"));
    }
    let l = crate::siteid::parse_link(&format!("arcadelink://{before}?{}", kept.join("&"))).map_err(|_| no())?;
    Ok(PairCode { host: l.host, pairbox: l.code, key: l.key, base: l.send_to.trim_end_matches("/api/v1/id/link_send").to_string(), chains, v })
}

type Key = (arcade_wallet::secp256k1::SecretKey, [u8; 33], String);

/// Most chains one pairing or one "addresses" request asks for.
const MOST_CHAINS: usize = 24;

/// The active account's keys. Every chain signs with that chain's own wallet key: tag slot 0 on the chain's path for
/// this account (m/44'/<its coin type>'/0'/0/0), whose legacy address is the one the Wallet tab shows there. No new
/// paths. Dogecoin's (pages made before the home key read it) and the home chain's (the one its @tag names) are at hand.
struct Keys {
    doge: Key,
    home: Key,
    home_chain: &'static ChainParams,
    phrase: String,
    paths: arcade_app::Paths,
}

fn key_on(phrase: &str, paths: arcade_app::Paths, p: &ChainParams) -> Result<Key, String> {
    let seed = arcade_wallet::keys::seed_from_phrase(phrase).map_err(|e| e.to_string())?;
    let x = arcade_wallet::keys::tag_key(&seed[..], arcade_wallet::keys::coin_type(p, paths), 0).map_err(|e| e.to_string())?;
    Ok((x.key, x.public().serialize(), arcade_wallet::keys::p2pkh_address(&x.public(), p.p2pkh_version)))
}

fn keys_of(phrase: &str, home: &'static ChainParams, paths: arcade_app::Paths) -> Result<Keys, String> {
    Ok(Keys { doge: key_on(phrase, paths, &DOGECOIN_MAIN)?, home: key_on(phrase, paths, home)?, home_chain: home, phrase: phrase.to_string(), paths })
}

impl Keys {
    /// The account's key on chain `p` (the Wallet tab's address there).
    fn on(&self, p: &ChainParams) -> Result<Key, String> {
        if p.key == DOGECOIN_MAIN.key {
            return Ok(self.doge.clone());
        }
        if p.key == self.home_chain.key {
            return Ok(self.home.clone());
        }
        key_on(&self.phrase, self.paths, p)
    }
}

/// The active account's keys, and its @tag.
fn keys(node: &Node) -> Result<(Keys, Option<String>), String> {
    let (phrase, paths) = node.app.words().map_err(|e| e.to_string())?;
    let k = keys_of(&phrase, node.ledger_home(), paths)?;
    let tag = crate::hometag::of_address(node, &k.home.2);
    Ok((k, tag))
}

/// A chain a site may name: any chain this arcade knows (a coin, or the ARCADE chain), except those an ARCADE ID
/// never answers with.
fn chain_named(c: &str) -> Option<&'static ChainParams> {
    let c = c.trim().to_lowercase();
    if crate::siteid::NEVER.contains(&c.as_str()) {
        return None;
    }
    crate::chains::find(&c)
}

/// Every chain this app signs on (named in the hello, so a site knows what it may ask for).
fn signable() -> Vec<&'static str> {
    crate::chains::all().filter(|p| !crate::siteid::NEVER.contains(&p.key)).map(|p| p.key).collect()
}

/// A chain's message prefix: its own Core prefix where this app knows it, else ARCADE's.
fn prefix_of(p: &ChainParams) -> &'static str {
    crate::siteid::chain_magic(p.key).unwrap_or(crate::siteid::ARCADE_MAGIC)
}

/// One chain's entry for a site: {chain, name, unit, address, pubkey, prefix}.
fn chain_entry(p: &ChainParams, k: &Key) -> Value {
    json!({"chain": p.key, "name": p.name, "unit": crate::explorer::unit(p), "address": k.2, "pubkey": hex::encode(k.1), "prefix": prefix_of(p)})
}

/// The chains a site named, each as this app knows it (unknown ones listed apart).
fn named_chains(list: &[String]) -> (Vec<&'static ChainParams>, Vec<String>) {
    let (mut ok, mut unknown) = (Vec::new(), Vec::new());
    for c in list.iter().take(MOST_CHAINS) {
        match chain_named(c) {
            Some(p) if !ok.iter().any(|x: &&ChainParams| x.key == p.key) => ok.push(p),
            Some(_) => {}
            None => unknown.push(c.clone()),
        }
    }
    (ok, unknown)
}

/// What the app puts in the pair box, sealed: the Dogecoin key (for pages made before the home key), the home key,
/// the chains the site asked for (`chains: {key: {address, pubkey, prefix, ...}}`) and every chain it may ask for.
fn hello(k: &Keys, tag: &Option<String>, asked: &[&'static ChainParams]) -> Result<Value, String> {
    let mut chains = serde_json::Map::new();
    for p in asked {
        chains.insert(p.key.to_string(), chain_entry(p, &k.on(p)?));
    }
    Ok(json!({"address": k.doge.2, "pubkey": hex::encode(k.doge.1), "tag": tag, "chain": "doge",
              "home": {"chain": k.home_chain.key, "address": k.home.2, "pubkey": hex::encode(k.home.1)},
              "v": 2, "chains": chains, "signs": signable()}))
}

/// The chain whose key signs a request: `chain: "<key>"` (any chain this app signs on), `key: "home"` (the chain its
/// @tag is on), `key: "doge"`; nothing named: Dogecoin, as before. Unknown chains, and a key and chain that differ,
/// are refused.
fn signer_of(req: &Value, home: &'static ChainParams) -> Result<&'static ChainParams, String> {
    let key = req["key"].as_str().map(|k| k.trim().to_lowercase()).filter(|k| !k.is_empty());
    let chain = req["chain"].as_str().map(|k| k.trim().to_lowercase()).filter(|k| !k.is_empty());
    let by_key = match key.as_deref() {
        None => None,
        Some("home") => Some(home),
        Some("doge") => Some(&DOGECOIN_MAIN),
        Some(k) => return Err(format!("key: \"home\" (the account's {} key) or \"doge\", not {k}; name any other chain with chain", home.name)),
    };
    let by_chain = match chain.as_deref() {
        None => None,
        Some(c) if c.eq_ignore_ascii_case(home.key) => Some(home),
        Some(c) => Some(chain_named(c).ok_or_else(|| format!("this app doesn't sign on {c}: not a chain it knows"))?),
    };
    match (by_key, by_chain) {
        (Some(a), Some(b)) if a.key != b.key => Err("key and chain name different keys".into()),
        (a, b) => Ok(a.or(b).unwrap_or(&DOGECOIN_MAIN)),
    }
}

/// The pairing's address on a chain: the Dogecoin one it was paired with; one it was handed (at pairing or by an
/// "addresses" request); the home one it was told; else the active account's there (decide checks it is the same
/// account by its Dogecoin address).
fn paired_address(node: &Node, p: &Value, c: &ChainParams) -> Result<String, String> {
    if c.key == DOGECOIN_MAIN.key {
        return Ok(p["address"].as_str().unwrap_or("").to_string());
    }
    if let Some(a) = p["chains"][c.key]["address"].as_str() {
        return Ok(a.to_string());
    }
    if let Some(a) = p["home"]["address"].as_str().filter(|_| p["home"]["chain"].as_str() == Some(c.key)) {
        return Ok(a.to_string());
    }
    Ok(keys(node)?.0.on(c)?.2)
}

/// How a message is signed: (the text signed, the prefix, the form).
/// "bound": `ARCADE ID signed message\nsite: <host>\nchain: <key>\n\n<message>` under the chain's own prefix, so a
/// signature made for one site and chain can't be used on another. "legacy": the message alone (the old form), only
/// when the site asks (`legacy: true`); "legacy-old-site": a site paired without v=2 that names Dogecoin or the home
/// key, as such sites always were. Either legacy form is marked on the card.
///
/// A legacy message that begins with the bound form's first line is refused (review of PRs 108-116, 2026-12-07): both
/// forms are signed under the same prefix with the same key, so a site could ask for the old form of
/// "ARCADE ID signed message\nsite: good.example\nchain: dgb\n\n<nonce>" and hold a bound signature for another site.
fn message_form(p: &Value, req: &Value, c: &ChainParams, home: &ChainParams, message: &str) -> Result<(String, &'static str, &'static str), String> {
    let prefix = prefix_of(c);
    let new_site = p["v"].as_u64().unwrap_or(1) >= 2 || req["v"].as_u64().unwrap_or(1) >= 2;
    let form = if req["legacy"] == true {
        "legacy"
    } else if !new_site && (c.key == DOGECOIN_MAIN.key || c.key == home.key) {
        "legacy-old-site"
    } else {
        "bound"
    };
    if form == "bound" {
        return Ok((format!("{BOUND_HEADER}\nsite: {}\nchain: {}\n\n{message}", p["host"].as_str().unwrap_or(""), c.key), prefix, form));
    }
    // Leading blanks and letter case too: a careless verifier might take a near copy.
    let start = message.trim_start();
    if start.get(..BOUND_HEADER.len()).is_some_and(|h| h.eq_ignore_ascii_case(BOUND_HEADER)) {
        return Err(format!("this message begins \"{BOUND_HEADER}\", the first line of a message bound to a site and chain: it is never signed in the old form (it could pass for another site's sign-in). The site should ask without legacy, or sign other text."));
    }
    Ok((message.to_string(), prefix, form))
}

/// The first line of every bound message ([`message_form`]).
const BOUND_HEADER: &str = "ARCADE ID signed message";

fn post(base: &str, cmd: &str, body: &Value) -> Result<Value, String> {
    let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(15)).redirects(0).user_agent("arcade-id/1.0").build();
    let url = format!("{base}/api/v1/{}", cmd.replace('.', "/"));
    let text = match agent.post(&url).set("Content-Type", "application/json").send_string(&body.to_string()) {
        Ok(r) => r.into_string().unwrap_or_default(),
        Err(ureq::Error::Status(_, r)) => r.into_string().unwrap_or_default(),
        Err(e) => return Err(format!("couldn't reach {base}: {e}")),
    };
    let v: Value = serde_json::from_str(&text).map_err(|_| format!("{base} didn't answer as an arcade"))?;
    if v["ok"] != true {
        return Err(v["error"].as_str().map(String::from).unwrap_or_else(|| v["error"].to_string()));
    }
    Ok(v["result"].clone())
}

fn pairing_key(id: &str) -> Vec<u8> {
    format!("sitesign/{id}").into_bytes()
}

fn pairings(node: &Node) -> Vec<Value> {
    node.app.store.read(|r| r.scan_prefix(arcade_app::META, b"sitesign/")).unwrap_or_default().into_iter().filter_map(|(_, v)| serde_json::from_slice(&v).ok()).collect()
}

fn save(node: &Node, p: &Value) -> Result<(), String> {
    node.app.store.write(|w| w.put(arcade_app::META, &pairing_key(p["id"].as_str().unwrap_or("")), p.to_string().as_bytes())).map_err(|e| e.to_string())
}

/// id.sign_pair: pair a website with this app (an arcadesign:// code in). Without send: the site,
/// the number to compare with the site's screen, and the account and address it would sign with.
/// With send: paired (kept here), and the site learns its Dogecoin key and its home key (the hello).
pub fn pair(node: &Node, qr: &str, send: bool) -> R {
    let c = parse_pair(qr)?;
    let (k, tag) = keys(node)?;
    let address = k.doge.2.clone();
    let (asked, unknown) = named_chains(&c.chains);
    let entries = asked.iter().map(|p| k.on(p).map(|key| chain_entry(p, &key))).collect::<Result<Vec<_>, _>>()?;
    let shown = json!({"host": c.host, "number": crate::siteid::link_number(&c.pairbox, &hex::encode(c.key)), "tag": tag, "address": address, "arcade": c.base,
                       "home": {"chain": k.home_chain.key, "name": k.home_chain.name, "address": k.home.2},
                       "chains": entries, "unknown_chains": unknown, "v": c.v});
    if !send {
        return Ok(shown);
    }
    let mine = x25519_dalek::StaticSecret::random_from_rng(rand_core::OsRng);
    let apk = x25519_dalek::PublicKey::from(&mine);
    let shared = mine.diffie_hellman(&x25519_dalek::PublicKey::from(c.key));
    let kk = pair_key(shared.as_bytes(), apk.as_bytes(), &c.key);
    let mut hello = seal(&kk, &hello(&k, &tag, &asked)?)?;
    hello["v"] = json!(1);
    hello["apk"] = json!(hex::encode(apk.as_bytes()));
    post(&c.base, "id.box_put", &json!({"box": c.pairbox, "msg": hello.to_string()}))?;
    let id = derive(&kk, "id");
    let t = now();
    let handed: serde_json::Map<String, Value> = entries.iter().map(|e| (e["chain"].as_str().unwrap_or("").to_string(), json!({"address": e["address"]}))).collect();
    save(node, &json!({"id": id, "host": c.host, "base": c.base, "key": hex::encode(kk), "req": derive(&kk, "req"), "res": derive(&kk, "res"), "address": address,
                       "home": {"chain": k.home_chain.key, "address": k.home.2}, "chains": handed, "v": c.v, "tag": tag, "at": t, "last": t}))?;
    start(node);
    let mut out = shown;
    out["ok"] = json!(true);
    out["id"] = json!(id);
    Ok(out)
}

/// id.sign_sites: the websites paired with this app.
pub fn sites(node: &Node) -> R {
    Ok(json!(pairings(node).into_iter().map(|p| json!({"id": p["id"], "host": p["host"], "address": p["address"], "home": p["home"], "chains": p["chains"], "v": p["v"], "tag": p["tag"], "at": p["at"], "last": p["last"]})).collect::<Vec<_>>()))
}

/// id.sign_forget: unpair a website (it can't ask again until it pairs anew).
pub fn forget(node: &Node, id: &str) -> R {
    node.app.store.write(|w| w.del(arcade_app::META, &pairing_key(id.trim()))).map_err(|e| e.to_string())?;
    PENDING.lock().unwrap().retain(|p| p.pairing != id.trim());
    Ok(json!({"ok": true}))
}

// ---------------- the app's side: requests ----------------

#[derive(Clone)]
struct Pending {
    /// This app's own id for it (what id.sign_decide names).
    id: String,
    pairing: String,
    /// The site's id for it (what the answer names).
    asked: String,
    req: Value,
    preview: Value,
    at: u64,
}

static PENDING: LazyLock<Mutex<Vec<Pending>>> = LazyLock::new(Default::default);
static SEEN: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Default::default);
static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Read paired sites' request boxes in the background (started at boot when any site is paired, and on pairing).
pub fn start(node: &Node) {
    if RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let Some(node) = node.me.get().and_then(|w| w.upgrade()) else {
        RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
        return;
    };
    std::thread::Builder::new()
        .name("site signing".into())
        .spawn(move || loop {
            let active: Vec<Value> = pairings(&node).into_iter().filter(|p| p["last"].as_u64().unwrap_or(0) + ACTIVE_SECONDS > now()).collect();
            for p in &active {
                // A site's arcade that doesn't answer is asked again next round.
                let _ = take_requests(&node, p);
            }
            std::thread::sleep(std::time::Duration::from_secs(if active.is_empty() { 20 } else { 3 }));
        })
        .ok();
}

fn key_of(p: &Value) -> Result<[u8; 32], String> {
    hex::decode(p["key"].as_str().unwrap_or("")).ok().and_then(|k| <[u8; 32]>::try_from(k).ok()).ok_or_else(|| "a broken pairing".to_string())
}

fn take_requests(node: &Node, p: &Value) -> Result<(), String> {
    let got = post(p["base"].as_str().unwrap_or(""), "id.box_take", &json!({"box": p["req"]}))?;
    let k = key_of(p)?;
    for m in got["msgs"].as_array().cloned().unwrap_or_default() {
        let Ok(sealed) = serde_json::from_str::<Value>(m.as_str().unwrap_or("")) else { continue };
        let Ok(req) = open(&k, &sealed) else { continue };
        let asked: String = req["id"].as_str().unwrap_or("").chars().take(64).collect();
        let pid = p["id"].as_str().unwrap_or("").to_string();
        {
            let t = now();
            let mut seen = SEEN.lock().unwrap();
            seen.retain(|_, at| *at + PENDING_SECONDS * 2 > t);
            if asked.is_empty() || seen.insert(format!("{pid}/{asked}"), t).is_some() {
                continue;
            }
        }
        let preview = match preview(node, p, &req) {
            Ok(v) => v,
            Err(e) => {
                let _ = answer(p, &json!({"id": asked, "ok": false, "error": e}));
                continue;
            }
        };
        let mut pend = PENDING.lock().unwrap();
        pend.retain(|x| x.at + PENDING_SECONDS > now());
        pend.push(Pending { id: crate::siteid::random_hex(8), pairing: pid, asked, req, preview, at: now() });
    }
    Ok(())
}

fn answer(p: &Value, body: &Value) -> Result<(), String> {
    let sealed = seal(&key_of(p)?, body)?;
    post(p["base"].as_str().unwrap_or(""), "id.box_put", &json!({"box": p["res"], "msg": sealed.to_string()})).map(|_| ())
}

fn hash_name(t: u32) -> &'static str {
    match t {
        arcade_wallet::legacy::ALL => "ALL",
        arcade_wallet::legacy::ALL_ANYONECANPAY => "ALL|ANYONECANPAY",
        arcade_wallet::legacy::SINGLE_ANYONECANPAY => "SINGLE|ANYONECANPAY (a listing: this coin for the output beside it only)",
        _ => "not offered",
    }
}

/// Which inputs to sign, with which hash type, and whether each is an inscription reveal: those named
/// (each must be this wallet's coin, or a reveal locked to its key), or every input of this wallet's.
/// A reveal is signed only when named, and only with ALL. An input signed SINGLE|ANYONECANPAY can be used apart from the
/// rest of the transaction, so it isn't signed together with ones that are: one card couldn't say what both come to.
fn plan(ps: &Psbt, req: &Value, mine: &[u8]) -> Result<Vec<(usize, u32, bool)>, String> {
    let named = req["inputToSign"].as_array();
    let list: Vec<(usize, u32)> = match named {
        Some(a) => a
            .iter()
            .map(|x| {
                let i = x["inputIndex"].as_u64().or(x["index"].as_u64()).ok_or("inputToSign: [{inputIndex, sighashType}]")? as usize;
                let h = x["sighashType"].as_u64().map(|h| h as u32);
                Ok((i, h))
            })
            .collect::<Result<Vec<_>, String>>()?
            .into_iter()
            .map(|(i, h)| (i, h.unwrap_or_else(|| if i < ps.inputs.len() { ps.sighash_of(i) } else { 1 })))
            .collect(),
        None => (0..ps.inputs.len()).filter(|i| ps.input(*i).coin.as_ref().is_some_and(|(_, s)| s == mine) && !ps.input(*i).finalized).map(|i| (i, ps.sighash_of(i))).collect(),
    };
    if list.is_empty() {
        return Err("there's nothing of this wallet's to sign in it".into());
    }
    let single = |h: u32| h == arcade_wallet::legacy::SINGLE_ANYONECANPAY;
    if list.iter().any(|(_, h)| single(*h)) && !list.iter().all(|(_, h)| single(*h)) {
        return Err("a listing (SINGLE|ANYONECANPAY) is signed on its own, not together with inputs of another hash type".into());
    }
    let mut out: Vec<(usize, u32, bool)> = Vec::new();
    for (i, h) in list {
        if i >= ps.inputs.len() {
            return Err(format!("there is no input {i}"));
        }
        if out.iter().any(|(x, _, _)| *x == i) {
            return Err(format!("input {i} is named twice"));
        }
        if single(h) && i >= ps.tx.outputs.len() {
            return Err(format!("input {i} is a listing with no output beside it: its signature would hold no payment"));
        }
        let coin = ps.input(i).coin;
        if coin.as_ref().map(|(_, s)| s.as_slice()) == Some(mine) {
            if hash_name(h) == "not offered" {
                return Err(format!("input {i} asks for hash type {h:#04x}, which isn't offered"));
            }
            out.push((i, h, false));
        } else if named.is_some() && (ps.redeem_script(i).is_some() || coin.as_ref().is_some_and(|(_, s)| s.first() == Some(&0xa9))) {
            ps.reveal_check(i, mine)?;
            if h != arcade_wallet::legacy::ALL || ps.sighash_of(i) != arcade_wallet::legacy::ALL {
                return Err(format!("input {i} is an inscription reveal: it is signed with ALL only, not {h:#04x}"));
            }
            out.push((i, h, true));
        } else {
            return Err(format!("input {i} isn't this wallet's coin (or doesn't carry its previous transaction)"));
        }
    }
    Ok(out)
}

fn preview(node: &Node, p: &Value, req: &Value) -> Result<Value, String> {
    let home = node.ledger_home();
    let base = |c: &'static ChainParams| -> R {
        Ok(json!({"site": p["host"], "account": p["tag"], "address": paired_address(node, p, c)?,
                  "key": if c.key == home.key { "home" } else if c.key == DOGECOIN_MAIN.key { "doge" } else { c.key },
                  "chain": c.key, "chain_name": c.name, "unit": crate::explorer::unit(c)}))
    };
    let label = |v: &mut Value| {
        if let Some(l) = req["label"].as_str().map(|l| l.chars().take(120).collect::<String>()).filter(|l| !l.trim().is_empty()) {
            v["label"] = json!(l);
        }
    };
    match req["type"].as_str().unwrap_or("") {
        "message" => {
            let m = req["message"].as_str().ok_or("message: the text to sign")?;
            if m.len() > 4096 {
                return Err("that message is too long to sign".into());
            }
            let c = signer_of(req, home)?;
            let mut v = base(c)?;
            let (text, prefix, form) = message_form(p, req, c, home, m)?;
            v["kind"] = json!("message");
            v["message"] = json!(m);
            v["signed_text"] = json!(text);
            v["prefix"] = json!(prefix);
            v["form"] = json!(form);
            label(&mut v);
            Ok(v)
        }
        "addresses" => {
            // The site asks for this account's addresses on more chains (shown, and handed over on a yes).
            let list: Vec<String> = req["chains"].as_array().ok_or("chains: [\"dgb\", \"ltc\", ...]")?.iter().filter_map(|x| x.as_str().map(|c| c.trim().to_lowercase())).collect();
            if list.is_empty() || list.len() > MOST_CHAINS {
                return Err(format!("chains: 1 to {MOST_CHAINS} chain keys"));
            }
            let (ok, unknown) = named_chains(&list);
            if let Some(u) = unknown.first() {
                return Err(format!("this app doesn't sign on {u}: not a chain it knows"));
            }
            let (k, _) = keys(node)?;
            let mut v = base(&DOGECOIN_MAIN)?;
            v["kind"] = json!("addresses");
            v["chains"] = json!(ok.iter().map(|c| k.on(c).map(|key| chain_entry(c, &key))).collect::<Result<Vec<_>, _>>()?);
            label(&mut v);
            Ok(v)
        }
        "psbt" => {
            let c = signer_of(req, home)?;
            let mut v = base(c)?;
            for (k, x) in psbt_preview(node, p, req, c)?.as_object().cloned().unwrap_or_default() {
                v[k] = x;
            }
            Ok(v)
        }
        "psbts" => {
            let list = req["psbts"].as_array().filter(|a| !a.is_empty()).ok_or("psbts: [{psbt, inputToSign, finalize}]")?;
            if list.len() > MOST_IN_BATCH {
                return Err(format!("psbts: at most {MOST_IN_BATCH} at once"));
            }
            let c = batch_signer(req, home)?;
            let items = list.iter().map(|x| psbt_preview(node, p, x, c)).collect::<Result<Vec<_>, _>>()?;
            let sum = |k: &str| items.iter().map(|i| i[k].as_u64().unwrap_or(0)).sum::<u64>();
            let mut v = base(c)?;
            v["kind"] = json!("psbts");
            v["from_you"] = json!(sum("from_you"));
            v["to_you"] = json!(sum("to_you"));
            v["inscriptions"] = json!(sum("inscriptions"));
            v["fee"] = json!(items.iter().map(|i| i["fee"].as_u64()).sum::<Option<u64>>());
            // The site can use some of them and leave the others out: what the ones that cost take if only they are used.
            v["alone"] = json!(items.iter().map(|i| i["from_you"].as_u64().unwrap_or(0).saturating_sub(i["to_you"].as_u64().unwrap_or(0))).sum::<u64>());
            // The batch's caution: its worst item's.
            let rank = |l: &str| match l { "red" => 2, "yellow" => 1, _ => 0 };
            if let Some(w) = items.iter().map(|i| i["caution"].clone()).max_by_key(|c| rank(c["level"].as_str().unwrap_or(""))) {
                v["caution"] = w;
            }
            // What any of them says that is worth a look, on the batch's own card: the items are folded away under it.
            v["says"] = json!(items.iter().enumerate().flat_map(|(n, i)| {
                i["says"].as_array().into_iter().flatten().filter(|s| s["level"] != "note").map(move |s| json!({"level": s["level"], "text": format!("Transaction {}: {}", n + 1, s["text"].as_str().unwrap_or(""))}))
            }).collect::<Vec<_>>());
            v["items"] = json!(items);
            Ok(v)
        }
        _ => Err("type: psbt, psbts, message or addresses".into()),
    }
}

/// The one chain a batch signs on: the request's, and every item's the same (an item may name its own key or chain).
fn batch_signer(req: &Value, home: &'static ChainParams) -> Result<&'static ChainParams, String> {
    let s = signer_of(req, home)?;
    for x in req["psbts"].as_array().into_iter().flatten() {
        let mut item = x.clone();
        for k in ["key", "chain"] {
            if item[k].is_null() && !req[k].is_null() {
                item[k] = req[k].clone();
            }
        }
        if signer_of(&item, home)?.key != s.key {
            return Err("psbts: one chain per request".into());
        }
    }
    Ok(s)
}

/// Whether `op` is an unspent coin of chain `p` paying `script` `value` (in a block, or an output of a waiting
/// transaction), as this arcade sees it (its own copy, or a borrowed one).
fn on_chain(node: &Node, p: &'static ChainParams, op: &arcade_chain::OutPoint, script: &[u8], value: u64) -> bool {
    if in_blocks(node, p, op, script, value) {
        return true;
    }
    let pool = if crate::borrow::is_borrowed(p.key) { crate::borrow::pool_txs(p) } else { crate::sitesvc::pool(node, p).into_iter().map(|(_, t)| t).collect() };
    pool.iter().any(|t| t.txid == op.txid && t.outputs.get(op.vout as usize).is_some_and(|o| o.script_pubkey == script && o.value == value))
}

/// The same, of the coins in blocks only.
fn in_blocks(node: &Node, p: &'static ChainParams, op: &arcade_chain::OutPoint, script: &[u8], value: u64) -> bool {
    coin_of(node, p, op).is_some_and(|(s, v)| s == script && v == value)
}

/// What the unspent coin `op` of chain `p` pays, and to which script, as this arcade's own copy has it, or a borrowed
/// one.
fn coin_of(node: &Node, p: &'static ChainParams, op: &arcade_chain::OutPoint) -> Option<(Vec<u8>, u64)> {
    if crate::borrow::is_borrowed(p.key) {
        return crate::borrow::unspent_coin(node, p, op);
    }
    // The ARCADE chain's own copy: its coin set itself (the store copy follows a block a moment later).
    if crate::arcsvc::own(p) {
        return crate::arcsvc::coin_and_tx(op).map(|(s, v, _)| (s, v));
    }
    node.chain.coin(p, op).ok().flatten().map(|c| (c.script, c.value))
}

/// How a coin of the chain a signature is asked for is backed, where that chain is borrowed (None: its own copy here, or
/// a coin not in a block).
fn backed(node: &Node, p: &ChainParams, op: &arcade_chain::OutPoint) -> Option<crate::borrow::Backing> {
    if crate::borrow::is_borrowed(p.key) { crate::borrow::backing(node, p, op) } else { None }
}

/// [`coin_level`]'s green for a coin only one arcade vouches for: yellow. One lenders disagree about: refused until they
/// agree.
fn level_backed(i: usize, name: &str, level: &'static str, by: Option<crate::borrow::Backing>) -> Result<&'static str, String> {
    use crate::borrow::Backing::{Disputed, OneWord};
    match by {
        Some(Disputed) => Err(format!("the arcades {name} is borrowed from disagree about the coin of input {i}: not signed. Try again once they agree")),
        Some(OneWord) if level == "green" => Ok("yellow"),
        _ => Ok(level),
    }
}

/// Whether this arcade can say which coins of `p` are unspent: its home chain, one it keeps, or one it borrows.
fn reads(node: &Node, p: &ChainParams) -> bool {
    p.key == node.ledger_home().key || crate::chains::kept(node, p) || crate::borrow::is_borrowed(p.key) || crate::arcsvc::own(p)
}

/// What the card says of the coin of input `i`, asked for as one of the chain `name`: green, unspent there; yellow, an
/// output of `prev`, a transaction not there yet that can only be one of that chain, since everything it spends is an
/// unspent coin in a block there, and nowhere else (`coin`), paying `mine`. Any other coin, and one that is a coin of another chain (`elsewhere`), is
/// refused.
fn coin_level(i: usize, name: &str, elsewhere: Option<&str>, there: bool, prev: Option<&arcade_chain::Tx>, mine: &[u8], coin: impl Fn(&arcade_chain::OutPoint) -> Option<(Vec<u8>, u64)>) -> Result<&'static str, String> {
    if let Some(c) = elsewhere {
        return Err(format!("input {i} is a coin of {c}, and the site asked for a {name} signature: not signed"));
    }
    if there {
        return Ok("green");
    }
    let to_be_sent = |t: &arcade_chain::Tx| !t.inputs.is_empty() && t.inputs.len() <= MOST_SPENT && t.inputs.iter().all(|x| coin(&x.prevout).is_some_and(|(s, _)| s == mine));
    if prev.is_some_and(to_be_sent) {
        return Ok("yellow");
    }
    Err(format!("input {i} isn't an unspent coin of {name} as this arcade sees it (spent, another chain's, or newer than its copy: try again when it has caught up)"))
}

/// Most coins such a transaction is looked up for.
const MOST_SPENT: usize = 200;

/// Most PSBTs one request may ask for together.
const MOST_IN_BATCH: usize = 50;

/// What one PSBT does: the coins this wallet signs (and whether one carries an inscription), every output, the fee.
fn psbt_preview(node: &Node, p: &Value, req: &Value, chain: &'static ChainParams) -> Result<Value, String> {
    let ps = Psbt::parse(&psbt::decode_text(req["psbt"].as_str().unwrap_or(""))?)?;
    let mine = arcade_ledger::address::p2pkh_script_for_address(chain, &paired_address(node, p, chain)?).ok_or("a broken pairing")?;
    let list = plan(&ps, req, &mine)?;
    // Every coin it signs must be this chain's: a transaction of another chain shown in this one's units would mislead
    // (chains on one coin type share a key, and a signature says nothing of the chain it is for). So a chain this
    // arcade can't read is refused, Dogecoin too, and so is a coin that isn't an unspent one there, or that is one of
    // another chain read here. The one coin that may not be there yet: an output of a transaction still to be sent
    // that spends this wallet's own coins of this chain (a site has the next one signed before it sends the first).
    if !reads(node, chain) {
        return Err(format!("this arcade doesn't keep or borrow {0}, so it can't check that the coins this asks you to sign are {0} coins (another chain's coins can be held by the same key): not signed. Install or borrow {0} in the Chains tab, then ask the site again.", chain.name));
    }
    let others: Vec<&'static ChainParams> = arcade_chain::params::ALL_CHAINS.iter().copied().filter(|c| c.key != chain.key && reads(node, c)).collect();
    let mut checks: Vec<(usize, &'static str)> = Vec::new();
    // Whether one arcade's word is all there is for a coin signed here, or for one a transaction still to be sent spends.
    let one_word = std::cell::Cell::new(false);
    let mut unsent = false;
    let hear = |by: Option<crate::borrow::Backing>| one_word.set(one_word.get() || by == Some(crate::borrow::Backing::OneWord));
    for (i, _, _) in &list {
        let v = ps.input(*i);
        let (value, script) = v.coin.clone().ok_or(format!("input {i} doesn't carry its previous transaction"))?;
        let elsewhere = others.iter().find(|c| in_blocks(node, c, &v.prevout, &script, value)).map(|c| c.name);
        let there = on_chain(node, chain, &v.prevout, &script, value);
        let level = coin_level(*i, chain.name, elsewhere, there, ps.previous(*i).as_ref(), &mine, |op| {
            let by = backed(node, chain, op);
            hear(by);
            coin_of(node, chain, op).filter(|(s, v)| by != Some(crate::borrow::Backing::Disputed) && !others.iter().any(|c| in_blocks(node, c, op, s, *v)))
        })?;
        unsent |= level == "yellow";
        let by = backed(node, chain, &v.prevout);
        hear(by);
        checks.push((*i, level_backed(*i, chain.name, level, by)?));
    }
    let caution = if unsent || one_word.get() {
        let unsent = unsent.then_some("This spends a transaction of yours that isn't on the network yet: it counts only once that one is sent.");
        let word = one_word.get().then(|| format!("Only one arcade vouches that every coin here is a {0} coin. If it is wrong, your signature could move a coin of another chain. Sign only if you trust this site.", chain.name));
        json!({"level": "yellow", "note": unsent.map(String::from).into_iter().chain(word).collect::<Vec<_>>().join(" ")})
    } else {
        json!({"level": "green", "note": format!("Every coin you sign is an unspent {} coin here.", chain.name)})
    };
    let signed: Vec<usize> = list.iter().map(|(i, _, _)| *i).collect();
    // A SINGLE|ANYONECANPAY signature holds its own input and the output at the same place, nothing else: whoever has it
    // can put them in another transaction. Only those outputs count as coming back (`plan`: all of them or none).
    let listing = list.iter().any(|(_, h, _)| *h == arcade_wallet::legacy::SINGLE_ANYONECANPAY);
    let held = |n: usize| !listing || signed.contains(&n);
    let caution = if listing { listing_caution(caution, &ps, &signed, &mine, crate::explorer::unit(chain)) } else { caution };
    // Signed coins that carry an inscription (this arcade's ord index, else the mesh's).
    let coins: Vec<arcade_wallet::tx::Utxo> = signed.iter().filter_map(|i| ps.input(*i).coin.map(|(value, script)| arcade_wallet::tx::Utxo { outpoint: ps.input(*i).prevout, value, script })).collect();
    // What it says besides its payments (a ledger message, say): refused when that is this wallet's and can't be read.
    let mut says = crate::txsays::read(node, chain, &ps, &mine, list.iter().any(|(_, h, _)| *h != arcade_wallet::legacy::ALL))?;
    if listing {
        says.extend(crate::txsays::listing(node, chain, &mine));
    } else {
        // Every signature must leave the inputs open for the site to change them.
        let open = list.iter().all(|(_, h, _)| *h == arcade_wallet::legacy::ALL_ANYONECANPAY);
        says.extend(crate::txsays::landing(node, chain, &ps, &signed, &mine, open));
    }
    let free: Vec<arcade_chain::OutPoint> = crate::ordsafe::ord_free(node, chain, coins.clone()).into_iter().map(|u| u.outpoint).collect();
    let inputs: Vec<Value> = (0..ps.inputs.len())
        .map(|i| {
            let v = ps.input(i);
            let sign = list.iter().find(|(x, _, _)| *x == i);
            json!({"index": i, "coin": format!("{}:{}", v.prevout.txid, v.prevout.vout), "value": v.coin.as_ref().map(|c| c.0),
                   "from": v.coin.as_ref().and_then(|c| arcade_ledger::address::address_of(&c.1, chain)),
                   "mine": v.coin.as_ref().is_some_and(|c| c.1 == mine), "sign": sign.is_some(), "hash_type": sign.map(|(_, h, _)| hash_name(*h)),
                   "reveal": sign.is_some_and(|(_, _, r)| *r), "inscription": sign.is_some() && !free.contains(&v.prevout),
                   "check": checks.iter().find(|(x, _)| *x == i).map(|(_, l)| *l)})
        })
        .collect();
    let outputs: Vec<Value> = ps.tx.outputs.iter().enumerate().map(|(n, o)| {
        json!({"index": n, "value": o.value, "to": arcade_ledger::address::address_of(&o.script_pubkey, chain).unwrap_or_else(|| if o.script_pubkey.first() == Some(&0x6a) { "data (OP_RETURN)".into() } else { format!("script {}", hex::encode(&o.script_pubkey)) }), "mine": o.script_pubkey == mine, "held": held(n)})
    }).collect();
    let known: Option<u64> = (0..ps.inputs.len()).map(|i| ps.input(i).coin.map(|c| c.0)).sum();
    let out_total: u64 = ps.tx.outputs.iter().map(|o| o.value).sum();
    let from_you: u64 = coins.iter().map(|c| c.value).sum();
    let to_you: u64 = ps.tx.outputs.iter().enumerate().filter(|(n, o)| o.script_pubkey == mine && held(*n)).map(|(_, o)| o.value).sum();
    let mut v = json!({});
    v["kind"] = json!("psbt");
    v["chain"] = json!(chain.key);
    v["unit"] = json!(crate::explorer::unit(chain));
    if let Some(l) = req["label"].as_str().map(|l| l.chars().take(120).collect::<String>()).filter(|l| !l.trim().is_empty()) {
        v["label"] = json!(l);
    }
    v["inputs"] = json!(inputs);
    v["outputs"] = json!(outputs);
    v["fee"] = json!(known.filter(|_| !listing).and_then(|k| k.checked_sub(out_total)));
    v["listing"] = json!(listing);
    v["from_you"] = json!(from_you);
    v["to_you"] = json!(to_you);
    v["inscriptions"] = json!(inputs.iter().filter(|x| x["inscription"] == true).count());
    v["reveals"] = json!(inputs.iter().filter(|x| x["reveal"] == true).count());
    v["finalize"] = json!(req["finalize"] == true || req["autoFinalize"] == true);
    v["caution"] = caution;
    v["says"] = json!(says);
    Ok(v)
}

/// The caution on a card whose signatures hold one output each: yellow when each of them pays this wallet, red when one
/// doesn't (its coin can go for nothing, whatever else the request shows). A worse caution already there stays, after it.
fn listing_caution(was: Value, ps: &Psbt, signed: &[usize], mine: &[u8], unit: &str) -> Value {
    let amount = |v: u64| format!("{} {unit}", arcade_ledger::amount::trimmed8(v));
    let paid = |n: &usize| ps.tx.outputs.get(*n).filter(|o| o.script_pubkey == mine).map(|o| o.value);
    let unpaid = signed.iter().filter(|n| paid(n).is_none()).count();
    let (level, note) = if unpaid > 0 {
        ("red", format!("Whoever holds this signature can take {} and pay you nothing: only the output beside each signed coin is held by it, and that one doesn't pay you. Everything else shown can be changed.", if unpaid == 1 { "your coin".to_string() } else { format!("{unpaid} of your coins") }))
    } else {
        ("yellow", format!("This is a listing: you are sure of {} for what you sign, and everything else shown can be changed after you sign.", amount(signed.iter().filter_map(paid).sum())))
    };
    let old = was["note"].as_str().filter(|_| was["level"] != "green").map(|n| format!(" {n}")).unwrap_or_default();
    json!({"level": if was["level"] == "red" { "red" } else { level }, "note": note + &old})
}

/// id.sign_pending: what paired websites are asking this app to sign, each with what it does.
pub fn pending() -> R {
    let t = now();
    let mut pend = PENDING.lock().unwrap();
    pend.retain(|x| x.at + PENDING_SECONDS > t);
    Ok(json!(pend.iter().map(|x| { let mut v = x.preview.clone(); v["id"] = json!(x.id); v["at"] = json!(x.at); v }).collect::<Vec<_>>()))
}

/// id.sign_decide: sign a pending request (ok) or say no, and answer the website.
pub fn decide(node: &Node, id: &str, ok: bool) -> R {
    let x = {
        let mut pend = PENDING.lock().unwrap();
        let at = pend.iter().position(|x| x.id == id.trim()).ok_or("that request isn't waiting any more")?;
        pend.remove(at)
    };
    let p = pairings(node).into_iter().find(|p| p["id"] == x.pairing.as_str()).ok_or("that site isn't paired any more")?;
    if !ok {
        answer(&p, &json!({"id": x.asked, "ok": false, "error": "declined in the ARCADE app"}))?;
        return Ok(json!({"ok": true, "declined": true}));
    }
    // No key to sign with (the wallet is locked, say): the request stays waiting, to approve again once it's open.
    let (k, _) = match keys(node) {
        Ok(k) => k,
        Err(e) => {
            PENDING.lock().unwrap().push(x);
            return Err(e);
        }
    };
    let wrong = |what: &str| format!("{} is paired with another account ({what}): switch to it in the ARCADE app", p["host"].as_str().unwrap_or("this site"));
    let paired_home = p["home"]["address"].as_str().filter(|_| p["home"]["chain"].as_str() == Some(k.home_chain.key));
    // Every address the site was handed must still be this account's there.
    let handed_ok = p["chains"].as_object().into_iter().flatten().all(|(c, e)| match chain_named(c) {
        Some(cp) => k.on(cp).is_ok_and(|key| Some(key.2.as_str()) == e["address"].as_str()),
        None => true,
    });
    if k.doge.2 != p["address"].as_str().unwrap_or("") || paired_home.is_some_and(|a| a != k.home.2) || !handed_ok {
        let e = wrong(p["address"].as_str().unwrap_or(""));
        PENDING.lock().unwrap().push(x);
        return Err(e);
    }
    let home = k.home_chain;
    let mut handed: Option<serde_json::Map<String, Value>> = None;
    let signed: R = match x.req["type"].as_str().unwrap_or("") {
        "message" => signer_of(&x.req, home).and_then(|c| {
            let key = k.on(c)?;
            let (text, prefix, form) = message_form(&p, &x.req, c, home, x.req["message"].as_str().unwrap_or(""))?;
            Ok(json!({"id": x.asked, "ok": true, "signature": arcade_wallet::keys::signmessage(&key.0, prefix, &text), "address": key.2,
                      "chain": c.key, "prefix": prefix, "signed": text, "form": form}))
        }),
        "addresses" => {
            let list: Vec<String> = x.req["chains"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(|c| c.trim().to_lowercase())).collect();
            let (ok, _) = named_chains(&list);
            ok.iter()
                .map(|c| k.on(c).map(|key| (c.key.to_string(), chain_entry(c, &key))))
                .collect::<Result<serde_json::Map<String, Value>, String>>()
                .map(|m| {
                    handed = Some(m.clone());
                    json!({"id": x.asked, "ok": true, "chains": m})
                })
        }
        "psbts" => batch_signer(&x.req, home).and_then(|c| {
            let key = k.on(c)?;
            x.req["psbts"].as_array().cloned().unwrap_or_default().iter().map(|r| sign_one(c, r, &key.0, &key.1)).collect::<Result<Vec<_>, _>>().map(|s| json!({"id": x.asked, "ok": true, "chain": c.key, "results": s}))
        }),
        _ => signer_of(&x.req, home).and_then(|c| {
            let key = k.on(c)?;
            sign_one(c, &x.req, &key.0, &key.1).map(|mut o| {
                o["id"] = json!(x.asked);
                o["ok"] = json!(true);
                o["chain"] = json!(c.key);
                o
            })
        }),
    };
    // A yes that can't be signed (a check refused it at signing): the site hears why now, instead of waiting until it gives up.
    let out = match signed {
        Ok(o) => o,
        Err(e) => {
            let _ = answer(&p, &json!({"id": x.asked, "ok": false, "error": format!("the ARCADE app couldn't sign this: {e}")}));
            return Err(e);
        }
    };
    answer(&p, &out)?;
    let mut p2 = p.clone();
    p2["last"] = json!(now());
    for (c, e) in handed.unwrap_or_default() {
        if !p2["chains"].is_object() {
            p2["chains"] = json!({});
        }
        p2["chains"][c] = json!({"address": e["address"]});
    }
    let _ = save(node, &p2);
    Ok(json!({"ok": true, "signed": true, "site": p["host"]}))
}

/// Sign one PSBT request, over coins of `chain`: {psbtHex, txHex when it is complete}.
fn sign_one(chain: &ChainParams, req: &Value, key: &arcade_wallet::secp256k1::SecretKey, pubkey: &[u8; 33]) -> R {
    let mut ps = Psbt::parse(&psbt::decode_text(req["psbt"].as_str().unwrap_or(""))?)?;
    ps.prefix = arcade_wallet::legacy::prefix(chain);
    let mine = psbt::p2pkh(pubkey);
    let finalize = req["finalize"] == true || req["autoFinalize"] == true;
    for (i, h, reveal) in plan(&ps, req, &mine)? {
        if reveal {
            // Never finalized: the site builds the reveal's scriptSig (envelope, signature, key, lock).
            ps.sign_reveal(i, key, pubkey, h)?;
        } else {
            ps.sign_input(i, key, pubkey, h, finalize)?;
        }
    }
    let mut o = json!({"psbtHex": hex::encode(ps.serialize())});
    if let Some(t) = ps.extract() {
        o["txHex"] = json!(hex::encode(t));
    }
    Ok(o)
}

/// At boot: read paired sites' boxes when any site is paired.
pub fn boot(node: &Arc<Node>) {
    if !pairings(node).is_empty() {
        start(node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_keep_order_take_once_and_refuse_bad_names() {
        let b = "00112233445566778899aabbccddeeff";
        box_put(b, "one").unwrap();
        box_put(b, "two").unwrap();
        assert_eq!(box_take(b).unwrap()["msgs"], json!(["one", "two"]));
        assert_eq!(box_take(b).unwrap()["msgs"], json!([]));
        assert!(box_put("nothex", "x").is_err());
        assert!(box_put(b, &"x".repeat(MSG_MOST + 1)).is_err());
        for _ in 0..BOX_MOST_MSGS {
            box_put(b, "m").unwrap();
        }
        assert!(box_put(b, "m").is_err(), "a full box says so");
        box_take(b).unwrap();
    }

    #[test]
    fn both_ends_derive_the_same_boxes_and_open_each_others_messages() {
        let page = x25519_dalek::StaticSecret::random_from_rng(rand_core::OsRng);
        let ppk = *x25519_dalek::PublicKey::from(&page).as_bytes();
        let app = x25519_dalek::StaticSecret::random_from_rng(rand_core::OsRng);
        let apk = *x25519_dalek::PublicKey::from(&app).as_bytes();
        let k_app = pair_key(app.diffie_hellman(&x25519_dalek::PublicKey::from(ppk)).as_bytes(), &apk, &ppk);
        let k_page = pair_key(page.diffie_hellman(&x25519_dalek::PublicKey::from(apk)).as_bytes(), &apk, &ppk);
        assert_eq!(k_app, k_page);
        assert_ne!(derive(&k_app, "req"), derive(&k_app, "res"));
        let s = seal(&k_app, &json!({"id": "1", "type": "message", "message": "hi"})).unwrap();
        assert_eq!(open(&k_page, &s).unwrap()["message"], "hi");
        assert!(open(&[0u8; 32], &s).is_err());
        let code = format!("arcadesign://dogenames.example/{}?k={}&a=https://arcade.example", "ab".repeat(16), hex::encode(ppk));
        let c = parse_pair(&code).unwrap();
        assert_eq!((c.host.as_str(), c.base.as_str()), ("dogenames.example", "https://arcade.example"));
        assert!(parse_pair("arcadelink://x/y?k=z").is_err());
    }

    // ---- the home key (ARCADE Git #23) ----

    const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    fn arctest() -> &'static ChainParams {
        arcade_arc::store::chain_params(&arcade_arc::params::TESTNET, &arcade_chain::Hash256::default())
    }

    #[test]
    fn the_hello_names_the_home_key_beside_the_dogecoin_one() {
        let k = keys_of(WORDS, arctest(), arcade_app::Paths::Shared).unwrap();
        let h = hello(&k, &Some("alice".into()), &[]).unwrap();
        let seed = arcade_wallet::keys::seed_from_phrase(WORDS).unwrap();
        let at = |coin: u32, ver: u8| {
            let x = arcade_wallet::keys::tag_key(&seed[..], coin, 0).unwrap();
            (arcade_wallet::keys::p2pkh_address(&x.public(), ver), hex::encode(x.public().serialize()))
        };
        // The Dogecoin fields are as before (pages made before the home key read them).
        assert_eq!((h["address"].as_str().unwrap(), h["pubkey"].as_str().unwrap()), (at(3, 0x1e).0.as_str(), at(3, 0x1e).1.as_str()));
        assert_eq!(h["chain"], "doge");
        assert_eq!(h["tag"], "alice");
        assert!(h["address"].as_str().unwrap().starts_with('D'));
        // The home key: m/44'/1'/0'/0/0 on ARCADE testnet, its own address form.
        assert_eq!(h["home"]["chain"], "arctest");
        assert_eq!((h["home"]["address"].as_str().unwrap(), h["home"]["pubkey"].as_str().unwrap()), (at(1, 0x53).0.as_str(), at(1, 0x53).1.as_str()));
        assert_ne!(h["home"]["pubkey"], h["pubkey"]);
        // On a mainnet home (coin type 3) the home key is the Dogecoin key in the home chain's form.
        let main = arcade_arc::store::chain_params(&arcade_arc::params::MAINNET, &arcade_chain::Hash256::default());
        let m = keys_of(WORDS, main, arcade_app::Paths::Shared).unwrap();
        assert_eq!(m.home.1, m.doge.1);
        assert_eq!(m.home.2, at(3, 0x17).0);
    }

    #[test]
    fn a_request_names_its_chain_and_unknown_chains_are_refused() {
        let home = arctest();
        let s = |r: Value| signer_of(&r, home).map(|c| c.key);
        assert_eq!(s(json!({"type": "message"})).unwrap(), "doge", "nothing named: Dogecoin, as before");
        assert_eq!(s(json!({"key": "home"})).unwrap(), "arctest");
        assert_eq!(s(json!({"key": "doge"})).unwrap(), "doge");
        assert_eq!(s(json!({"chain": "arctest"})).unwrap(), "arctest");
        assert_eq!(s(json!({"chain": "ARCTEST", "key": "home"})).unwrap(), "arctest");
        assert_eq!(s(json!({"chain": "doge"})).unwrap(), "doge");
        // Every chain this wallet has keys for signs with its own key.
        for c in ["dgbtest", "dgb", "ltc", "ltctest", "peptest", "pep", "btc", "bel", "lky", "jkc", "shic", "flop"] {
            assert_eq!(s(json!({"chain": c})).unwrap(), c);
        }
        for bad in [json!({"chain": "nope"}), json!({"chain": "kot"}), json!({"chain": "wjk"}), json!({"key": "other"}), json!({"key": "home", "chain": "doge"}),
                    json!({"key": "doge", "chain": "arctest"}), json!({"key": "doge", "chain": "dgb"})] {
            assert!(s(bad.clone()).is_err(), "{bad}");
        }
        // A batch is on one chain: the request's, or every item's the same.
        let b = |r: Value| batch_signer(&r, home).map(|c| c.key);
        assert_eq!(b(json!({"chain": "arctest", "psbts": [{}, {}]})).unwrap(), "arctest");
        assert_eq!(b(json!({"chain": "dgbtest", "psbts": [{}, {"chain": "dgbtest"}]})).unwrap(), "dgbtest");
        assert_eq!(b(json!({"psbts": [{"chain": "arctest"}, {"chain": "arctest"}]})).unwrap_err(), "psbts: one chain per request");
        assert!(b(json!({"chain": "arctest", "psbts": [{}, {"chain": "doge"}]})).is_err());
        assert!(b(json!({"chain": "ltc", "psbts": [{}, {"chain": "dgb"}]})).is_err());
    }

    #[test]
    fn each_chain_signs_with_its_wallet_key_and_the_hello_hands_over_what_was_asked() {
        use arcade_chain::params::{DIGIBYTE_TEST, LITECOIN_MAIN};
        let seed = arcade_wallet::keys::seed_from_phrase(WORDS).unwrap();
        for paths in [arcade_app::Paths::Shared, arcade_app::Paths::Standard] {
            let k = keys_of(WORDS, arctest(), paths).unwrap();
            for c in [&DIGIBYTE_TEST, &LITECOIN_MAIN, &DOGECOIN_MAIN] {
                // The Wallet tab's key: tag slot 0 on the chain's own path, legacy address.
                let x = arcade_wallet::keys::tag_key(&seed[..], arcade_wallet::keys::coin_type(c, paths), 0).unwrap();
                let key = k.on(c).unwrap();
                assert_eq!(key.1, x.public().serialize());
                assert_eq!(key.2, arcade_wallet::keys::p2pkh_address(&x.public(), c.p2pkh_version));
            }
            assert_eq!(k.on(arctest()).unwrap().2, k.home.2);
        }
        let k = keys_of(WORDS, arctest(), arcade_app::Paths::Shared).unwrap();
        let h = hello(&k, &None, &[&DIGIBYTE_TEST]).unwrap();
        assert_eq!(h["chains"]["dgbtest"]["address"].as_str().unwrap(), k.on(&DIGIBYTE_TEST).unwrap().2);
        assert_eq!(h["chains"]["dgbtest"]["prefix"], "DigiByte Signed Message:\n");
        assert_eq!(h["chains"].as_object().unwrap().len(), 1, "only what was asked for");
        assert!(h["signs"].as_array().unwrap().iter().any(|c| c == "ltc"));
        assert!(!h["signs"].as_array().unwrap().iter().any(|c| c == "kot" || c == "wjk"));
        // The old fields stay for old sites.
        assert_eq!(h["chain"], "doge");
        assert!(h["home"]["address"].is_string());
    }

    #[test]
    fn a_pair_code_may_ask_for_chains_and_v2() {
        let k = hex::encode([5u8; 32]);
        let code = format!("arcadesign://shop.example/{}?k={k}&c=dgbtest,ltc,DGBTEST&v=2&a=https://arcade.example", "ab".repeat(16));
        let c = parse_pair(&code).unwrap();
        assert_eq!(c.chains, vec!["dgbtest".to_string(), "ltc".to_string()]);
        assert_eq!((c.v, c.base.as_str(), c.host.as_str()), (2, "https://arcade.example", "shop.example"));
        let old = parse_pair(&format!("arcadesign://shop.example/{}?k={k}", "ab".repeat(16))).unwrap();
        assert_eq!((old.v, old.chains.len()), (1, 0));
        assert!(parse_pair(&format!("arcadesign://shop.example/{}?k={k}&v=9", "ab".repeat(16))).is_err());
        assert!(parse_pair(&format!("arcadesign://shop.example/{}?k={k}&c=a.b", "ab".repeat(16))).is_err());
        let (ok, unknown) = named_chains(&["dgbtest".into(), "kot".into(), "zzz".into(), "dgbtest".into()]);
        assert_eq!(ok.iter().map(|p| p.key).collect::<Vec<_>>(), vec!["dgbtest"]);
        assert_eq!(unknown, vec!["kot".to_string(), "zzz".to_string()]);
    }

    #[test]
    fn a_message_is_bound_to_its_chain_and_site_unless_legacy() {
        use arcade_chain::params::{DIGIBYTE_TEST, LITECOIN_MAIN};
        let home = arctest();
        let k = keys_of(WORDS, home, arcade_app::Paths::Shared).unwrap();
        let new_site = json!({"host": "shop.example", "v": 2});
        let old_site = json!({"host": "old.example"});
        let req = json!({"type": "message", "message": "nonce 42"});
        // A new site: bound, with the chain's own prefix.
        let (text, prefix, form) = message_form(&new_site, &req, &DIGIBYTE_TEST, home, "nonce 42").unwrap();
        assert_eq!(form, "bound");
        assert_eq!(text, "ARCADE ID signed message\nsite: shop.example\nchain: dgbtest\n\nnonce 42");
        assert_eq!(prefix, "DigiByte Signed Message:\n");
        let key = k.on(&DIGIBYTE_TEST).unwrap();
        let sig = arcade_wallet::keys::signmessage(&key.0, prefix, &text);
        assert!(arcade_wallet::keys::verifymessage(&key.2, &sig, prefix, &text));
        assert!(!arcade_wallet::keys::verifymessage(&key.2, &sig, prefix, "nonce 42"), "not the bare message");
        let (other_site, ..) = message_form(&json!({"host": "evil.example", "v": 2}), &req, &DIGIBYTE_TEST, home, "nonce 42").unwrap();
        assert!(!arcade_wallet::keys::verifymessage(&key.2, &sig, prefix, &other_site), "not another site's");
        let (other_chain, p2, _) = message_form(&new_site, &req, &LITECOIN_MAIN, home, "nonce 42").unwrap();
        assert_ne!(other_chain, text);
        assert_eq!(p2, "Litecoin Signed Message:\n");
        // A chain whose prefix this app doesn't know: ARCADE's, still bound.
        let (_, p3, f3) = message_form(&new_site, &req, &arcade_chain::params::BELLSCOIN_MAIN, home, "x").unwrap();
        assert_eq!((p3, f3), (crate::siteid::ARCADE_MAGIC, "bound"));
        // Old sites keep the old form for Dogecoin and the home key; marked.
        assert_eq!(message_form(&old_site, &req, &DOGECOIN_MAIN, home, "nonce 42").unwrap(), ("nonce 42".into(), "Dogecoin Signed Message:\n", "legacy-old-site"));
        assert_eq!(message_form(&old_site, &req, home, home, "nonce 42").unwrap(), ("nonce 42".into(), crate::siteid::ARCADE_MAGIC, "legacy-old-site"));
        // An old site naming a new chain is bound; v: 2 on a request binds; legacy only when asked.
        assert_eq!(message_form(&old_site, &req, &DIGIBYTE_TEST, home, "n").unwrap().2, "bound");
        assert_eq!(message_form(&old_site, &json!({"v": 2}), &DOGECOIN_MAIN, home, "n").unwrap().2, "bound");
        assert_eq!(message_form(&new_site, &json!({"legacy": true}), &DIGIBYTE_TEST, home, "n").unwrap(), ("n".into(), "DigiByte Signed Message:\n", "legacy"));
    }

    #[test]
    fn a_legacy_message_can_not_pass_for_a_bound_one() {
        use arcade_chain::params::DIGIBYTE_MAIN;
        let home = arctest();
        let evil = json!({"host": "evil.example", "v": 2});
        let old_evil = json!({"host": "evil.example"});
        // What good.example's verifier checks for a sign-in on DigiByte:
        let (good, prefix, _) = message_form(&json!({"host": "good.example", "v": 2}), &json!({}), &DIGIBYTE_MAIN, home, "nonce 42").unwrap();
        // evil.example asks for exactly that text in the old form (the same prefix and key would sign it): refused,
        // whether it says legacy or is an old site on Dogecoin or the home key.
        assert_eq!(prefix, prefix_of(&DIGIBYTE_MAIN));
        let e = message_form(&evil, &json!({"legacy": true}), &DIGIBYTE_MAIN, home, &good).unwrap_err();
        assert!(e.contains("never signed in the old form"), "{e}");
        assert!(message_form(&old_evil, &json!({}), &DOGECOIN_MAIN, home, &good).is_err());
        assert!(message_form(&old_evil, &json!({}), home, home, &good).is_err());
        // Near copies a careless verifier might take, too.
        assert!(message_form(&evil, &json!({"legacy": true}), &DIGIBYTE_MAIN, home, &format!("\n {good}")).is_err());
        assert!(message_form(&evil, &json!({"legacy": true}), &DIGIBYTE_MAIN, home, &good.to_lowercase()).is_err());
        // Asked for bound, the same text is only wrapped again: evil.example's own site stays in what is signed.
        let (wrapped, _, form) = message_form(&evil, &json!({}), &DIGIBYTE_MAIN, home, &good).unwrap();
        assert_eq!(form, "bound");
        assert!(wrapped.starts_with("ARCADE ID signed message\nsite: evil.example\nchain: dgb\n\n") && wrapped != good);
        // An ordinary legacy message still signs, also one that merely mentions the words, or isn't on a char boundary.
        assert!(message_form(&evil, &json!({"legacy": true}), &DIGIBYTE_MAIN, home, "Sign in to evil: ARCADE ID signed message").is_ok());
        assert!(message_form(&evil, &json!({"legacy": true}), &DIGIBYTE_MAIN, home, "ARCADE ID signed messag\u{e9}\u{e9}").is_ok());
    }

    #[test]
    fn a_psbt_on_a_chain_this_arcade_can_not_read_is_refused() {
        use arcade_chain::params::DIGIBYTE_TEST;
        let t = crate::sitesvc::tests::setup();
        let k = keys_of(WORDS, t.p, arcade_app::Paths::Shared).unwrap();
        let key = k.on(&DIGIBYTE_TEST).unwrap();
        let mine = psbt::p2pkh(&key.1);
        let prev = tx_bytes(&[([1u8; 32], 0, &[])], &[(100_000_000, mine.clone())]);
        let ptxid = arcade_chain::Tx::parse(&prev).unwrap().txid.0;
        let unsigned = tx_bytes(&[(ptxid, 0, &[])], &[(90_000_000, mine.clone())]);
        let mut b = b"psbt\xff".to_vec();
        kv(&mut b, &[0x00], &unsigned);
        b.push(0);
        kv(&mut b, &[0x00], &prev);
        b.push(0);
        b.push(0);
        let pairing = json!({"host": "shop.example", "v": 2, "address": k.doge.2, "chains": {"dgbtest": {"address": key.2}}, "home": {"chain": t.p.key, "address": k.home.2}});
        // The key itself would sign it (the same key holds coins on every test chain)...
        assert!(sign_one(&DOGECOIN_MAIN, &req(&b, None), &key.0, &key.1).is_ok());
        // ...so a chain not kept or borrowed here is refused before a card is made, in words a person can act on.
        let e = psbt_preview(&t.node, &pairing, &req(&b, None), &DIGIBYTE_TEST).unwrap_err();
        assert!(e.contains("doesn't keep or borrow DigiByte testnet") && e.contains("Chains tab"), "{e}");
        let batch = json!({"type": "psbts", "chain": "dgbtest", "psbts": [req(&b, None)]});
        assert_eq!(preview(&t.node, &pairing, &batch).unwrap_err(), e);
        let mut one = req(&b, None);
        one["type"] = json!("psbt");
        one["chain"] = json!("dgbtest");
        assert_eq!(preview(&t.node, &pairing, &one).unwrap_err(), e);
        // The same of Dogecoin, which a request that names no chain means.
        let mut unnamed = req(&b, None);
        unnamed["type"] = json!("psbt");
        let e = preview(&t.node, &json!({"host": "shop.example", "address": k.doge.2}), &{
            let doge = psbt::p2pkh(&k.doge.1);
            let prev = tx_bytes(&[([1u8; 32], 0, &[])], &[(500_000_000, doge.clone())]);
            let id = arcade_chain::Tx::parse(&prev).unwrap().txid.0;
            let mut b = b"psbt\xff".to_vec();
            kv(&mut b, &[0x00], &tx_bytes(&[(id, 0, &[])], &[(490_000_000, doge)]));
            b.push(0);
            kv(&mut b, &[0x00], &prev);
            b.push(0);
            b.push(0);
            unnamed["psbt"] = req(&b, None)["psbt"].clone();
            unnamed
        }).unwrap_err();
        assert!(e.contains("doesn't keep or borrow Dogecoin"), "{e}");
        // The home chain is read here: the same PSBT gets as far as the coin check (the coin isn't one of its coins).
        let e = psbt_preview(&t.node, &pairing, &req(&b, None), t.p).unwrap_err();
        assert!(!e.contains("doesn't keep or borrow"), "{e}");
    }

    /// A listing signature holds one output: a card counts only that one as coming back, whatever else the request
    /// shows as paying this wallet, and says so.
    #[test]
    fn a_listing_card_counts_only_what_its_signature_holds() {
        let t = crate::sitesvc::tests::setup();
        let k = keys_of(WORDS, t.p, arcade_app::Paths::Shared).unwrap();
        // On the arcade's own chain, with the coins in a block: a coin it can't look up is refused before any of this.
        let mine = psbt::p2pkh(&k.home.1);
        let site = psbt::p2pkh(&[2u8; 33]);
        let prev = {
            use crate::sitesvc::tests::{block, p2pkh, tx};
            let fund = tx(&[(t.spend.txid, 0)], &[(100_000_000_000, mine.clone()), (200_000_000_000, site.clone())], 0);
            let tip = t.node.chain.tip(t.p.chain_no).unwrap().unwrap();
            t.node.chain.connect_blocks(t.p, &[block(tip.hash, vec![tx(&[], &[(5000, p2pkh(3))], 4), fund.clone()], 4)]).unwrap();
            fund.raw.to_vec()
        };
        let ptxid = arcade_chain::Tx::parse(&prev).unwrap().txid.0;
        let psbt = |outs: &[(u64, Vec<u8>)]| {
            let mut b = b"psbt\xff".to_vec();
            kv(&mut b, &[0x00], &tx_bytes(&[(ptxid, 0, &[]), (ptxid, 1, &[])], outs));
            b.push(0);
            for _ in 0..2 {
                kv(&mut b, &[0x00], &prev);
                b.push(0);
            }
            for _ in outs {
                b.push(0);
            }
            b
        };
        let pairing = json!({"host": "shop.example", "v": 2, "address": k.doge.2, "home": {"chain": t.p.key, "address": k.home.2}});
        let card = |b: &[u8], h: u32| psbt_preview(&t.node, &pairing, &req(b, Some(json!([{"inputIndex": 0, "sighashType": h}]))), t.p);
        // The site's own output beside the coin, a large one to this wallet further down.
        let b = psbt(&[(99_900_000_000, site.clone()), (199_900_000_000, mine.clone())]);
        let v = card(&b, 0x83).unwrap();
        assert_eq!((&v["from_you"], &v["to_you"], &v["fee"]), (&json!(100_000_000_000u64), &json!(0), &Value::Null), "{v}");
        assert_eq!(v["caution"]["level"], "red");
        assert!(v["caution"]["note"].as_str().unwrap().contains("pay you nothing"), "{v}");
        assert_eq!((&v["outputs"][0]["held"], &v["outputs"][1]["held"]), (&json!(true), &json!(false)));
        // Signed for the whole transaction, all of it counts.
        assert_eq!(card(&b, 1).unwrap()["to_you"], json!(199_900_000_000u64));
        // A real listing: the output beside the coin pays this wallet.
        let b = psbt(&[(150_000_000_000, mine.clone()), (1_000, site.clone())]);
        let v = card(&b, 0x83).unwrap();
        assert_eq!((&v["to_you"], &v["caution"]["level"]), (&json!(150_000_000_000u64), &json!("yellow")), "{v}");
        assert!(v["caution"]["note"].as_str().unwrap().contains(&format!("you are sure of 1500 {}", crate::explorer::unit(t.p))), "{v}");
        // Not together with another kind of signature, not twice, and not without an output beside it.
        let b = psbt(&[(1_000, mine.clone())]);
        let ps = Psbt::parse(&b).unwrap();
        for bad in [json!([{"inputIndex": 0, "sighashType": 0x83}, {"inputIndex": 1, "sighashType": 1}]), json!([{"inputIndex": 0}, {"inputIndex": 0}])] {
            assert!(plan(&ps, &req(&b, Some(bad)), &mine).is_err());
        }
        assert!(plan(&ps, &req(&b, Some(json!([{"inputIndex": 1, "sighashType": 0x83}]))), &site).unwrap_err().contains("no output beside it"));
        // In a batch each stands alone: one that costs isn't covered by one that pays.
        let cost = psbt(&[(99_900_000_000, site.clone())]);
        let gain = psbt(&[(299_000_000_000, mine.clone())]);
        let one = |b: &[u8]| req(b, Some(json!([{"inputIndex": 0, "sighashType": 1}])));
        let v = preview(&t.node, &pairing, &json!({"type": "psbts", "key": "home", "psbts": [one(&cost), one(&gain)]})).unwrap();
        assert_eq!((&v["to_you"], &v["alone"]), (&json!(299_000_000_000u64), &json!(100_000_000_000u64)), "{v}");
    }

    /// This wallet with one coin of 1000 on the arcade's own chain: its keys, its pairing and that coin's transaction.
    fn with_a_coin(t: &crate::sitesvc::tests::T) -> (Vec<u8>, Value, Vec<u8>) {
        use crate::sitesvc::tests::{block, p2pkh, tx};
        let k = keys_of(WORDS, t.p, arcade_app::Paths::Shared).unwrap();
        let mine = psbt::p2pkh(&k.home.1);
        let fund = tx(&[(t.spend.txid, 0)], &[(100_000_000_000, mine.clone())], 0);
        let tip = t.node.chain.tip(t.p.chain_no).unwrap().unwrap();
        t.node.chain.connect_blocks(t.p, &[block(tip.hash, vec![tx(&[], &[(5000, p2pkh(3))], 4), fund.clone()], 4)]).unwrap();
        (mine, json!({"host": "shop.example", "v": 2, "address": k.doge.2, "home": {"chain": t.p.key, "address": k.home.2}}), fund.raw.to_vec())
    }

    /// An unsigned transaction spending output 0 of `prev` to `outs`.
    fn spending(prev: &[u8], outs: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let mut b = b"psbt\xff".to_vec();
        kv(&mut b, &[0x00], &tx_bytes(&[(arcade_chain::Tx::parse(prev).unwrap().txid.0, 0, &[])], outs));
        b.push(0);
        kv(&mut b, &[0x00], prev);
        b.push(0);
        b.extend(outs.iter().map(|_| 0));
        b
    }

    /// An OP_RETURN output holding `data`.
    fn data(data: &[u8]) -> (u64, Vec<u8>) {
        let mut s = vec![0x6a];
        if data.len() > 75 {
            s.push(0x4c);
        }
        s.push(data.len() as u8);
        s.extend_from_slice(data);
        (0, s)
    }

    /// An Arcade ledger message in a transaction a site asks to sign is read out on the card: what it does, in red when it
    /// gives something away. One that can't be read isn't signed.
    #[test]
    fn a_ledger_message_is_read_out() {
        let t = crate::sitesvc::tests::setup();
        let (mine, pairing, prev) = with_a_coin(&t);
        let stranger = psbt::p2pkh(&[2u8; 33]);
        let to = arcade_ledger::address::address_of(&stranger, t.p).unwrap();
        let sign = |msg: Option<Vec<u8>>, h: u32| {
            let mut outs = vec![(99_000_000_000, mine.clone()), (1_000_000, stranger.clone())];
            outs.extend(msg.map(|m| data(&[&b"arcd"[..], &m].concat())));
            let named = json!([{"inputIndex": 0, "sighashType": h}]);
            preview(&t.node, &pairing, &json!({"type": "psbt", "key": "home", "psbt": hex::encode(spending(&prev, &outs)), "inputToSign": named}))
        };
        let words = |v: &Value, level: &str| v["says"].as_array().unwrap().iter().filter(|s| s["level"] == level).map(|s| s["text"].as_str().unwrap().to_string()).collect::<Vec<_>>().join(" | ");
        // An ordinary payment says nothing more.
        assert_eq!(sign(None, 1).unwrap()["says"], json!([]));
        // A name given away: to whom, in red; with the inputs left open too.
        let mut give = arcade_ledger::tags::claim_payload("alice");
        give[9] = arcade_ledger::tags::KIND_TRANSFER;
        for h in [1, 0x81] {
            let v = sign(Some(give.clone()), h).unwrap();
            let red = words(&v, "red");
            assert!(red.contains("Gives the name @alice away") && red.contains(&to), "{v}");
        }
        // The ledger's other form: a payment to its marker, and the message in a multisig output's keys.
        let me = arcade_ledger::address::address_of(&mine, t.p).unwrap();
        let mut outs = vec![(99_000_000_000, mine.clone()), (1_000_000, arcade_ledger::address::script_for_address(t.p, &arcade_ledger::extract::class_b_marker(t.p)).unwrap()), (1_000_000, stranger.clone())];
        for key in arcade_ledger::extract::class_b_keys(&give, &me) {
            outs.push((1_000_000, [&[0x51, 33][..], &[2; 33], &[33], &key, &[0x52, 0xae]].concat()));
        }
        for h in [1, 0x81] {
            let v = preview(&t.node, &pairing, &json!({"type": "psbt", "key": "home", "psbt": hex::encode(spending(&prev, &outs)), "inputToSign": [{"inputIndex": 0, "sighashType": h}]})).unwrap();
            let red = words(&v, "red");
            assert!(red.contains("Gives the name @alice away") && red.contains(&to), "{v}");
        }
        // Tokens: one kind, and all of them.
        let send = [&[0, 0, 0, 0][..], &7u32.to_be_bytes(), &500u64.to_be_bytes()].concat();
        let red = words(&sign(Some(send), 1).unwrap(), "red");
        assert!(red.contains("500 base units of token #7") && red.contains(&to), "{red}");
        assert!(words(&sign(Some(vec![0, 0, 0, 4, 1]), 1).unwrap(), "red").contains("ALL the tokens"));
        // A ledger inscription, and a name's deploy key inside a new one.
        let insc = arcade_wallet::tx::any_data(&[&b"INSC\x01\x02"[..], &[0xab; 32]].concat());
        assert!(words(&sign(Some(insc), 1).unwrap(), "red").contains(&"ab".repeat(32)));
        let body = br#"{"p":"deploy-key","name":"frog.arcade","key":"DStranger","op":"add"}"#;
        let stream = [&(body.len() as u32).to_be_bytes()[..], &[0; 32], &[10], b"text/plain", &[0, 0], body].concat();
        let chunk = arcade_wallet::tx::any_data(&[&b"INSC\x01\x01"[..], &[5; 8], &[0, 0], &(stream.len() as u16).to_be_bytes(), &stream].concat());
        let red = words(&sign(Some(chunk), 1).unwrap(), "red");
        assert!(red.contains("frog.arcade") && red.contains("DStranger"), "{red}");
        // A swap, from both sides when the inputs are left open.
        let swap = arcade_wallet::tx::any_data(&[&b"INSC\x01\x05\x01"[..], &[0xcd; 32], &[3], &5_000u64.to_be_bytes()].concat());
        assert_eq!(words(&sign(Some(swap.clone()), 1).unwrap(), "red").matches("you give").count(), 1);
        assert_eq!(words(&sign(Some(swap), 0x81).unwrap(), "red").matches("you give").count(), 2);
        // Social records are named without alarm.
        let post = arcade_msg::public::Post { channel: "main".into(), text: "gm".into(), ..Default::default() };
        let v = sign(Some(arcade_wallet::tx::any_data(&post.encode())), 1).unwrap();
        assert!(words(&v, "note").contains("Posts in your name in main: “gm”") && words(&v, "red").is_empty() && words(&v, "yellow").is_empty(), "{v}");
        // Not readable: not signed.
        for bad in [vec![0u8, 0, 0, 0, 1], vec![0, 0, 0, 2], vec![0, 0, 0, 200, b'I', b'N', b'S', b'C', 1, 99], vec![0]] {
            assert!(sign(Some(bad.clone()), 1).unwrap_err().contains("can't read"), "{bad:?}");
        }
        // In a batch, on its own card.
        let item = |m: Vec<u8>| json!({"psbt": hex::encode(spending(&prev, &[(99_000_000_000, mine.clone()), (1_000_000, stranger.clone()), data(&[&b"arcd"[..], &m].concat())]))});
        let v = preview(&t.node, &pairing, &json!({"type": "psbts", "key": "home", "psbts": [item(arcade_wallet::tx::any_data(&post.encode())), item(give)]})).unwrap();
        assert_eq!(v["says"].as_array().unwrap().len(), 1, "{v}");
        assert!(words(&v, "red").starts_with("Transaction 2: Gives the name @alice"), "{v}");
    }

    /// Which output a signed inscription goes to, and that it isn't settled while the site can add coins of its own.
    #[test]
    fn an_inscriptions_landing_is_said() {
        let t = crate::sitesvc::tests::setup();
        let (mine, _, prev) = with_a_coin(&t);
        let stranger = psbt::p2pkh(&[2u8; 33]);
        let coin = arcade_chain::Tx::parse(&prev).unwrap().txid.0;
        t.node.chain.add_indexer(t.p.chain_no, std::sync::Arc::new(arcade_ledger::ord::OrdIndexer::new(&[]))).unwrap();
        let key = arcade_store::KeyBuf::new().u16(t.p.chain_no).bytes(&coin).u32(0).u64(5_000).bytes(&[7u8; 36]).done();
        t.node.chain.store(t.p.chain_no).write(|w| w.put(arcade_ledger::ord::LOC, &key, &[])).unwrap();
        let land = |outs: &[(u64, Vec<u8>)], open: bool| crate::txsays::landing(&t.node, t.p, &Psbt::parse(&spending(&prev, outs)).unwrap(), &[0], &mine, open);
        // It sits 5,000 into the coin: in the second output here.
        let v = land(&[(5_000, stranger.clone()), (90_000_000_000, mine.clone())], false);
        assert!(v.len() == 1 && v[0]["level"] == "note" && v[0]["text"].as_str().unwrap().contains("output #1, your own"), "{v:?}");
        let v = land(&[(5_001, stranger.clone()), (90_000_000_000, mine.clone())], false);
        assert!(v[0]["level"] == "red" && v[0]["text"].as_str().unwrap().contains("output #0"), "{v:?}");
        let v = land(&[(4_000, mine.clone())], false);
        assert!(v[0]["level"] == "red" && v[0]["text"].as_str().unwrap().contains("the fee takes it"), "{v:?}");
        let v = land(&[(5_000, stranger), (90_000_000_000, mine.clone())], true);
        assert!(v[0]["level"] == "yellow" && v[0]["text"].as_str().unwrap().contains("isn't settled"), "{v:?}");
        assert!(v[1]["text"].as_str().unwrap().contains("the fee can change"), "{v:?}");
    }

    /// The same, of the other protocols that go by address or live in an output: Omni on Litecoin, data in an OP_RETURN.
    #[test]
    fn omni_and_other_data_are_read_out() {
        let t = crate::sitesvc::tests::setup();
        let ltc = arcade_chain::params::by_key("ltc").unwrap();
        let (_, _, prev) = with_a_coin(&t);
        let mine = arcade_chain::Tx::parse(&prev).unwrap().outputs[0].script_pubkey.clone();
        let stranger = psbt::p2pkh(&[2u8; 33]);
        let to = arcade_ledger::address::address_of(&stranger, ltc).unwrap();
        let read = |p: &'static ChainParams, extra: (u64, Vec<u8>)| {
            let b = spending(&prev, &[(1_000_000, stranger.clone()), (99_000_000_000, mine.clone()), extra]);
            crate::txsays::read(&t.node, p, &Psbt::parse(&b).unwrap(), &mine, false).map(|v| json!(v))
        };
        let omni = |b: &[u8]| data(&[&b"omni"[..], b].concat());
        let v = read(ltc, omni(&[&[0, 0, 0, 0][..], &31u32.to_be_bytes(), &700u64.to_be_bytes()].concat())).unwrap();
        assert_eq!(v[1]["level"], "red", "{v}");
        assert!(v[1]["text"].as_str().unwrap().contains("700 base units of Omni token #31") && v[1]["text"].as_str().unwrap().contains(&to), "{v}");
        assert!(read(ltc, omni(&[0, 0, 0, 4, 1])).unwrap()[1]["text"].as_str().unwrap().contains("ALL the Omni tokens"));
        assert!(read(ltc, omni(&[0, 0, 0, 99, 1])).unwrap_err().contains("not signed"));
        assert!(read(ltc, omni(&[0, 0, 0, 0, 1])).unwrap_err().contains("cut short"));
        // Elsewhere "omni" is only text; text is shown, and bytes nobody here reads are said to be that.
        assert_eq!(read(t.p, data(b"omni hello")).unwrap()[0], json!({"level": "note", "text": "Output #2 holds the text “omni hello”."}));
        assert_eq!(read(ltc, data(&[0xff, 0, 1])).unwrap()[0]["level"], "yellow");
        assert_eq!(read(ltc, (5, mine.clone())).unwrap(), json!([]));
    }

    /// A message of the first input's, when the site only names that coin (`witness_utxo`): the other side's, in yellow. One
    /// that goes by the largest payer stays this wallet's.
    #[test]
    fn a_message_of_the_other_sides_is_said_to_be_theirs() {
        let t = crate::sitesvc::tests::setup();
        let ltc = arcade_chain::params::by_key("ltc").unwrap();
        let (mine, _, prev) = with_a_coin(&t);
        let stranger = psbt::p2pkh(&[2u8; 33]);
        // Two inputs: theirs, its coin named as `named`, then this wallet's.
        let read = |p: &'static ChainParams, named: Option<&[u8]>, extra: &[(u64, Vec<u8>)]| {
            let outs = [&[(1_000_000, stranger.clone()), (99_000_000_000, mine.clone())][..], extra].concat();
            let mut b = b"psbt\xff".to_vec();
            kv(&mut b, &[0x00], &tx_bytes(&[([9; 32], 0, &[]), (arcade_chain::Tx::parse(&prev).unwrap().txid.0, 0, &[])], &outs));
            b.push(0);
            if let Some(s) = named {
                kv(&mut b, &[0x01], &[&900_000_000_000u64.to_le_bytes()[..], &[s.len() as u8], s].concat());
            }
            b.push(0);
            kv(&mut b, &[0x00], &prev);
            b.push(0);
            b.extend(outs.iter().map(|_| 0));
            json!(crate::txsays::read(&t.node, p, &Psbt::parse(&b).unwrap(), &mine, false).unwrap())
        };
        let mut give = arcade_ledger::tags::claim_payload("alice");
        give[9] = arcade_ledger::tags::KIND_TRANSFER;
        let ledger = [data(&[&b"arcd"[..], &give].concat())];
        let omni = [data(&[&b"omni\0\0\0\0"[..], &31u32.to_be_bytes(), &700u64.to_be_bytes()].concat())];
        for (p, msg) in [(t.p, &ledger), (ltc, &omni)] {
            let v = read(p, Some(&stranger), msg);
            assert!(v.as_array().unwrap().len() == 1 && v[0]["level"] == "yellow" && v[0]["text"].as_str().unwrap().contains("the other side's"), "{v}");
            // Not named, or named as this wallet's: read as its own.
            assert_eq!(read(p, None, msg)[1]["level"], "red");
            assert_eq!(read(p, Some(&mine), msg)[1]["level"], "red");
        }
        let me = arcade_ledger::address::address_of(&mine, t.p).unwrap();
        let mut b = vec![(1_000_000, arcade_ledger::address::script_for_address(t.p, &arcade_ledger::extract::class_b_marker(t.p)).unwrap())];
        b.extend(arcade_ledger::extract::class_b_keys(&give, &me).iter().map(|key| (1_000_000, [&[0x51, 33][..], &[2; 33], &[33], key, &[0x52, 0xae]].concat())));
        let v = read(t.p, Some(&stranger), &b);
        assert!(v[1]["level"] == "red" && v[1]["text"].as_str().unwrap().contains("@alice"), "{v}");
        // Data nobody here reads: a broken Dunes message, and a bare multisig without the ledger's marker.
        let doge = arcade_chain::params::by_key("doge").unwrap();
        for (extra, says) in [((0, vec![0x6a, 0x01, 0x44, 0x05, 0x01]), "looks like a Dunes message"), (b[1].clone(), "bare multisig")] {
            let v = read(doge, Some(&stranger), &[extra]);
            assert!(v.as_array().unwrap().len() == 1 && v[0]["level"] == "yellow" && v[0]["text"].as_str().unwrap().contains(says), "{v}");
        }
    }

    /// A listing's card says what else its address holds.
    #[test]
    fn a_listing_says_what_else_the_address_holds() {
        let t = crate::sitesvc::tests::setup();
        let (mine, _, _) = with_a_coin(&t);
        let v = crate::txsays::listing(&t.node, t.p, &mine).unwrap();
        assert!(v["level"] == "yellow" && v["text"].as_str().unwrap().contains("can't tell"), "no ledger to read yet: {v}");
        let _ = t.node.chain.add_indexer(t.p.chain_no, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        // Built from nothing, or a block behind: finding nothing there proves nothing. Only at the tip does it.
        let tip = t.node.chain.tip(t.p.chain_no).unwrap().unwrap().height;
        for at in [None, Some(tip - 1)] {
            t.node.chain.set_indexed_to(t.p.chain_no, "ledger.v1", at).unwrap();
            assert_eq!(crate::txsays::listing(&t.node, t.p, &mine).map(|v| v["level"].clone()), Some(json!("yellow")), "ledger read to {at:?}, chain at {tip}");
        }
        // Read to the tip, but the last block is from long ago: the chain itself may be behind.
        t.node.chain.set_indexed_to(t.p.chain_no, "ledger.v1", Some(tip)).unwrap();
        assert_eq!(crate::txsays::listing(&t.node, t.p, &mine).map(|v| v["level"].clone()), Some(json!("yellow")), "an old tip");
        // A chain whose blocks come whole (ARCADE's), then one whose headers come first.
        for (n, headers) in [(1, false), (2, true)] {
            use crate::sitesvc::tests::{block, p2pkh, tx};
            use arcade_chaindb::ChainDb;
            let c = t.p.chain_no;
            let last = t.node.chain.tip(c).unwrap().unwrap();
            let b = block(last.hash, vec![tx(&[], &[(5000, p2pkh(3))], 5 + n)], arcade_app::now() as u32);
            if headers {
                let work = ChainDb::child_work(&t.node.chain.header(c, &last.hash).unwrap().unwrap(), b.header.bits);
                let rec = arcade_chaindb::HeaderRec { b: 0, height: tip + n, status: 0, work, header: b.header, auxpow: Vec::new() };
                t.node.chain.put_headers(c, &[(b.hash(), rec)]).unwrap();
                assert_eq!(crate::txsays::listing(&t.node, t.p, &mine).map(|v| v["level"].clone()), Some(json!("yellow")), "its block isn't here yet");
            }
            t.node.chain.connect_blocks(t.p, &[b]).unwrap();
            t.node.chain.set_indexed_to(c, "ledger.v1", Some(tip + n)).unwrap();
            assert_eq!(crate::txsays::listing(&t.node, t.p, &mine), None, "nothing held on the arcade's own ledger ({n})");
            let read = |ready| crate::txsays::ledger_read_as(&t.node, t.p, ready);
            assert!(read(Some(true)) && !read(Some(false)), "the ARCADE chain at its tip, and behind the others ({n})");
        }
        let me = arcade_ledger::address::address_of(&mine, t.p).unwrap();
        let key = arcade_store::KeyBuf::new().u16(t.p.chain_no).bytes(me.as_bytes()).done();
        t.node.chain.store(t.p.chain_no).write(|w| w.put(arcade_ledger::index::TAG_BY_ADDRESS, &key, b"alice")).unwrap();
        let v = crate::txsays::listing(&t.node, t.p, &mine).unwrap();
        assert!(v["level"] == "red" && v["text"].as_str().unwrap().contains("@alice"), "{v}");
    }

    #[test]
    fn a_coin_is_signed_only_as_one_of_the_chain_shown() {
        use crate::sitesvc::tests::{p2pkh, tx};
        use arcade_chain::{Hash256, OutPoint};
        let mine = p2pkh(1);
        let own = OutPoint { txid: Hash256([7; 32]), vout: 0 };
        let coin = |op: &OutPoint| match op.txid.0[0] {
            7 => Some((p2pkh(1), 900u64)),
            8 => Some((p2pkh(2), 900)),
            _ => None,
        };
        let level = |elsewhere: Option<&str>, there: bool, prev: Option<&arcade_chain::Tx>| coin_level(0, "Dogecoin", elsewhere, there, prev, &mine, coin);
        assert_eq!(level(None, true, None), Ok("green"));
        assert!(level(None, false, None).unwrap_err().contains("isn't an unspent coin of Dogecoin"));
        // One of another chain: refused, whatever was said of it on this one.
        assert!(level(Some("Litecoin"), true, None).unwrap_err().contains("is a coin of Litecoin"));
        // A transaction still to be sent: only of this wallet's own coins of that chain.
        let out = [(800u64, p2pkh(1))];
        assert_eq!(level(None, false, Some(&tx(&[(own.txid, 0)], &out, 0))), Ok("yellow"));
        assert!(level(None, false, Some(&tx(&[(own.txid, 0), (Hash256([9; 32]), 0)], &out, 0))).is_err(), "one it doesn't know");
        assert!(level(None, false, Some(&tx(&[(Hash256([8; 32]), 0)], &out, 0))).is_err(), "someone else's");
        assert!(level(None, false, Some(&tx(&[], &out, 0))).is_err(), "a coinbase");
    }

    /// A coin of a borrowed chain that one arcade alone vouches for is signed with a yellow word; one lenders disagree
    /// about isn't signed.
    #[test]
    fn a_borrowed_coin_is_signed_as_it_is_backed() {
        use crate::borrow::Backing::{Disputed, OneWord, Settled};
        use arcade_chain::{Hash256, OutPoint};
        let t = crate::sitesvc::tests::setup();
        let p = arcade_chain::params::by_key("shic").unwrap();
        crate::borrow::put_state_for_test(&t.node, p.key, &json!({"floor": 5_000_000, "tip": 5_000_100}));
        let level = |n: u8, w: Value| {
            let op = OutPoint { txid: Hash256([n; 32]), vout: 0 };
            crate::borrow::put_row_for_test(&t.node, p.key, &op, &json!({"v": 900, "s": "51", "h": 1_000, "cb": false, "sp": null, "src": "scan", "w": w}));
            assert_eq!(backed(&t.node, p, &op), None, "its own copy, not borrowed: nothing to ask");
            crate::borrow::mark_for_test(p.key, true);
            let by = backed(&t.node, p, &op);
            crate::borrow::mark_for_test(p.key, false);
            (by, level_backed(0, p.name, "green", by))
        };
        assert_eq!(level(1, json!("hosts")), (Some(Settled), Ok("green")));
        assert_eq!(level(2, json!(null)), (Some(OneWord), Ok("yellow")));
        let (by, refused) = level(3, json!("split"));
        assert_eq!(by, Some(Disputed));
        assert!(refused.unwrap_err().contains("disagree"));
    }

    #[test]
    fn the_home_key_signs_only_its_own_coins() {
        let k = keys_of(WORDS, arctest(), arcade_app::Paths::Shared).unwrap();
        let (home_mine, doge_mine) = (psbt::p2pkh(&k.home.1), psbt::p2pkh(&k.doge.1));
        // A PSBT spending a coin of the Dogecoin key and one of the home key.
        let prev = tx_bytes(&[([1u8; 32], 0, &[])], &[(100_000_000, doge_mine.clone()), (200_000_000, home_mine.clone())]);
        let ptxid = arcade_chain::Tx::parse(&prev).unwrap().txid.0;
        let unsigned = tx_bytes(&[(ptxid, 0, &[]), (ptxid, 1, &[])], &[(290_000_000, home_mine.clone())]);
        let mut b = b"psbt\xff".to_vec();
        kv(&mut b, &[0x00], &unsigned);
        b.push(0);
        kv(&mut b, &[0x00], &prev);
        b.push(0);
        kv(&mut b, &[0x00], &prev);
        b.push(0);
        b.push(0);
        // Named: the Dogecoin key's coin is refused for the home key, and the other way round.
        let named = |i: u64| req(&b, Some(json!([{"inputIndex": i, "sighashType": 1}])));
        assert!(sign_one(&DOGECOIN_MAIN, &named(0), &k.home.0, &k.home.1).unwrap_err().contains("isn't this wallet's coin"));
        assert!(sign_one(&DOGECOIN_MAIN, &named(1), &k.doge.0, &k.doge.1).is_err());
        // Not named: each key signs its own coin only.
        let out = sign_one(&DOGECOIN_MAIN, &req(&b, None), &k.home.0, &k.home.1).unwrap();
        let signed = Psbt::parse(&hex::decode(out["psbtHex"].as_str().unwrap()).unwrap()).unwrap();
        assert!(signed.input(1).finalized && !signed.input(0).finalized);
        assert!(out.get("txHex").is_none());
        // Both: the whole transaction.
        let mut both_signed = signed.clone();
        both_signed.sign_input(0, &k.doge.0, &k.doge.1, 1, true).unwrap();
        assert!(both_signed.extract().is_some());
        // A message with the home key: ARCADE's prefix, its address.
        let sig = arcade_wallet::keys::signmessage(&k.home.0, crate::siteid::ARCADE_MAGIC, "nonce 1");
        assert!(arcade_wallet::keys::verifymessage(&k.home.2, &sig, crate::siteid::ARCADE_MAGIC, "nonce 1"));
        assert!(!arcade_wallet::keys::verifymessage(&k.doge.2, &sig, crate::siteid::ARCADE_MAGIC, "nonce 1"));
    }

    // ---- an inscription's reveal (D:// style): named, ALL, partial signature over the P2PKH tail ----

    use arcade_chain::encode::write_varint;
    use arcade_wallet::legacy;

    fn tx_bytes(inputs: &[([u8; 32], u32, &[u8])], outputs: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let mut t = 1i32.to_le_bytes().to_vec();
        write_varint(&mut t, inputs.len() as u64);
        for (txid, vout, script) in inputs {
            t.extend_from_slice(txid);
            t.extend_from_slice(&vout.to_le_bytes());
            write_varint(&mut t, script.len() as u64);
            t.extend_from_slice(script);
            t.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        }
        write_varint(&mut t, outputs.len() as u64);
        for (v, s) in outputs {
            t.extend_from_slice(&v.to_le_bytes());
            write_varint(&mut t, s.len() as u64);
            t.extend_from_slice(s);
        }
        t.extend_from_slice(&0u32.to_le_bytes());
        t
    }

    fn kv(out: &mut Vec<u8>, k: &[u8], v: &[u8]) {
        write_varint(out, k.len() as u64);
        out.extend_from_slice(k);
        write_varint(out, v.len() as u64);
        out.extend_from_slice(v);
    }

    fn me() -> (arcade_wallet::secp256k1::SecretKey, [u8; 33]) {
        let key = arcade_wallet::secp256k1::SecretKey::from_slice(&[7u8; 32]).unwrap();
        (key, arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &key).serialize())
    }

    fn lock(drops: usize, tail: &[u8]) -> Vec<u8> {
        let mut l = vec![0x6b, 0x6b];
        l.extend(vec![0x75; drops]);
        l.extend_from_slice(&[0x6c, 0x6c, 0xab]);
        l.extend_from_slice(tail);
        l
    }

    fn p2sh_of(script: &[u8]) -> Vec<u8> {
        arcade_ledger::address::p2sh_script(&arcade_ledger::address::hash160(script))
    }

    /// A commit tx paying P2SH(`locked_to`) (input 0's coin) and the wallet's P2PKH (input 1's);
    /// the reveal spends both. Input 0 carries `redeem` (when given) and `sighash` (when given).
    fn reveal_psbt(locked_to: &[u8], redeem: Option<&[u8]>, sighash: Option<u32>) -> (Vec<u8>, Vec<u8>) {
        let mine = psbt::p2pkh(&me().1);
        let commit = tx_bytes(&[([1u8; 32], 0, &[])], &[(100_000_000, p2sh_of(locked_to)), (500_000_000, mine.clone())]);
        let ctxid = arcade_chain::Tx::parse(&commit).unwrap().txid.0;
        let unsigned = tx_bytes(&[(ctxid, 0, &[]), (ctxid, 1, &[])], &[(590_000_000, mine)]);
        let mut b = b"psbt\xff".to_vec();
        kv(&mut b, &[0x00], &unsigned);
        b.push(0);
        kv(&mut b, &[0x00], &commit);
        if let Some(h) = sighash {
            kv(&mut b, &[0x03], &h.to_le_bytes());
        }
        if let Some(r) = redeem {
            kv(&mut b, &[0x04], r);
        }
        b.push(0);
        kv(&mut b, &[0x00], &commit);
        b.push(0);
        b.push(0);
        (b, commit)
    }

    fn req(b: &[u8], named: Option<Value>) -> Value {
        let mut r = json!({"type": "psbt", "psbt": hex::encode(b), "finalize": true});
        if let Some(n) = named {
            r["inputToSign"] = n;
        }
        r
    }

    fn both(h0: u32) -> Value {
        json!([{"inputIndex": 0, "sighashType": h0}, {"inputIndex": 1, "sighashType": 1}])
    }

    fn partial(ps: &Psbt, i: usize, pubkey: &[u8]) -> Option<Vec<u8>> {
        let mut k = vec![0x02];
        k.extend_from_slice(pubkey);
        ps.inputs[i].iter().find(|(x, _)| *x == k).map(|(_, v)| v.clone())
    }

    #[test]
    fn a_named_reveal_is_signed_over_the_p2pkh_tail_and_left_unfinalized() {
        let (key, pubkey) = me();
        let mine = psbt::p2pkh(&pubkey);
        let l = lock(3, &mine);
        let (b, commit) = reveal_psbt(&l, Some(&l), None);
        let ps = Psbt::parse(&b).unwrap();
        assert_eq!(ps.serialize(), b, "the redeem script is kept, read and written back unchanged");
        assert_eq!(plan(&ps, &req(&b, Some(both(1))), &mine).unwrap(), vec![(0, 1, true), (1, 1, false)]);
        let out = sign_one(&DOGECOIN_MAIN, &req(&b, Some(both(1))), &key, &pubkey).unwrap();
        assert!(out.get("txHex").is_none(), "the reveal isn't finished by the wallet");
        let signed = Psbt::parse(&hex::decode(out["psbtHex"].as_str().unwrap()).unwrap()).unwrap();
        // The reveal: a partial signature, its redeem script still there, never a final scriptSig (finalize was true).
        assert!(!signed.input(0).finalized);
        assert_eq!(signed.redeem_script(0), Some(l.as_slice()));
        let sig = partial(&signed, 0, &pubkey).expect("a partial signature for the reveal");
        assert_eq!(*sig.last().unwrap(), 0x01);
        // The legacy sighash, by hand: input 0's script is the P2PKH after OP_CODESEPARATOR only.
        let ctxid = arcade_chain::Tx::parse(&commit).unwrap().txid.0;
        let digest_with = |code: &[u8]| -> [u8; 32] {
            let mut pre = tx_bytes(&[(ctxid, 0, code), (ctxid, 1, &[])], &[(590_000_000, mine.clone())]);
            pre.extend_from_slice(&1u32.to_le_bytes());
            arcade_chain::hash::sha256d(&pre).0
        };
        assert!(legacy::verify(&pubkey, &sig, &digest_with(&mine), legacy::ALL));
        assert!(!legacy::verify(&pubkey, &sig, &digest_with(&l), legacy::ALL), "not over the whole lock");
        assert!(!legacy::verify(&pubkey, &sig, &digest_with(&p2sh_of(&l)), legacy::ALL), "not over the P2SH script");
        // The wallet's own P2PKH coin beside it is signed and finalized as before.
        assert!(signed.input(1).finalized && partial(&signed, 1, &pubkey).is_none());
        // Without finalize the P2PKH coin is a partial signature too, as before.
        let mut r = req(&b, Some(both(1)));
        r["finalize"] = json!(false);
        let o = Psbt::parse(&hex::decode(sign_one(&DOGECOIN_MAIN, &r, &key, &pubkey).unwrap()["psbtHex"].as_str().unwrap()).unwrap()).unwrap();
        assert!(partial(&o, 0, &pubkey).is_some() && partial(&o, 1, &pubkey).is_some());
        // Longest lock allowed.
        let l200 = lock(psbt::REVEAL_MOST_DROPS, &mine);
        let (b200, _) = reveal_psbt(&l200, Some(&l200), Some(1));
        assert!(sign_one(&DOGECOIN_MAIN, &req(&b200, Some(both(1))), &key, &pubkey).is_ok());
    }

    #[test]
    fn a_reveal_is_refused_unless_named_with_all_and_locked_exactly_to_this_key() {
        let (key, pubkey) = me();
        let mine = psbt::p2pkh(&pubkey);
        let good = lock(2, &mine);
        let refused = |b: &[u8], named: Value| {
            let ps = Psbt::parse(b).unwrap();
            assert!(plan(&ps, &req(b, Some(named.clone())), &mine).is_err());
            assert!(sign_one(&DOGECOIN_MAIN, &req(b, Some(named)), &key, &pubkey).is_err());
        };
        // Another key's hash in the tail.
        let theirs = lock(2, &psbt::p2pkh(&[2u8; 33]));
        refused(&reveal_psbt(&theirs, Some(&theirs), None).0, both(1));
        // The lock's pattern altered.
        let mut checksig_first = vec![0x6b, 0x6b, 0x75, 0x6c, 0x6c, 0xac, 0xab];
        checksig_first.extend_from_slice(&mine);
        let mut extra_op = good.clone();
        extra_op.insert(3, 0x61);
        let mut trailing = good.clone();
        trailing.push(0x75);
        let mut no_separator = good.clone();
        no_separator.remove(6);
        let mut one_toalt = good.clone();
        one_toalt.remove(0);
        for bad in [checksig_first, extra_op, trailing, no_separator, one_toalt, lock(0, &mine), lock(psbt::REVEAL_MOST_DROPS + 1, &mine)] {
            assert_ne!(psbt::reveal_tail(&bad), Some(mine.as_slice()));
            refused(&reveal_psbt(&bad, Some(&bad), None).0, both(1));
        }
        // No redeem script; a redeem script the coin isn't locked to.
        refused(&reveal_psbt(&good, None, None).0, both(1));
        refused(&reveal_psbt(&lock(3, &mine), Some(&good), None).0, both(1));
        // Hash types other than ALL, asked or carried in the PSBT.
        let (b, _) = reveal_psbt(&good, Some(&good), None);
        refused(&b, both(0x83));
        refused(&b, both(0x81));
        refused(&b, both(0x02));
        refused(&reveal_psbt(&good, Some(&good), Some(0x81)).0, json!([{"inputIndex": 0}]));
        // A previous transaction that isn't the one the input spends.
        let mut ps = Psbt::parse(&b).unwrap();
        ps.inputs[0][0].1 = tx_bytes(&[([9u8; 32], 0, &[])], &[(100_000_000, p2sh_of(&good))]);
        refused(&ps.serialize(), both(1));
        // Not named: never signed, only the wallet's own coin is.
        let out = sign_one(&DOGECOIN_MAIN, &req(&b, None), &key, &pubkey).unwrap();
        let signed = Psbt::parse(&hex::decode(out["psbtHex"].as_str().unwrap()).unwrap()).unwrap();
        assert!(partial(&signed, 0, &pubkey).is_none() && !signed.input(0).finalized);
        assert!(signed.input(1).finalized);
        let only1 = sign_one(&DOGECOIN_MAIN, &req(&b, Some(json!([{"inputIndex": 1, "sighashType": 1}]))), &key, &pubkey).unwrap();
        let signed = Psbt::parse(&hex::decode(only1["psbtHex"].as_str().unwrap()).unwrap()).unwrap();
        assert!(partial(&signed, 0, &pubkey).is_none() && signed.input(1).finalized);
        // And the psbt-level signer refuses on its own too.
        let mut ps = Psbt::parse(&b).unwrap();
        assert!(ps.sign_reveal(0, &key, &pubkey, legacy::SINGLE_ANYONECANPAY).is_err());
        assert!(ps.sign_reveal(1, &key, &pubkey, legacy::ALL).is_err(), "a plain P2PKH coin isn't a reveal");
        assert!(ps.sign_reveal(0, &key, &pubkey, legacy::ALL).is_ok());
    }
}
