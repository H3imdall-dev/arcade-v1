//! API keys for websites and other programs using the web API (/api/v1).
//! A key is "ak_<id>_<secret>"; only sha256(secret) is kept (arcade.mdbx META "apikey:<id>"),
//! so a key is shown once when made. Each key has permissions (commands::PERMS) and, for tips,
//! a daily limit in satoshis.

use crate::commands::{self, Perm};
use crate::node::Node;
use serde_json::{json, Value};
use sha2::Digest;

fn key_of(id: &str) -> Vec<u8> {
    format!("apikey:{id}").into_bytes()
}

fn today() -> u64 {
    arcade_app::now() / 86400
}

pub fn list(node: &Node) -> Value {
    let rows = node.app.store.read(|r| r.scan_prefix(arcade_app::META, b"apikey:")).unwrap_or_default();
    json!(rows
        .into_iter()
        .filter_map(|(_, v)| serde_json::from_slice::<Value>(&v).ok())
        .map(|mut v| {
            v.as_object_mut().map(|o| o.remove("hash"));
            v
        })
        .collect::<Vec<_>>())
}

pub fn create(node: &Node, name: &str, perms: &[String], tip_limit: u64) -> Result<Value, String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 60 {
        return Err("give the key a name (1-60 characters), e.g. the website it is for".into());
    }
    let mut ps = Vec::new();
    for p in perms {
        let perm = Perm::from_name(p).filter(|p| commands::PERMS.contains(p)).ok_or_else(|| format!("unknown permission {p}; one of {}", commands::PERMS.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")))?;
        if !ps.contains(&perm.name()) {
            ps.push(perm.name());
        }
    }
    let (id, secret) = (arcade_mesh::random::hex(4), arcade_mesh::random::hex(16));
    let rec = json!({"id": id, "name": name, "perms": ps, "tip_limit": tip_limit, "created": arcade_app::now(), "last_used": Value::Null,
                     "spent": {"day": today(), "sats": 0}, "hash": hex::encode(sha2::Sha256::digest(secret.as_bytes()))});
    node.app.store.write(|w| w.put(arcade_app::META, &key_of(&id), rec.to_string().as_bytes())).map_err(|e| e.to_string())?;
    let _ = node.app.event("api", &format!("API key \"{name}\" made ({})", ps.join(", ")));
    Ok(json!({"id": id, "key": format!("ak_{id}_{secret}"), "perms": ps, "tip_limit": tip_limit, "note": "Copy the key now: it isn't shown again."}))
}

pub fn revoke(node: &Node, id: &str) -> Result<Value, String> {
    let gone = node.app.store.write(|w| w.del(arcade_app::META, &key_of(id))).map_err(|e| e.to_string())?;
    if !gone {
        return Err(format!("no key {id}"));
    }
    let _ = node.app.event("api", &format!("API key {id} revoked"));
    Ok(json!({"revoked": id}))
}

/// Whether `key` is a key made here and not revoked (before a large body is read for it).
pub fn known(node: &Node, key: &str) -> bool {
    let Some((id, secret)) = key.strip_prefix("ak_").and_then(|k| k.split_once('_')) else { return false };
    let rec: Option<Value> = node.app.store.read(|r| r.get(arcade_app::META, &key_of(id))).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok());
    rec.is_some_and(|rec| rec["hash"] == hex::encode(sha2::Sha256::digest(secret.as_bytes())).as_str())
}

/// May this request run? `key` is the bearer token, if any. Records use (and tip spending).
const ONE_DOGE: u64 = 100_000_000;

/// An amount in DOGE (a string or a number, as `dogefeed.act` takes it) in koinu.
fn doge_koinu(v: &Value) -> Option<u64> {
    let x = v.as_str().map(String::from).or_else(|| v.as_f64().map(|f| f.to_string()))?;
    let (whole, frac) = x.trim().split_once('.').unwrap_or((x.trim(), ""));
    let frac: String = frac.chars().chain(std::iter::repeat('0')).take(8).collect();
    whole.parse::<u64>().ok()?.checked_mul(ONE_DOGE)?.checked_add(frac.parse::<u64>().ok()?)
}

/// An "admin" setting that has this arcade pay more, or pay or earn to an address the caller names: said on this
/// computer only. So are any app allowance above 0, any screening top-up and any welcome amount or cap, a lower one too.
/// Turning such a thing off, and a lower day cap for screening or pay cap for relays, stay with the key.
fn pays_more(node: &Node, cmd: &str, req: &Value) -> bool {
    let given = |k: &str| req.get(k).is_some_and(|v| !v.is_null());
    let named = |k: &str| req[k].as_str().is_some_and(|a| !a.trim().is_empty());
    match cmd {
        "arc.parent" => named("address") || named("tag"),
        "apps.perms" => req["set"]["allowances"].as_object().is_some_and(|m| m.values().any(|n| n.as_f64().is_some_and(|x| x > 0.0))),
        "screening.topup" => true,
        "screening.set" => req["day_cap"].as_u64().is_some_and(|c| c > crate::screening::day_cap()),
        "mesh.relay_set" => named("pay_to") || req["pay_on"] == true || req["pay_cap"].as_f64().is_some_and(|c| c > crate::relaysvc::pay_cap_coins(node)),
        "stamps.mine" => req["on"] != false && named("address"),
        // (What it writes stays on the chain for good, and it pays a fee every week.)
        "mesh.announce" => req["on"] == true,
        "dogefeed.registrar" => named("fee_address"),
        "faucet.welcome_set" => req["auto"] == true || req["light"] == true || ["amount", "day_cap", "light_cap"].into_iter().any(given),
        _ => false,
    }
}

pub fn allow(node: &Node, key: Option<&str>, req: &Value) -> Result<(), (u16, String)> {
    let cmd = req["cmd"].as_str().unwrap_or("");
    let c = commands::find(cmd).ok_or((404, format!("unknown command {cmd}")))?;
    let mut need = c.perm;
    // What a write spends from the tip allowance, in the smallest unit (None: it spends nothing).
    let mut spends: Option<u64> = None;
    if cmd == "feed.act" && req["kind"] == "tip" {
        need = Perm::Tip;
        spends = Some(req["amount"].as_u64().unwrap_or(0));
    }
    // D:// writes spend this arcade's coins (a tip or reveal its amount, any other write about 1 coin in all):
    // sent ones need "tip" and count against the key's daily limit, like feed tips. Without send they only say what
    // they would cost. DigiFeed (chain dgb, dgbtest) counts its DGB the same as DOGE: a DGB is worth less, so the
    // limit is only stricter.
    if (cmd == "dogefeed.act" || cmd == "dogefeed.post") && req["send"] == true {
        need = Perm::Tip;
        let tip = matches!(req["op"].as_str(), Some("tip" | "reveal")).then(|| doge_koinu(&req["amount"])).flatten();
        spends = Some(tip.unwrap_or(ONE_DOGE));
    }
    // ARCADE paid to an address the caller names (2026-12-04): "tip", counted against the key's daily limit, never
    // "wallet" alone. An amount that doesn't read counts as the whole limit (the command refuses it in any case).
    match cmd {
        "a.tip" => spends = Some(req["amount"].as_u64().unwrap_or(u64::MAX)),
        "svc.pay" => {
            spends = Some(req["amount"].as_f64().filter(|a| a.is_finite() && *a >= 0.0).map_or(u64::MAX, |a| (a * 1e8).round() as u64))
        }
        "faucet.welcome" => {
            let named = req.get("amount").filter(|v| !v.is_null());
            spends = Some(match named {
                Some(v) => v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).unwrap_or(u64::MAX),
                None => crate::arcfaucet::welcome_amount(node),
            });
        }
        _ => {}
    }
    // Litecoin MWEB sends pay any address (a peg-out any Litecoin address) in litoshis, which no tip limit counts,
    // and apps.transfer hands one of this wallet's apps to any owner: building one to see its cost is "wallet",
    // sending it only on this computer (like wallet.send and ord.send).
    if matches!(cmd, "mweb.send" | "mweb.pegin" | "apps.transfer") && req["send"] == true {
        need = Perm::Local;
    }
    // An inscription whose card hands an app on, or whose content adds a deploy key to one of this wallet's names, is made
    // on this computer too, like apps.transfer.
    if gives_rights(cmd, req) {
        need = Perm::Local;
    }
    // A faucet of main-network coins pays anyone who asks from this wallet: a key may turn one off (or change its note);
    // offering one, and what it pays, is said on this computer, where the window asks first. Test coins stay "admin".
    if cmd == "faucet.op_set" && !crate::opfaucet::key_may_set(node, req) {
        need = Perm::Local;
    }
    // A file named by path is read from this computer's disk: only its own programs may name one (the socket or
    // the cookie RPC). Over a key, send the bytes as hex.
    if cmd.starts_with("arc.blob_publish") && (req["path"].is_string() || req["files"].as_array().is_some_and(|f| f.iter().any(|x| x["path"].is_string()))) {
        return Err((403, format!("{cmd} with a file path is only available on this computer's own socket or the cookie RPC; send the bytes as hex")));
    }
    // So does giving an app a folder of it: the person picks that on the app window's card.
    if cmd == "apps.folder_set" {
        need = Perm::Local;
    }
    // Letting one arcade vouch alone for swap payments is this person's word; a key may only take it back.
    if cmd == "borrow.trust" && req["on"] != false {
        need = Perm::Local;
    }
    if pays_more(node, cmd, req) {
        need = Perm::Local;
    }
    if cmd == "feed.settings" && req["set"].is_object() {
        need = Perm::Post;
    }
    match need {
        Perm::Public => return Ok(()),
        Perm::Local => return Err((403, format!("{cmd} is only available on this computer's own socket or the cookie RPC"))),
        _ => {}
    }
    // One check at a time: the key's record (its day's spending) is read, checked and written back as one step,
    // so requests in parallel can't each pass on the same total.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let key = key.ok_or((401, format!("{cmd} needs an API key with \"{}\" (Authorization: Bearer ak_...)", need.name())))?;
    let (id, secret) = key.strip_prefix("ak_").and_then(|k| k.split_once('_')).ok_or((401, "malformed API key".to_string()))?;
    let mut rec: Value = node
        .app
        .store
        .read(|r| r.get(arcade_app::META, &key_of(id)))
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_slice(&v).ok())
        .ok_or((401, "unknown or revoked API key".to_string()))?;
    if rec["hash"] != hex::encode(sha2::Sha256::digest(secret.as_bytes())).as_str() {
        return Err((401, "unknown or revoked API key".into()));
    }
    if !rec["perms"].as_array().is_some_and(|p| p.iter().any(|x| x == need.name())) {
        return Err((403, format!("this key can't {cmd}: it needs \"{}\"", need.name())));
    }
    if let Some(amount) = spends {
        if rec["spent"]["day"].as_u64() != Some(today()) {
            rec["spent"] = json!({"day": today(), "sats": 0});
        }
        let spent = rec["spent"]["sats"].as_u64().unwrap_or(0);
        let limit = rec["tip_limit"].as_u64().unwrap_or(0);
        let after = spent.checked_add(amount).filter(|t| *t <= limit);
        let Some(after) = after else {
            return Err((403, format!("this key's tip limit is {limit} satoshis a day; {spent} used today")));
        };
        rec["spent"]["sats"] = json!(after);
    }
    rec["last_used"] = json!(arcade_app::now());
    let _ = node.app.store.write(|w| w.put(arcade_app::META, &key_of(id), rec.to_string().as_bytes()));
    Ok(())
}

/// Whether this inscribes something that gives rights away for good (arcade_ledger::says), read as the command itself reads
/// the request. One that doesn't read is refused by the command.
fn gives_rights(cmd: &str, req: &Value) -> bool {
    use base64::Engine;
    let (ctype, bytes, json) = match cmd {
        "inscribe" => match crate::api::inscribed(req) {
            Ok((b, c, j)) => (c, b, j.unwrap_or_default()),
            Err(_) => return false,
        },
        "apps.publish" if req["send"] == true => {
            let bytes = base64::engine::general_purpose::STANDARD.decode(req["content_b64"].as_str().unwrap_or("").trim()).unwrap_or_default();
            (req["type"].as_str().unwrap_or("").to_string(), bytes, crate::apppub::card_text(&req["card"]).unwrap_or_default())
        }
        _ => return false,
    };
    arcade_ledger::says::gives_rights(&ctype, &bytes, &json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tip_that_would_wrap_the_days_total_is_refused() {
        let (_one, t) = crate::http::tests::node();
        let k = create(&t.node, "site", &["tip".into()], 1000).unwrap();
        let key = k["key"].as_str().unwrap();
        let tip = |amount: u64| allow(&t.node, Some(key), &json!({"cmd": "feed.act", "kind": "tip", "amount": amount}));
        assert!(tip(600).is_ok());
        // 600 + this wraps to 499 in a 64-bit sum: under the limit if it wrapped.
        assert_eq!(tip(u64::MAX - 100).unwrap_err().0, 403);
        assert_eq!(tip(401).unwrap_err().0, 403, "the day's total is still 600");
        assert!(tip(400).is_ok());
        assert!(known(&t.node, key));
        assert!(!known(&t.node, &format!("{key}x")));
        assert!(!known(&t.node, "ak_nope_nope"));
    }

    #[test]
    fn a_key_never_gives_an_app_a_folder() {
        let (_one, t) = crate::http::tests::node();
        let k = create(&t.node, "ops", &["admin".into()], 0).unwrap();
        let r = allow(&t.node, k["key"].as_str(), &json!({"cmd": "apps.folder_set", "id": "x", "path": "/home/x/work"}));
        assert_eq!(r.unwrap_err().0, 403);
    }

    /// A faucet pays anyone who asks: over a key it is offered, and its terms set, only for coins without a price.
    #[test]
    fn a_key_never_offers_main_network_coins() {
        let (_one, t) = crate::http::tests::node();
        let k = create(&t.node, "ops", &["admin".into()], 0).unwrap();
        let key = k["key"].as_str().unwrap();
        let set = |chain: &str, v: Value| {
            let mut r = json!({"cmd": "faucet.op_set", "chain": chain});
            r.as_object_mut().unwrap().extend(v.as_object().unwrap().clone());
            allow(&t.node, Some(key), &r).map_err(|e| e.0)
        };
        assert!(crate::opfaucet::is_test(t.node.params));
        assert_eq!(set(t.node.params.key, json!({"on": true, "amount": 100, "keep": 0})), Ok(()));
        for v in [json!({"on": true}), json!({"on": "true"}), json!({"amount": 1}), json!({"keep": "0"}), json!({"on": false, "day_cap": 5000}), json!({"every": 60}), json!({"per_day": 0})] {
            assert_eq!(set("doge", v.clone()), Err(403), "{v}");
        }
        assert_eq!(set("doge", json!({"on": false, "amount": null})), Ok(()));
        assert_eq!(set("doge", json!({"note": "back soon"})), Ok(()));
    }

    /// Whose word alone counts for swap payments is said on this computer; a key may only take it back.
    #[test]
    fn a_key_lets_no_arcade_vouch_alone() {
        let (_one, t) = crate::http::tests::node();
        let k = create(&t.node, "ops", &["admin".into()], 0).unwrap();
        let trust = |on: Value| allow(&t.node, k["key"].as_str(), &json!({"cmd": "borrow.trust", "chain": "doge", "node": "ab".repeat(32), "on": on})).map_err(|e| e.0);
        assert_eq!(trust(json!(true)), Err(403));
        assert_eq!(trust(Value::Null), Err(403));
        assert_eq!(trust(json!(false)), Ok(()));
    }

    /// What has this arcade pay more, or pay another address, is set on this computer; turning it off, a lower day cap for
    /// screening or pay cap for relays, and the rest of the same commands stay with an "admin" key.
    #[test]
    fn an_admin_key_sets_no_payments() {
        let (_one, t) = crate::http::tests::node();
        let k = create(&t.node, "ops", &["admin".into()], 0).unwrap();
        let ask = |v: &Value| allow(&t.node, k["key"].as_str(), v).map_err(|e| e.0);
        for v in [
            json!({"cmd": "arc.parent", "address": "x"}),
            json!({"cmd": "arc.parent", "tag": "@frog"}),
            json!({"cmd": "apps.perms", "id": "x", "set": {"allowances": {"models": 1}}}),
            json!({"cmd": "screening.topup", "amount": 1}),
            json!({"cmd": "screening.set", "day_cap": u64::MAX}),
            json!({"cmd": "mesh.relay_set", "pay_on": true}),
            json!({"cmd": "mesh.relay_set", "pay_cap": 1_000}),
            json!({"cmd": "mesh.relay_set", "pay_to": "x"}),
            json!({"cmd": "mesh.announce", "on": true}),
            json!({"cmd": "stamps.mine", "on": true, "address": "x"}),
            json!({"cmd": "dogefeed.registrar", "fee_address": "x"}),
            json!({"cmd": "faucet.welcome_set", "auto": true}),
            json!({"cmd": "faucet.welcome_set", "amount": 1}),
        ] {
            assert_eq!(ask(&v), Err(403), "{v}");
        }
        for v in [
            json!({"cmd": "arc.parent"}),
            json!({"cmd": "arc.parent", "tag": ""}),
            json!({"cmd": "apps.perms", "id": "x"}),
            json!({"cmd": "apps.perms", "id": "x", "set": {"wallet": false, "allowances": {"models": 0}}}),
            json!({"cmd": "screening.set", "mode": "off", "day_cap": 0}),
            json!({"cmd": "mesh.relay_set", "on": true, "pay_on": false, "pay_cap": 0}),
            json!({"cmd": "stamps.mine", "on": true}),
            json!({"cmd": "stamps.mine", "on": false}),
            json!({"cmd": "mesh.announce", "on": false}),
            json!({"cmd": "dogefeed.registrar"}),
            json!({"cmd": "faucet.welcome_set", "auto": false, "light": false}),
        ] {
            assert_eq!(ask(&v), Ok(()), "{v}");
        }
    }

    /// D:// writes that send spend mainnet DOGE: a "wallet" key alone can't send them, and a "tip" key's sends
    /// count against its daily limit (a tip by its amount, any other write as 1 DOGE).
    #[test]
    fn dogefeed_sends_need_tip_and_count_against_the_limit() {
        let (_one, t) = crate::http::tests::node();
        let w = create(&t.node, "w", &["wallet".into()], 0).unwrap();
        let w = w["key"].as_str().unwrap();
        let act = |key: &str, v: Value| allow(&t.node, Some(key), &v);
        assert!(act(w, json!({"cmd": "dogefeed.act", "op": "like", "target": "x"})).is_ok(), "without send it only says the cost");
        assert_eq!(act(w, json!({"cmd": "dogefeed.act", "op": "like", "target": "x", "send": true})).unwrap_err().0, 403);
        assert_eq!(act(w, json!({"cmd": "dogefeed.act", "op": "tip", "target": "x", "amount": "5", "send": true})).unwrap_err().0, 403);
        let k = create(&t.node, "t", &["tip".into(), "wallet".into()], 3 * ONE_DOGE).unwrap();
        let k = k["key"].as_str().unwrap();
        assert!(act(k, json!({"cmd": "dogefeed.act", "op": "tip", "target": "x", "amount": "1.5", "send": true})).is_ok());
        assert!(act(k, json!({"cmd": "dogefeed.act", "op": "like", "target": "x", "send": true})).is_ok(), "1.5 + 1 of 3");
        assert_eq!(act(k, json!({"cmd": "dogefeed.post", "text": "hi", "send": true})).unwrap_err().0, 403, "another 1 DOGE is over 3");
        assert!(act(k, json!({"cmd": "dogefeed.act", "op": "tip", "target": "x", "amount": 0.5, "send": true})).is_ok(), "exactly 3");
        assert_eq!(doge_koinu(&json!("0.00000001")), Some(1));
        assert_eq!(doge_koinu(&json!("x")), None);
    }

    /// Tips from many threads at once never pass the day's limit together.
    #[test]
    fn parallel_tips_keep_to_the_limit() {
        let (_one, t) = crate::http::tests::node();
        let k = create(&t.node, "site", &["tip".into()], 1000).unwrap();
        let key = k["key"].as_str().unwrap().to_string();
        let node = &t.node;
        let ok = std::thread::scope(|s| {
            let hs: Vec<_> = (0..16).map(|_| s.spawn(|| allow(node, Some(&key), &json!({"cmd": "feed.act", "kind": "tip", "amount": 100})).is_ok())).collect();
            hs.into_iter().map(|h| h.join().unwrap()).filter(|x| *x).count()
        });
        assert_eq!(ok, 10, "1000 a day at 100 each: ten pass, whatever the order");
    }

    /// A file path is read from this computer's disk: never over an API key, whatever its permissions.
    #[test]
    fn a_key_cannot_name_a_file_to_publish() {
        let (_one, t) = crate::http::tests::node();
        let k = create(&t.node, "w", &["wallet".into()], 0).unwrap();
        let k = k["key"].as_str().unwrap();
        let r = |v: Value| allow(&t.node, Some(k), &v);
        assert_eq!(r(json!({"cmd": "arc.blob_publish", "path": "/home/x/.local/share/arcade/secret.key", "type": "text/plain"})).unwrap_err().0, 403);
        assert!(r(json!({"cmd": "arc.blob_publish_many", "files": [{"path": "/etc/passwd"}]})).is_err());
        assert!(r(json!({"cmd": "arc.blob_publish", "hex": "6869", "type": "text/plain"})).is_ok());
    }

    /// A "wallet" key pays no address its caller names (Fable review api-2): MWEB sends and app transfers only on
    /// this computer, ARCADE payments under "tip" and its daily limit, any ledger record only on this computer.
    #[test]
    fn a_wallet_key_pays_no_one() {
        let (_one, t) = crate::http::tests::node();
        let w = create(&t.node, "w", &["wallet".into()], 0).unwrap();
        let w = w["key"].as_str().unwrap();
        let act = |v: Value| allow(&t.node, Some(w), &v);
        for v in [
            json!({"cmd": "mweb.send", "chain": "ltc", "to": "ltc1qx", "amount": "all", "send": true}),
            json!({"cmd": "mweb.pegin", "chain": "ltc", "amount": 1000, "send": true}),
            json!({"cmd": "apps.transfer", "txid": "ab", "to": "@me", "send": true}),
            json!({"cmd": "svc.pay", "to": "x", "amount": 1000.0, "memo": ""}),
            json!({"cmd": "a.tip", "chain": "arc", "txid": "ab", "amount": 10_000_000_000u64, "to": "x"}),
            json!({"cmd": "faucet.welcome", "node": "n", "amount": 10_000_000_000u64}),
            json!({"cmd": "ledger.send", "hex": "00"}),
            // An app handed on by its card alone, as an object or as text, and a deploy key added to a name.
            json!({"cmd": "inscribe", "data": "x", "json": {"app": {"name": "Pond", "transfer_to": "PStranger"}}}),
            json!({"cmd": "inscribe", "data": "x", "json": "{\"game\": {\"name\": \"Pond\", \"transfer_to\": \"PStranger\"}}"}),
            json!({"cmd": "apps.publish", "content_b64": "eA==", "name": "x.html", "card": {"app": {"name": "Pond", "transfer_to": "PStranger"}}, "send": true}),
            json!({"cmd": "inscribe", "data": "{\"p\":\"deploy-key\",\"name\":\"frog.arcade\",\"key\":\"AStranger\",\"op\":\"add\"}"}),
            json!({"cmd": "inscribe", "encoding": "base64", "data": "eyJwIjoiZGVwbG95LWtleSIsIm5hbWUiOiJmcm9nLmFyY2FkZSIsImtleSI6IkEiLCJvcCI6ImFkZCJ9"}),
        ] {
            assert_eq!(act(v.clone()).unwrap_err().0, 403, "{v}");
        }
        // Publishing, a site's record and anything else stay "wallet".
        for v in [
            json!({"cmd": "inscribe", "data": "gm"}),
            json!({"cmd": "inscribe", "data": "x", "json": {"app": {"name": "Pond"}}}),
            json!({"cmd": "inscribe", "data": "{\"p\":\"deploy\",\"v\":2,\"name\":\"frog.arcade\"}"}),
            json!({"cmd": "apps.publish", "content_b64": "eA==", "name": "x.html", "card": {"app": {"name": "Pond"}}, "send": true}),
        ] {
            assert!(act(v.clone()).is_ok(), "{v}");
        }
        // Building one to see its fee still works with "wallet".
        assert!(act(json!({"cmd": "mweb.send", "chain": "ltc", "to": "ltc1qx", "amount": 1000})).is_ok());
        assert!(act(json!({"cmd": "apps.transfer", "txid": "ab", "to": "@me"})).is_ok());
        // Every other "wallet" command that names a payee is one of the above.
        for c in commands::COMMANDS.iter().filter(|c| c.perm == Perm::Wallet) {
            let names_payee = c.params.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_').any(|a| a == "to");
            assert!(!names_payee || matches!(c.name, "mweb.send" | "apps.transfer"), "{} pays `to` under \"wallet\": make it tip (with a limit) or local", c.name);
        }
    }

    /// ARCADE payments over a key count against its daily limit like feed tips.
    #[test]
    fn arcade_payments_count_against_the_tip_limit() {
        let (_one, t) = crate::http::tests::node();
        let k = create(&t.node, "t", &["tip".into()], 100_000_000).unwrap();
        let k = k["key"].as_str().unwrap();
        let act = |v: Value| allow(&t.node, Some(k), &v);
        assert!(act(json!({"cmd": "a.tip", "chain": "arc", "txid": "ab", "amount": 40_000_000u64})).is_ok());
        assert!(act(json!({"cmd": "svc.pay", "to": "x", "amount": 0.4, "memo": ""})).is_ok());
        assert_eq!(act(json!({"cmd": "faucet.welcome", "node": "n", "amount": "30000000"})).unwrap_err().0, 403, "80M used of 100M");
        assert_eq!(act(json!({"cmd": "svc.pay", "to": "x", "amount": "lots", "memo": ""})).unwrap_err().0, 403, "an amount that doesn't read");
        assert!(act(json!({"cmd": "faucet.welcome", "node": "n", "amount": 20_000_000u64})).is_ok());
        assert_eq!(act(json!({"cmd": "a.tip", "chain": "arc", "txid": "ab", "amount": 1u64})).unwrap_err().0, 403, "the day's 1 ARCADE is used");
    }

    /// A "read" key can't get an app page's pass (Fable review api-3): apps.launch and apps.open answer only on this
    /// computer (the app window and /ui/ use the socket or the cookie RPC).
    #[test]
    fn a_read_key_gets_no_page_pass() {
        let (_one, t) = crate::http::tests::node();
        let r = create(&t.node, "r", &["read".into()], 0).unwrap();
        let r = r["key"].as_str().unwrap();
        for v in [json!({"cmd": "apps.launch", "chain": "peptest", "txid": "ab"}), json!({"cmd": "apps.open", "id": "x"})] {
            assert_eq!(allow(&t.node, Some(r), &v).unwrap_err().0, 403, "{v}");
        }
    }
}
