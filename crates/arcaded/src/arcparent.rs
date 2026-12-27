//! Parent and child arcades (docs/EARN.md "Paying a parent arcade").
//!
//! An arcade's storage pay goes to the payout address its latest registration names (§4, §14.19; the registry keeps
//! the newest proved batch's). Every arcade names its own wallet's address, but the chain takes any address of the
//! network. A **child** arcade names its **parent's** address instead, so one operator running several arcades has
//! all their pay land in one account, with no sends.
//!
//! - `arc.parent {tag}` on the child: the @tag is looked up on the ARCADE chain once, and its address is stored with
//!   it (a later change of who holds the tag never moves the pay); `{address}` takes an ARCADE address directly.
//!   `{tag: ""}` goes back to this arcade's own wallet.
//! - It takes effect at the child's next registration of new sealed copies (at most one batch an audit period, about
//!   1.8 days; sooner while chains are being sealed): pay built up and not yet released goes to whichever address is
//!   registered at the child's turn. Until then the status says it is switching.
//! - `arc.children` on the parent: every arcade on the chain whose registered payout is one of this arcade's
//!   accounts' addresses, with its bytes, pay built up and next turn.
//!
//! Only the child's operator can set it: a registration is signed with the child arcade's own key. The writer's share
//! (1 ARCADE when the child writes a block) follows too, since a coinbase pays the writer at its registered payout
//! (arcade_arc registry `writer_payout`); the genesis list's pay is not changed by it.
//!
//! What makes a block or a registration valid doesn't change, so no rules version.

use serde_json::{json, Value};

use arcade_arc::block::Payout;

use crate::node::Node;

/// The META key of the setting: JSON {"tag", "address"}; missing when this arcade pays itself.
const SETTING: &[u8] = b"arc_parent";

/// The parent this arcade pays: its @tag (as the operator gave it) and its address, as stored.
pub fn parent(node: &Node) -> Option<(String, String)> {
    let raw = node.app.store.read(|r| r.get(arcade_app::META, SETTING)).ok().flatten()?;
    let v: Value = serde_json::from_slice(&raw).ok()?;
    Some((v["tag"].as_str().unwrap_or("").to_string(), v["address"].as_str()?.to_string()))
}

/// The parent's address as a payout, on `net` (None when there is no parent or its address is not of this network).
pub fn payout(node: &Node, net: &arcade_arc::params::Net) -> Option<Payout> {
    parent(node).and_then(|(_, a)| crate::stamping::payout_of(net, &a).ok())
}

fn address_of(pay: &Payout) -> String {
    arcade_ledger::address::base58check(pay[0], &pay[1..])
}

/// This arcade's own payout address (its wallet's first key on the ARCADE chain), as it would register without a parent.
fn own_address(node: &Node, svc: &crate::arcsvc::Svc) -> Option<String> {
    crate::arcseg::own_payout(node, &svc.net(), svc.params).map(|p| address_of(&p))
}

/// The addresses of this arcade's accounts on the ARCADE chain (each account's stored tag key): pay to any of them is
/// pay to this arcade's operator.
fn account_addresses(node: &Node, svc: &crate::arcsvc::Svc) -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = crate::accountsvc::ids_and_tags(node)
        .into_iter()
        .filter_map(|(id, tag)| {
            let k = node.app.stored_tag_key_of(&id, svc.params.chain_no, 0).ok().flatten()?;
            Some((k.address.clone(), json!({"id": id, "tag": k.tag.or(tag)})))
        })
        .collect();
    if let Some(a) = own_address(node, svc).filter(|a| !out.iter().any(|(x, _)| x == a)) {
        out.push((a, json!({"id": "", "tag": Value::Null})));
    }
    out
}

/// `arc.parent {tag?}`: set (a @tag), clear (`""`) or read where this arcade's storage pay goes.
pub fn api(node: &Node, req: &Value) -> Result<Value, String> {
    let svc = crate::arcsvc::svc().ok_or("The ARCADE chain isn't installed here.")?;
    if let Some(addr) = req["address"].as_str().map(str::trim).filter(|a| !a.is_empty()) {
        // An ARCADE address given directly (an arcade without an @tag, or a test net's).
        crate::stamping::payout_of(&svc.net(), addr)?;
        if account_addresses(node, &svc).iter().any(|(a, _)| a == addr) {
            return Err("that address is an account of this arcade: its pay already comes here".into());
        }
        let v = json!({"tag": Value::Null, "address": addr});
        node.app.store.write(|w| w.put(arcade_app::META, SETTING, v.to_string().as_bytes())).map_err(|e| e.to_string())?;
    } else if let Some(raw) = req["tag"].as_str() {
        let name = raw.trim().trim_start_matches('@');
        if name.is_empty() {
            node.app.store.write(|w| w.del(arcade_app::META, SETTING)).map_err(|e| e.to_string())?;
        } else {
            let name = name.split('.').next().unwrap_or(name).to_lowercase();
            let (address, _) = crate::hometag::owner_on_checked(node, svc.params, &name)?
                .ok_or_else(|| format!("@{name} isn't held on the ARCADE chain ({}): nothing was changed", svc.params.key))?;
            crate::hometag::agreed(node, svc.params, &name, false, &address)?;
            crate::stamping::payout_of(&svc.net(), &address)?;
            if account_addresses(node, &svc).iter().any(|(a, _)| *a == address) {
                return Err(format!("@{name} is an account of this arcade: its pay already comes here (to clear a parent, give tag \"\")"));
            }
            let v = json!({"tag": name, "address": address});
            node.app.store.write(|w| w.put(arcade_app::META, SETTING, v.to_string().as_bytes())).map_err(|e| e.to_string())?;
        }
    }
    Ok(status(node))
}

/// Where this arcade's pay goes: the parent (if any), the address registered now, and whether a switch waits for the
/// next registration.
pub fn status(node: &Node) -> Value {
    let Some(svc) = crate::arcsvc::svc() else {
        return json!({"parent": null, "note": "The ARCADE chain isn't installed here."});
    };
    let me = node.identity.verifying_key().to_bytes();
    let registered = svc.with_chain(|c| c.storage().payout_of(&me)).map(|p| address_of(&p));
    let want = parent(node).map(|(_, a)| a).or_else(|| own_address(node, &svc));
    let parent = parent(node).map(|(t, a)| json!({"tag": if t.is_empty() { Value::Null } else { json!(t) }, "address": a}));
    let name = |p: &Value| p["tag"].as_str().map(|t| format!("@{t}")).unwrap_or_else(|| p["address"].as_str().unwrap_or("").to_string());
    let switching = registered.is_some() && want.is_some() && registered != want;
    let note = match (&parent, registered.as_deref(), switching) {
        (Some(p), _, false) if registered.is_some() => format!("Storage pay goes to the parent {}.", name(p)),
        (Some(p), _, _) => format!(
            "Pays the parent {} from this arcade's next registration of new sealed copies (at most one a {}-block audit period); until then pay goes where it is registered now.",
            name(p),
            svc.net().audit_period
        ),
        (None, _, true) => "Goes back to this arcade's own wallet at its next registration of new sealed copies.".into(),
        (None, None, _) => "No parent: this arcade's own wallet is paid once it registers sealed copies.".into(),
        (None, Some(_), _) => "No parent: storage pay goes to this arcade's own wallet.".into(),
    };
    json!({"parent": parent, "registered": registered, "will_register": want, "switching": switching, "note": note})
}

/// `arc.children`: the arcades on the chain whose registered payout is one of this arcade's accounts.
pub fn children(node: &Node) -> Result<Value, String> {
    let svc = crate::arcsvc::svc().ok_or("The ARCADE chain isn't installed here.")?;
    let mine = account_addresses(node, &svc);
    let me = node.identity.verifying_key().to_bytes();
    let period = svc.net().audit_period;
    let mut out = Vec::new();
    let height = svc.with_chain(|c| {
    let reg = c.storage();
    let height = c.tip().height;
    for owner in reg.owners() {
        if owner == me {
            continue;
        }
        let Some(pay) = reg.payout_of(&owner) else { continue };
        let address = address_of(&pay);
        let Some((_, account)) = mine.iter().find(|(a, _)| *a == address) else { continue };
        let reps = reg.replicas_of(&owner);
        let next_turn = reg.turn_of(&owner).map(|t| {
            let r = height % period;
            height - r + if t > r { t } else { period + t }
        });
        let id = hex::encode(owner);
        out.push(json!({
            "owner": id,
            "node": &id[..16],
            "tag": crate::meshview::tag_of(&id),
            "paid_to": address,
            "account": account,
            "replicas": reps.len(),
            "bytes": reps.iter().map(|r| r.0).sum::<u64>(),
            "accrued": reg.accrued_of(&arcade_arc::registry::Earner::Owner(owner)),
            "next_turn": next_turn,
        }));
    }
    height
    });
    out.sort_by(|a, b| b["bytes"].as_u64().cmp(&a["bytes"].as_u64()));
    Ok(json!({"height": height, "children": out, "addresses": mine.iter().map(|(a, _)| a.clone()).collect::<Vec<_>>()}))
}
