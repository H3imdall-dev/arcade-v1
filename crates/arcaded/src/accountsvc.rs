//! Accounts: sign in with an existing Dogecoin Arcade account (@tag + password), beside this
//! arcade's own wallet. The website the account was made on keeps its words sealed under the
//! password (the "vault") and hands that sealed record out only for the right password: a login
//! key made from it (GET /signin/{tag}/salt, POST /signin/{tag}). The account's imported wallets
//! (sealed the same way) come with it. Then its mailbox (group keys, address book, blocked list;
//! sealed to its messaging key): GET /auth/challenge + POST /auth/login, GET /account/mailbox.
//!
//! Or add an account from its 12 words (`add_words`): the whole account at once, every chain's
//! addresses derived from them, its @handle read back from the chain. On an arcade with no wallet
//! yet the words become its own wallet.
//!
//! Several accounts live side by side; one is active, and the wallet, messages, groups and
//! rooms follow it (arcade_app::AppDb keeps each account's rows apart).

use crate::node::Node;
use arcade_chain::params::{by_net, ChainParams};
use serde_json::{json, Value};
use sha2::Digest;
use std::time::Duration;

const ACCOUNTS: &[u8] = b"accounts";

use arcade_app::now;

// ---------------- the account list ----------------

fn list_raw(node: &Node) -> Vec<Value> {
    node.app.store.read(|r| r.get(arcade_app::META, ACCOUNTS)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

fn save(node: &Node, l: &[Value]) -> Result<(), String> {
    node.app.store.write(|w| w.put(arcade_app::META, ACCOUNTS, json!(l).to_string().as_bytes())).map_err(|e| e.to_string())
}

/// The accounts' ids and stored @handles: this arcade's own wallet ("") first. Read as stored, switching to none.
pub fn ids_and_tags(node: &Node) -> Vec<(String, Option<String>)> {
    let mut out = vec![(String::new(), None)];
    out.extend(list_raw(node).iter().map(|a| (a["id"].as_str().unwrap_or_default().to_string(), a["tag"].as_str().map(String::from))));
    out
}

/// Accounts on this arcade: its own wallet ("" id) first, then signed-in accounts.
pub fn list(node: &Node) -> Value {
    let active = node.app.active_account();
    let mut out = vec![json!({"id": "", "own": true, "active": active.is_empty(), "tag": own_tag(node)})];
    for a in list_raw(node) {
        let mut a = a;
        // Its @handle, read from the chain by its address. Never by switching to the account for a moment
        // (with_account): the list is drawn on every refresh, and a send or a sync running meanwhile would act
        // on the wrong account.
        if a["tag"].is_null() {
            if let Some(addr) = a["address"].as_str() {
                a["tag"] = json!(crate::hometag::of_address(node, addr));
            }
        }
        a["active"] = json!(a["id"] == active.as_str());
        a["own"] = json!(false);
        out.push(a);
    }
    json!(out)
}

/// The ids of the accounts added here (not this arcade's own wallet, "").
pub(crate) fn ids(node: &Node) -> Vec<String> {
    list_raw(node).iter().filter_map(|a| a["id"].as_str().map(String::from)).collect()
}

/// This arcade's own wallet's @handle, read from its home-chain key record and the chain by its address, as for
/// added accounts: never by switching to it for a moment (a send running meanwhile would use the wrong account).
fn own_tag(node: &Node) -> Option<String> {
    if node.app.active_account().is_empty() {
        return crate::msgsvc::sender_key(node).ok().and_then(|(_, t, _)| t);
    }
    let k = node.app.own_tag_key(node.params.chain_no, 0).ok().flatten()?;
    k.tag.or_else(|| crate::hometag::of_address(node, &k.address))
}

/// Run `f` with account `id` active, then put the previous one back.
fn with_account<T>(node: &Node, id: &str, f: impl FnOnce() -> T) -> T {
    let before = node.app.active_account();
    if before == id {
        return f();
    }
    let _ = node.app.set_active_account(id);
    let r = f();
    let _ = node.app.set_active_account(&before);
    r
}

/// Use another account (or "" for this arcade's own wallet).
pub fn switch(node: &Node, id: &str) -> Result<Value, String> {
    if !id.is_empty() && !list_raw(node).iter().any(|a| a["id"] == id) {
        return Err("no such account here".into());
    }
    node.app.set_active_account(id).map_err(|e| e.to_string())?;
    if let Ok((phrase, paths)) = node.app.words() {
        crate::signer::publish(&node.home, id, &phrase, paths);
    }
    let _ = node.app.event("wallet", &format!("now using {}", if id.is_empty() { "this arcade's own wallet".to_string() } else { format!("account {id}") }));
    Ok(list(node))
}

/// Sign an account out: forget its words, keys, messages and groups here.
pub fn sign_out(node: &Node, id: &str) -> Result<Value, String> {
    if id.is_empty() {
        return Err("this arcade's own wallet can't be signed out".into());
    }
    let mut l = list_raw(node);
    let n = l.len();
    l.retain(|a| a["id"] != id);
    if l.len() == n {
        return Err("no such account here".into());
    }
    if node.app.active_account() == id {
        node.app.set_active_account("").map_err(|e| e.to_string())?;
        if let Ok((phrase, paths)) = node.app.words() {
            crate::signer::publish(&node.home, "", &phrase, paths);
        }
    }
    node.app.drop_account(id).map_err(|e| e.to_string())?;
    crate::kikomem::drop_account(node, id)?;
    save(node, &l)?;
    let _ = node.app.event("wallet", &format!("signed out account {id}"));
    // Its swaps and orders sign with its keys only: they wait (nothing is signed) until it is added back.
    let running = crate::swaps::running_for(node, id) + crate::ddmarket::orders(node, None, false).iter().filter(|o| o["account"] == id).count();
    if running > 0 {
        let _ = node.app.event("wallet", &format!("account {id} has {running} swaps or orders still running: they wait until it is added back with its words (a swap's claim or refund needs its key)"));
    }
    Ok(list(node))
}

// ---------------- add from 12 words ----------------

/// Add an account from its 12 words and make it the active one: the whole account (every chain's
/// addresses come from the words; its @handle from the chain). With no wallet here yet, the words
/// become this arcade's own wallet, as the first-run Restore does. Words already here (the own
/// wallet's or an added account's) just switch to that account.
/// The account's path scheme: `paths` when given, else the one the chains point at (crate::pathsvc::detect).
pub fn add_words(node: &Node, phrase: &str, paths: Option<arcade_app::Paths>) -> Result<Value, String> {
    let phrase = arcade_wallet::keys::check_phrase(&phrase.trim().to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")).map_err(|e| e.to_string())?;
    let own_has = with_account(node, "", || node.app.has_wallet()).map_err(|e| e.to_string())?;
    if !own_has {
        node.app.set_active_account("").map_err(|e| e.to_string())?;
        let r = crate::api::create_wallet(node, Some(&phrase), paths)?;
        return Ok(json!({"account": {"id": "", "own": true, "tag": r["tag"]}, "added": true, "own": true, "paths": r["paths"], "detected": r["detected"]}));
    }
    if with_account(node, "", || node.app.phrase()).ok().as_deref() == Some(phrase.as_str()) {
        switch(node, "")?;
        return Ok(json!({"account": {"id": "", "own": true, "tag": own_tag(node)}, "added": false, "own": true}));
    }
    let (login, _) = login_key(&phrase)?;
    let login_pub = hex::encode(login.verifying_key().to_bytes());
    let id = account_id(&login_pub);
    let mut l = list_raw(node);
    if l.iter().any(|a| a["id"] == id.as_str()) {
        switch(node, &id)?;
        let a = l.into_iter().find(|a| a["id"] == id.as_str()).unwrap_or_default();
        return Ok(json!({"account": {"id": id, "tag": a["tag"], "address": a["address"]}, "added": false, "own": false}));
    }
    let p = node.ledger_home();
    let (scheme, detected) = crate::pathsvc::for_restore(node, &phrase, paths)?;
    let seed = arcade_wallet::keys::seed_from_phrase(&phrase).map_err(|e| e.to_string())?;
    let x = arcade_wallet::keys::tag_key(&seed[..], arcade_wallet::keys::coin_type(p, scheme), 0).map_err(|e| e.to_string())?;
    let addr0 = arcade_wallet::keys::p2pkh_address(&x.public(), p.p2pkh_version);
    with_account(node, &id, || node.app.create_wallet_with(Some(&phrase), scheme).map(|_| ())).map_err(|e| e.to_string())?;
    let tag = with_account(node, &id, || {
        let _ = node.app.tag_key(p, 0);
        crate::claims::find_own_tag(node, true)
    });
    l.push(json!({"id": id, "tag": tag, "address": addr0, "pubkey": login_pub, "from": "12 words", "added": now()}));
    save(node, &l)?;
    node.app.set_active_account(&id).map_err(|e| e.to_string())?;
    crate::signer::publish(&node.home, &id, &phrase, scheme);
    let _ = node.app.event("wallet", &format!("added account {} from its words ({} paths)", tag.as_ref().map(|t| format!("@{t}")).unwrap_or_else(|| addr0.clone()), scheme.id()));
    Ok(json!({"account": {"id": id, "tag": tag, "address": addr0}, "added": true, "own": false, "paths": scheme.id(), "detected": detected}))
}

// ---------------- the original's sealed records ----------------

/// Open {kdf:"PBKDF2-SHA512", iterations, salt, nonce, sealed} with a password (AES-256-GCM,
/// no AAD; wallet_js.js seal/open).
pub fn open_sealed(blob: &Value, password: &str) -> Result<Vec<u8>, String> {
    use aes_gcm::aead::{Aead, KeyInit};
    if blob["kdf"] != "PBKDF2-SHA512" {
        return Err("an unknown kind of sealed record".into());
    }
    let iterations = blob["iterations"].as_u64().filter(|n| (1000..=10_000_000).contains(n)).ok_or("bad iteration count")? as u32;
    let h = |k: &str| hex::decode(blob[k].as_str().unwrap_or("")).map_err(|_| format!("bad {k}"));
    let (salt, nonce, sealed) = (h("salt")?, h("nonce")?, h("sealed")?);
    if nonce.len() != 12 {
        return Err("bad nonce".into());
    }
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha512>(password.as_bytes(), &salt, iterations, &mut key);
    let c = aes_gcm::Aes256Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
    c.decrypt(aes_gcm::Nonce::from_slice(&nonce), sealed.as_slice()).map_err(|_| "wrong password".to_string())
}

/// The account's login key (Ed25519, m/24946'/1'/0' in the original's arcade tree).
fn login_key(phrase: &str) -> Result<(ed25519_dalek::SigningKey, arcade_msg::MsgKeys), String> {
    let seed = arcade_wallet::keys::seed_from_phrase(phrase).map_err(|e| e.to_string())?;
    let k = arcade_msg::MsgKeys::from_seed(&seed[..]);
    Ok((ed25519_dalek::SigningKey::from_bytes(&k.login_seed), k))
}

fn account_id(login_pub_hex: &str) -> String {
    hex::encode(&sha2::Sha256::digest(login_pub_hex.as_bytes())[..8])
}

// ---------------- the website that holds an account ----------------

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).user_agent("arcade/1.0").build()
}

/// The one website a password sign-in goes to. A password only opens accounts on the site they were made on (Martin
/// 2026-12-09), so a password sign-in never goes to another address (Martin 2026-12-24). An account made elsewhere comes with its 12 words.
const DEFAULT_HOST: &str = "app.dogecoinarcade.com";

/// "https://host/" -> "host".
fn bare_host(h: &str) -> String {
    h.trim().trim_start_matches("https://").trim_end_matches('/').to_lowercase()
}

/// The login key for a password under a website's salt (as its sign-in page makes it: vault.salt, vault.open).
fn login_key_for(password: &str, salt: &[u8], rounds: u32) -> String {
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha512>(password.as_bytes(), salt, rounds, &mut key);
    hex::encode(key)
}

/// @tag's sealed record from the website it was made on, for the right password only: GET /signin/<tag>/salt, then
/// POST /signin/<tag> with the login key. No arcade hands vaults to another any more, and no other website is
/// searched (Martin 2026-12-09). Its address must be the one the @tag names on chain.
fn fetch_vault(node: &Node, tag: &str, password: &str, host: &str) -> Result<Value, String> {
    let owner = crate::hometag::owner_or_err(node, tag).map(|(p, a)| crate::hometag::home_on(node, p, &a))?;
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':') {
        return Err("from: the website the account was made on, like app.dogecoinarcade.com".into());
    }
    let a = agent();
    let salt: Value = a.get(&format!("https://{host}/signin/{tag}/salt")).call().map_err(|e| format!("{host}: {e}"))?.into_json().map_err(|e| e.to_string())?;
    if salt["v"] != 2 {
        return Err(format!("{host} doesn't check this account's password before it hands the wallet out yet: sign in there once with the password (it then adds the check), or add the account here from its 12 words"));
    }
    let rounds = salt["rounds"].as_u64().filter(|r| (100_000..=10_000_000).contains(r)).ok_or("the website named no usable rounds")? as u32;
    let s = hex::decode(salt["salt"].as_str().unwrap_or("")).ok().filter(|b| b.len() == 16).ok_or("the website sent no usable salt")?;
    let login = login_key_for(password, &s, rounds);
    let v: Value = match a.post(&format!("https://{host}/signin/{tag}")).send_json(json!({"login": login})) {
        Ok(r) => r.into_json().map_err(|e| e.to_string())?,
        Err(ureq::Error::Status(_, r)) => {
            let said: Value = r.into_json().unwrap_or_default();
            return Err(said["detail"].as_str().unwrap_or("wrong password").to_string());
        }
        Err(e) => return Err(format!("{host}: {e}")),
    };
    if !v["blob"]["sealed"].is_string() {
        return Err(format!("{host} sent no wallet"));
    }
    if !v["address"].as_str().is_some_and(|a| node.home_address(a) == owner) {
        return Err(format!("{host}'s wallet for @{tag} isn't the one @{tag} names on chain"));
    }
    Ok(v)
}

// ---------------- sign in ----------------

/// Where a password sign-in goes: DEFAULT_HOST, whatever is named, or nowhere.
fn password_host(from: Option<&str>) -> Result<String, String> {
    match from.map(bare_host).filter(|h| !h.is_empty()) {
        Some(h) if h != DEFAULT_HOST => Err(format!("a password signs in here only for accounts made on DogecoinArcade.com. For an account made on {h}, use its 12 words. Nothing was sent.")),
        _ => Ok(DEFAULT_HOST.to_string()),
    }
}

/// The path scheme and first home address of words opened by a password sign-in. The @tag's address must come from
/// these words (m/44'/<coin>'/0'/0/0 on the account chain); both schemes are tried. On the account chain they give the
/// same address (ARCADE, the test chains), so a match says the words are right but not which scheme the account uses:
/// that comes from the chains (crate::pathsvc::for_restore: proofs, history, an @tag with none) or the caller, never a
/// silent first match (Martin's review of PR 97: sign-in always gave Shared).
fn signin_scheme(node: &Node, phrase: &str, tag: &str, said_address: &Value, paths: Option<arcade_app::Paths>) -> Result<(arcade_app::Paths, String), String> {
    let p = node.ledger_home();
    let seed = arcade_wallet::keys::seed_from_phrase(phrase).map_err(|e| e.to_string())?;
    let addr_of = |s: arcade_app::Paths| -> Result<String, String> {
        let x = arcade_wallet::keys::tag_key(&seed[..], arcade_wallet::keys::coin_type(p, s), 0).map_err(|e| e.to_string())?;
        Ok(arcade_wallet::keys::p2pkh_address(&x.public(), p.p2pkh_version))
    };
    // The same key in either chain's form (an account made before ARCADE was home names its Pepecoin address).
    let named = said_address.as_str().map(|a| node.home_address(a));
    let mut found = None;
    for s in [arcade_app::Paths::Shared, arcade_app::Paths::Standard] {
        let a = addr_of(s)?;
        if named.as_deref() == Some(node.home_address(&a).as_str()) {
            found = Some((s, a));
            break;
        }
    }
    let Some((matched, addr0)) = found else {
        return Err(format!("these words give {}, but @{tag} is {}", addr_of(arcade_app::Paths::Shared)?, said_address));
    };
    let scheme = if addr_of(matched.other())? == addr0 { crate::pathsvc::for_restore(node, phrase, paths)?.0 } else { matched };
    Ok((scheme, addr0))
}

/// Sign in with @tag + password: bring an account made on DEFAULT_HOST here and make it the active one. `from`: what an
/// older window or a script may still name; any other website is refused before anything is sent.
pub fn sign_in(node: &Node, tag: &str, password: &str, from: Option<&str>, paths: Option<arcade_app::Paths>) -> Result<Value, String> {
    let tag = tag.trim().trim_start_matches('@').to_lowercase();
    if tag.is_empty() || password.is_empty() {
        return Err("give the @tag and the password".into());
    }
    let host = password_host(from)?;
    let said = fetch_vault(node, &tag, password, &host)?;
    let phrase = String::from_utf8(open_sealed(&said["blob"], password)?).map_err(|_| "the vault did not hold words")?;
    let phrase = arcade_wallet::keys::check_phrase(&phrase).map_err(|e| format!("the vault's words don't check: {e}"))?;
    let (login, mk) = login_key(&phrase)?;
    let login_pub = hex::encode(login.verifying_key().to_bytes());
    if said["pubkey"].as_str().map(|s| s.to_lowercase()) != Some(login_pub.clone()) {
        return Err("those words don't match the account's login key".into());
    }
    let p = node.ledger_home();
    let (scheme, addr0) = signin_scheme(node, &phrase, &tag, &said["address"], paths)?;
    let id = account_id(&login_pub);
    let mut l = list_raw(node);
    if !l.iter().any(|a| a["id"] == id.as_str()) {
        with_account(node, &id, || node.app.create_wallet_with(Some(&phrase), scheme).map(|_| ())).map_err(|e| e.to_string())?;
        l.push(json!({"id": id, "tag": tag, "address": addr0, "pubkey": login_pub, "from": host, "added": now()}));
        save(node, &l)?;
    }
    node.app.set_active_account(&id).map_err(|e| e.to_string())?;
    crate::signer::publish(&node.home, &id, &phrase, node.app.paths().map_err(|e| e.to_string())?);
    // Make the tag key known (slot 0) so the wallet and messages see it at once.
    let _ = node.app.tag_key(p, 0);
    let _ = node.app.event("wallet", &format!("signed in as @{tag} (from {host})"));

    let imports = bring_imports(node, &said, password).unwrap_or_else(|e| json!({"error": e}));
    let mailbox = bring_mailbox(node, &host, &login, &mk).unwrap_or_else(|e| json!({"error": e}));
    Ok(json!({"account": {"id": id, "tag": tag, "address": addr0, "from": host}, "imports": imports, "mailbox": mailbox}))
}

/// The account's imported wallets: the sealed record the website hands out beside the vault (`imported`), opened
/// with the password.
fn bring_imports(node: &Node, said: &Value, password: &str) -> Result<Value, String> {
    let Some(blob) = said["imported"].as_str().filter(|b| !b.is_empty()) else { return Ok(json!({"brought": 0, "note": "no imported wallets"})) };
    let blob: Value = serde_json::from_str(blob).map_err(|_| "bad imported-wallets record")?;
    let plain: Value = serde_json::from_slice(&open_sealed(&blob, password)?).map_err(|_| "bad imported-wallets record")?;
    let (mut brought, mut failed) = (0, Vec::new());
    for w in plain["wallets"].as_array().cloned().unwrap_or_default() {
        let net = w["chain"].as_str().unwrap_or("");
        let Some(cp) = by_net(net) else {
            failed.push(json!({"address": w["address"], "why": format!("V1.0 doesn't know chain {net} yet")}));
            continue;
        };
        let cp: &ChainParams = cp;
        // The original arcade derived imported words on the shared path scheme: the same address comes back.
        match crate::importsvc::import(node, cp.key, w["secret"].as_str().unwrap_or(""), w["addr_kind"].as_str().unwrap_or("legacy"), w["name"].as_str().unwrap_or(""), "account", Some(arcade_app::Paths::Shared)) {
            Ok(r) if r["wallet"]["address"] == w["address"] || w["address"].is_null() => brought += 1,
            Ok(r) => failed.push(json!({"address": w["address"], "why": format!("the key gives {}", r["wallet"]["address"])})),
            Err(e) => failed.push(json!({"address": w["address"], "why": e})),
        }
    }
    Ok(json!({"brought": brought, "failed": failed}))
}

/// The account's mailbox (group keys, address book, blocked list): sign in to the arcade that
/// holds it with the login key, then open the mailbox with the messaging key.
fn bring_mailbox(node: &Node, host: &str, login: &ed25519_dalek::SigningKey, mk: &arcade_msg::MsgKeys) -> Result<Value, String> {
    use ed25519_dalek::Signer;
    let a = agent();
    let base = format!("https://{host}");
    let ch: Value = a.get(&format!("{base}/auth/challenge")).call().map_err(|e| format!("challenge: {e}"))?.into_json().map_err(|e| e.to_string())?;
    let (nonce, origin) = (ch["nonce"].as_str().unwrap_or(""), ch["origin"].as_str().unwrap_or(""));
    let sig = login.sign(&login_message(host, origin, nonce)?);
    a.post(&format!("{base}/auth/login"))
        .send_json(json!({"pubkey": hex::encode(login.verifying_key().to_bytes()), "nonce": nonce, "signature": hex::encode(sig.to_bytes()), "origin": origin}))
        .map_err(|e| format!("login: {e}"))?;
    let mb: Value = a.get(&format!("{base}/account/mailbox")).call().map_err(|e| format!("mailbox: {e}"))?.into_json().map_err(|e| e.to_string())?;
    let Some(b64) = mb["blob"].as_str() else { return Ok(json!({"note": "the mailbox is empty"})) };
    let plain = open_mailbox(&mk.secret.to_bytes(), b64)?;
    let m: Value = serde_json::from_slice(&plain).map_err(|_| "bad mailbox")?;
    let mut groups = 0;
    for g in m["groups"].as_array().cloned().unwrap_or_default() {
        let sender = g["creator"].as_str().unwrap_or("").to_string();
        if crate::grpsvc::on_invite(node, &sender, &format!("{}{}", crate::grpsvc::INVITE, g)).is_some() {
            groups += 1;
        }
    }
    let mut book = 0;
    for e in m["book"].as_array().cloned().unwrap_or_default() {
        let (Some(addr), name) = (e["address"].as_str().or(e["a"].as_str()), e["name"].as_str().or(e["n"].as_str()).unwrap_or("")) else { continue };
        let key = e["key"].as_str().or(e["pubkey"].as_str()).unwrap_or(addr);
        if crate::msgsvc::contact_save(node, key, name, addr, e["notes"].as_str().unwrap_or("")).is_ok() {
            book += 1;
        }
    }
    let mut blocked = 0;
    for b in m["blocked"].as_array().cloned().unwrap_or_default() {
        if let Some(addr) = b.as_str().or(b["address"].as_str()) {
            if crate::msgsvc::mute(node, addr, true).is_ok() {
                blocked += 1;
            }
        }
    }
    Ok(json!({"groups": groups, "book": book, "blocked": blocked, "letters": m["letters"].as_array().map(|l| l.len()).unwrap_or(0)}))
}

/// What the login key signs for the arcade at `host` (the one this arcade dialled for the challenge): the challenge's
/// origin must be that host's own (https, or http where a proxy in front doesn't say https), since the origin names
/// where the signature lets one sign in. A challenge naming any other origin is refused, so an arcade that answers
/// for an account (or one that `from` points to) gets a login good only for itself.
fn login_message(host: &str, origin: &str, nonce: &str) -> Result<Vec<u8>, String> {
    let host = host.trim().to_ascii_lowercase();
    let plain = |h: &str| {
        let (name, port) = h.split_once(':').unwrap_or((h, ""));
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') && (h.len() == name.len() || !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
    };
    let named = origin.trim().trim_end_matches('/').to_ascii_lowercase();
    let named = named.strip_prefix("https://").or_else(|| named.strip_prefix("http://")).unwrap_or("");
    let same = |n: &str| n == host || n.strip_suffix(":443").is_some_and(|n| n == host) || host.strip_suffix(":443").is_some_and(|h| h == n);
    if !plain(&host) || !plain(named) || !same(named) {
        return Err(format!("{host} asked to sign a login for {origin:?}, not for itself: not signed"));
    }
    if nonce.is_empty() {
        return Err(format!("{host} gave no challenge to sign"));
    }
    Ok(format!("DogecoinArcade login\n{origin}\n{nonce}").into_bytes())
}

/// base64(nonce24 || secretbox) under blake2b-256(messaging secret || "arcade-mailbox/1").
fn mailbox_key(msg_secret: &[u8; 32]) -> [u8; 32] {
    arcade_mesh::udp::blake2b(&[&msg_secret[..], b"arcade-mailbox/1"].concat(), 32, b"").try_into().unwrap()
}

fn open_mailbox(msg_secret: &[u8; 32], b64: &str) -> Result<Vec<u8>, String> {
    crate::secretbox::open(&mailbox_key(msg_secret), b64).map_err(|e| match e {
        crate::secretbox::OpenError::Bad => "bad mailbox".to_string(),
        crate::secretbox::OpenError::Decrypt => "the mailbox didn't open with this account's key".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Password sign-in: the vault's words must give the @tag's address; which scheme the account uses comes from the
    /// chains or the caller, never the first match (both schemes give the same home address): nothing on the chains
    /// is paths_unknown, an @tag with no proofs is Shared, a stated scheme is taken.
    #[test]
    fn a_password_goes_to_no_other_website() {
        for ok in [None, Some(""), Some(" "), Some("app.dogecoinarcade.com"), Some("https://App.DogecoinArcade.com/")] {
            assert_eq!(super::password_host(ok).unwrap(), "app.dogecoinarcade.com", "{ok:?}");
        }
        for bad in ["arcade.example", "app.dogecoinarcade.com.b.example", "app.dogecoinarcade.com@b.example", "app.dogecoinarcade.com:444", "app.dogecoinarcade.com/x", "dogecoinarcade.com", "http://app.dogecoinarcade.com"] {
            assert!(super::password_host(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn sign_in_finds_the_scheme_or_asks() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        let home = node.ledger_home();
        let _ = node.chain.add_indexer(home.chain_no, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let seed = arcade_wallet::keys::seed_from_phrase(words).unwrap();
        let a = arcade_wallet::keys::p2pkh_address(&arcade_wallet::keys::tag_key(&seed[..], home.bip44_coin_type, 0).unwrap().public(), home.p2pkh_version);
        let e = signin_scheme(node, words, "abandon", &json!(a), None).unwrap_err();
        assert_eq!(crate::api::error_code(&e), "paths_unknown", "{e}");
        assert_eq!(signin_scheme(node, words, "abandon", &json!(a), Some(arcade_app::Paths::Standard)).unwrap(), (arcade_app::Paths::Standard, a.clone()));
        assert!(signin_scheme(node, words, "abandon", &json!("nZVmfmUtKPmskB9Ds4P9GUJy9eYFqPKHqX"), None).unwrap_err().contains("these words give"));
        crate::hometag::tests::put_tag(node, home.chain_no, "abandon", &a);
        assert_eq!(signin_scheme(node, words, "abandon", &json!(a), None).unwrap().0, arcade_app::Paths::Shared);
    }

    /// Restoring from 12 words answers once the wallet is saved, not after the @handle search (which on a fresh install
    /// asks other arcades and took longer than Kiko's setup waited, 2026-11-24).
    #[test]
    fn restoring_from_words_answers_at_once() {
        let t = crate::sitesvc::tests::setup();
        let words = "legal winner thank year wave sausage worth useful legal winner thank yellow";
        let at = std::time::Instant::now();
        let r = crate::api::create_wallet(&t.node, Some(words), Some(arcade_app::Paths::Shared)).unwrap();
        assert!(at.elapsed() < std::time::Duration::from_secs(2), "took {:?}", at.elapsed());
        assert_eq!(r["restored"], true);
        assert!(r["phrase"].is_null(), "a restored wallet's words aren't sent back");
        assert!(t.node.app.has_wallet().unwrap());
        assert_eq!(t.node.app.phrase().unwrap(), words);
    }

    #[test]
    fn mailbox_key_is_unchanged() {
        // python3: hashlib.blake2b(bytes([3]*32) + b"arcade-mailbox/1", digest_size=32)
        assert_eq!(hex::encode(mailbox_key(&[3; 32])), "6445b8bb38000b3ad8173cc095097f495494d6799aa6194355a33b57c5e5d9e0");
    }

    #[test]
    fn opens_what_webcrypto_seals() {
        // Seal as wallet_js does (PBKDF2-SHA512 -> AES-256-GCM, no AAD), then open.
        use aes_gcm::aead::{Aead, KeyInit};
        let (salt, nonce) = ([7u8; 16], [9u8; 12]);
        let mut key = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha2::Sha512>(b"pw", &salt, 1000, &mut key);
        let ct = aes_gcm::Aes256Gcm::new_from_slice(&key).unwrap().encrypt(aes_gcm::Nonce::from_slice(&nonce), b"legal winner".as_slice()).unwrap();
        let blob = json!({"kdf": "PBKDF2-SHA512", "iterations": 1000, "salt": hex::encode(salt), "nonce": hex::encode(nonce), "sealed": hex::encode(ct)});
        assert_eq!(open_sealed(&blob, "pw").unwrap(), b"legal winner");
        assert_eq!(open_sealed(&blob, "nope").unwrap_err(), "wrong password");
    }

    #[test]
    fn the_login_key_is_the_one_the_sign_in_page_makes() {
        // wallet_js loginKey("pässwörd 🐸", salt 00112233…ff, 600,000): WebCrypto PBKDF2-SHA512, 256 bits (node 22).
        let salt = hex::decode("00112233445566778899aabbccddeeff").unwrap();
        assert_eq!(login_key_for("pässwörd 🐸", &salt, 600_000), "aab239c97f865e2e4f2bce00b344a930f2e5e89c4e6ce7fa2dad106034098151");
    }

    #[test]
    fn a_login_is_signed_only_for_the_arcade_dialled() {
        let ok = |host: &str, origin: &str| login_message(host, origin, "n1").map(|m| String::from_utf8(m).unwrap());
        // The arcade's own origin, as it names it (with or without https's port, a trailing slash, any case).
        assert_eq!(ok("b.example", "https://b.example").unwrap(), "DogecoinArcade login\nhttps://b.example\nn1");
        for o in ["https://B.example/", "http://b.example", "https://b.example:443"] {
            assert!(ok("b.example", o).is_ok(), "{o}");
        }
        assert!(ok("b.example:8443", "https://b.example:8443").is_ok());
        // Relayed: a.example was asked and answered that b.example holds the account ("from"), so the challenge
        // comes from b.example. It may not name a.example, another arcade, or nothing.
        let asked = "a.example";
        let from = bare_host("https://B.example/");
        assert_eq!(from, "b.example");
        for o in [format!("https://{asked}"), "https://pepecoinarcade.com".into(), "https://b.example.a.example".into(), "https://b.example:8443".into(),
                  "https://x@b.example".into(), "b.example".into(), "".into()] {
            assert!(ok(&from, &o).is_err(), "{o}");
        }
        // A `from` that isn't a plain host signs nothing.
        assert!(ok("a.example@b.example", "https://a.example@b.example").is_err());
        assert!(login_message("b.example", "https://b.example", "").is_err(), "no nonce");
    }
}

#[cfg(test)]
mod words_tests {
    use super::*;

    const A: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    const B: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

    #[test]
    fn words_bring_whole_accounts() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        // No wallet yet: the words become this arcade's own wallet.
        let r = add_words(node, &A.to_uppercase(), Some(arcade_app::Paths::Shared)).unwrap();
        assert_eq!((r["own"].as_bool(), r["added"].as_bool()), (Some(true), Some(true)));
        assert_eq!(node.app.phrase().unwrap(), A);
        assert!(add_words(node, "abandon abandon abandon", None).is_err());
        // Another account's words: added beside it and used.
        let r = add_words(node, &format!("  {B} "), Some(arcade_app::Paths::Shared)).unwrap();
        assert_eq!((r["own"].as_bool(), r["added"].as_bool()), (Some(false), Some(true)));
        let id = r["account"]["id"].as_str().unwrap().to_string();
        assert_eq!(node.app.active_account(), id);
        assert_eq!(node.app.phrase().unwrap(), B);
        assert_eq!(list(node).as_array().unwrap().len(), 2);
        // Words already here switch to that account; nothing is added twice.
        let r = add_words(node, A, Some(arcade_app::Paths::Shared)).unwrap();
        assert_eq!((r["own"].as_bool(), r["added"].as_bool()), (Some(true), Some(false)));
        assert_eq!(node.app.active_account(), "");
        let r = add_words(node, B, Some(arcade_app::Paths::Shared)).unwrap();
        assert_eq!(r["added"].as_bool(), Some(false));
        assert_eq!(node.app.active_account(), id);
        assert_eq!(list(node).as_array().unwrap().len(), 2);
        // Signing it out leaves the own wallet as it was.
        sign_out(node, &id).unwrap();
        assert_eq!(node.app.active_account(), "");
        assert_eq!(node.app.phrase().unwrap(), A);
        assert_eq!(list(node).as_array().unwrap().len(), 1);
    }
}
