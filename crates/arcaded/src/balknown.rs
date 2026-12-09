//! Whether this arcade actually knows a wallet's coins on a chain. A balance it can't stand by is never a 0: a 0
//! there reads as "my wallet was emptied". Every answer that gives a wallet's balance, free, confirmed or spendable
//! figure (wallet.keys, wallet.imports, wallet.links, borrow.status, borrow.coins, explorer.address, profile) gives
//! null instead, with `known: false`, a short `unknown_code` and `unknown_why` in words. A figure that is known as
//! far as some block keeps its number and says that block (`as_of`) and how far the network is past it (`behind_by`).
//!
//! Not known:
//! - the chain is neither installed nor borrowed here (`not_kept`), or still being installed (`installing`);
//! - its Addresses index is off (`no_index`) or still being built (`index_building`);
//! - its own copy is paused (`paused`) or far behind the best height anyone tells of (`behind`), with no other source;
//! - borrowed: no block read yet (`starting`), no lender answering (`lender`), the coin scan of the coins older than the
//!   floor not done (`scan`), or behind its headers with no lender's reading of the coins above (`behind`).
//!
//! The UI (dist/common.js `balNotKnown`) shows "not known" in grey with the why and what to do: never red, never a 0.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use serde_json::{json, Value};

/// What this arcade knows of a wallet's coins on a chain.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Known {
    /// Why not (code, words); None: known.
    pub unknown: Option<(&'static str, String)>,
    /// The block the figures count to (this arcade's copy, or the borrowed one).
    pub as_of: Option<u32>,
    /// The best height anyone tells of, when past `as_of`.
    pub network: Option<u32>,
}

impl Known {
    pub fn known(&self) -> bool {
        self.unknown.is_none()
    }

    /// The fields an answer carries: known, and unknown_code / unknown_why when not; as_of and behind_by when told.
    pub fn fields(&self) -> serde_json::Map<String, Value> {
        let mut m = serde_json::Map::new();
        m.insert("known".into(), json!(self.known()));
        if let Some((code, why)) = &self.unknown {
            m.insert("unknown_code".into(), json!(code));
            m.insert("unknown_why".into(), json!(why));
        }
        if let Some(h) = self.as_of {
            m.insert("as_of".into(), json!(h));
        }
        if let (Some(h), Some(n)) = (self.as_of, self.network) {
            if n > h {
                m.insert("behind_by".into(), json!(n - h));
            }
        }
        m
    }

    /// `fields` into an answer object (explorer.address keeps its own `as_of`, the tip it was counted against).
    pub fn put(&self, v: &mut Value, with_height: bool) {
        if let Some(o) = v.as_object_mut() {
            for (k, x) in self.fields() {
                if with_height || (k != "as_of" && k != "behind_by") {
                    o.insert(k, x);
                }
            }
        }
    }

    /// The figure when known, else null (a figure only counted when known).
    pub fn figure<T: serde::Serialize>(&self, x: Option<T>) -> Value {
        match x {
            Some(x) if self.known() => json!(x),
            _ => Value::Null,
        }
    }
}

/// What decides it, read from the node ([`facts`]); apart so the rules are tested alone.
#[derive(Debug, Clone, Default)]
pub(crate) struct Facts {
    pub name: String,
    pub borrowed: bool,
    /// Borrowed: why its coins aren't known (crate::borrow::coins_unknown).
    pub borrow_unknown: Option<(&'static str, String)>,
    /// Borrowed: the borrowed copy's tip, and whether every lender failed lately.
    pub borrow_tip: Option<u32>,
    pub lenders_failing: bool,
    /// Its own copy: kept here, being installed, its tip, paused, the Addresses index on / being built (at).
    pub kept: bool,
    pub installing: bool,
    pub tip: Option<u32>,
    pub paused: bool,
    pub index_on: bool,
    pub index_pending: bool,
    pub index_at: Option<u32>,
    /// The best height anyone tells of (headers, arcades' offers, lenders).
    pub network: Option<u32>,
    /// Blocks a copy may be behind and still count as known now (about half an hour of the chain's blocks).
    pub slack: u32,
}

fn num(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The rules (see the module's notes).
pub(crate) fn decide(f: &Facts) -> Known {
    let n = &f.name;
    let far = |at: u32| f.network.is_some_and(|top| top > at.saturating_add(f.slack));
    let net = |at: u32| f.network.filter(|top| *top > at).map(|top| format!(", the network at about {}", num(top))).unwrap_or_default();
    // Its own copy, as a note beside a borrowed copy's reason (paused or behind: why it is borrowed).
    let own = if f.kept && f.tip.is_some() && (f.paused || f.tip.is_some_and(far)) {
        let t = f.tip.unwrap_or(0);
        Some((f.paused, format!("{n} is {} here at block {}{}", if f.paused { "paused" } else { "behind" }, num(t), net(t))))
    } else {
        None
    };
    let unknown = |code: &'static str, why: String, as_of: Option<u32>| Known { unknown: Some((code, why)), as_of, network: f.network };
    if f.borrowed {
        if let Some((code, why)) = &f.borrow_unknown {
            return match &own {
                // The fix is the own copy's: resume it.
                Some((true, o)) => unknown("paused", format!("{o}; borrowed meanwhile, but {why}"), f.borrow_tip),
                Some((false, o)) => unknown(code, format!("{o}; borrowed meanwhile, but {why}"), f.borrow_tip),
                None => unknown(code, format!("{n} is borrowed here and {why}"), f.borrow_tip),
            };
        }
        // Known as far as the borrowed copy's tip; not when the network is far past it (its lenders stopped).
        if let Some(t) = f.borrow_tip.filter(|t| far(*t)) {
            let why = format!("{n} is borrowed here and its copy stopped at block {}{}{}", num(t), net(t), if f.lenders_failing { "; no lender is answering" } else { "" });
            return match &own {
                Some((true, o)) => unknown("paused", format!("{o}; {why}"), Some(t)),
                _ => unknown(if f.lenders_failing { "lender" } else { "behind" }, why, Some(t)),
            };
        }
        return Known { unknown: None, as_of: f.borrow_tip, network: f.network };
    }
    if !f.kept {
        return unknown("not_kept", format!("{n} isn't installed or borrowed here"), None);
    }
    if f.installing || f.tip.is_none() {
        return unknown("installing", format!("{n} is still being installed here{}", f.tip.map(|t| format!(" (at block {})", num(t))).unwrap_or_default()), f.tip);
    }
    let t = f.tip.unwrap_or(0);
    if !f.index_on {
        return unknown("no_index", format!("the Addresses index of {n} is off here"), Some(t));
    }
    if f.index_pending {
        let at = f.index_at.map(|a| format!(" (at block {} of {})", num(a), num(t))).unwrap_or_default();
        return unknown("index_building", format!("the Addresses index of {n} is still being built{at}"), Some(t));
    }
    if f.paused && far(t) {
        return unknown("paused", format!("{n} is paused here at block {}{} and nothing else is read for it", num(t), net(t)), Some(t));
    }
    if far(t) {
        return unknown("behind", format!("{n} is at block {} here{} and nothing else is read for it", num(t), net(t)), Some(t));
    }
    Known { unknown: None, as_of: Some(t), network: f.network }
}

/// About half an hour of a chain's blocks, at least 6: a copy that far behind still counts as known now.
pub(crate) fn slack(p: &ChainParams) -> u32 {
    (1800 / crate::borrow::nominal_block_secs(p.key).max(1)).max(6) as u32
}

/// The facts of a chain, as this arcade reads them now.
pub(crate) fn facts(node: &Node, p: &'static ChainParams) -> Facts {
    let c = p.chain_no;
    let borrowed = crate::borrow::is_borrowed(p.key);
    let kept = crate::chains::kept(node, p);
    let tip = if kept { node.chain.tip(c).ok().flatten().map(|t| t.height) } else { None };
    let best = node.chain.best_header(c).ok().flatten().and_then(|h| node.chain.header(c, &h).ok().flatten()).map(|r| r.height).unwrap_or(0);
    // Offers are what each peer says of itself (not checked against work): one peer can't make a synced copy
    // "behind". With a checked header, it decides; without one, the second-highest offer (two peers agree it's there).
    let mut offered: Vec<u32> = node.offers_for(p.key).iter().map(|o| o.3.min(u32::MAX as u64) as u32).collect();
    offered.sort_unstable_by(|a, b| b.cmp(a));
    let offers = offered.get(1).copied().unwrap_or(0);
    let top = if best > 0 { best } else { offers.max(crate::borrow::told_top(p.key).unwrap_or(0)) };
    let borrow_tip = if borrowed { crate::borrow::tip(node, p.key) } else { None };
    Facts {
        name: p.name.to_string(),
        borrowed,
        borrow_unknown: if borrowed { crate::borrow::coins_unknown(node, p) } else { None },
        borrow_tip,
        // (Asked only when the borrowed copy is far behind: it says which.)
        lenders_failing: borrow_tip.is_some_and(|t| top > t.saturating_add(slack(p))) && crate::borrow::lenders_failing(node, p),
        kept,
        installing: kept && (node.chain.init_active(c) || crate::coreboot::job_running(p.key)),
        tip,
        paused: kept && crate::chains::is_paused(node, p),
        index_on: kept && node.chain.addresses_on(c).unwrap_or(false),
        index_pending: kept && node.chain.addresses_pending(c).unwrap_or(false),
        index_at: if kept { crate::chains::index_building(node, p, "addresses").and_then(|x| x.0) } else { None },
        network: (top > 0).then_some(top),
        slack: slack(p),
    }
}

/// Whether this arcade knows the wallet's coins on `p` now, and why not.
pub fn of_wallet(node: &Node, p: &'static ChainParams) -> Known {
    decide(&facts(node, p))
}

/// A send refused for "not enough" coins on a chain whose coins aren't all known here: said so, with why (the coins
/// it could read were too few; the rest may be there).
pub fn not_enough_note(node: &Node, chain: Option<&str>, e: String) -> String {
    if !e.contains("not enough") {
        return e;
    }
    let Some(p) = chain.filter(|c| !c.is_empty()).map_or(Some(node.params), crate::chains::find) else { return e };
    match of_wallet(node, p).unknown {
        Some((_, why)) => format!("{e}. This arcade can't tell your whole balance on {} now ({why}): the coins it could read weren't enough, more may be there", p.name),
        None => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own() -> Facts {
        Facts { name: "Luckycoin".into(), kept: true, tip: Some(1_215_458), index_on: true, network: Some(1_215_460), slack: 30, ..Default::default() }
    }

    #[test]
    fn an_own_copy_at_the_tip_is_known_with_its_height() {
        let k = decide(&own());
        assert!(k.known());
        assert_eq!(k.as_of, Some(1_215_458));
        let f = k.fields();
        assert_eq!(f["known"], true);
        assert_eq!(f["behind_by"], 2);
        assert!(f.get("unknown_why").is_none());
        // A known figure passes; an unknown never shows as a number.
        assert_eq!(k.figure(Some(0u64)), json!(0));
    }

    #[test]
    fn a_paused_or_far_behind_own_copy_is_not_known() {
        let mut f = own();
        f.tip = Some(1_211_928);
        f.paused = true;
        let k = decide(&f);
        let (code, why) = k.unknown.clone().unwrap();
        assert_eq!(code, "paused");
        assert!(why.contains("paused here at block 1,211,928") && why.contains("about 1,215,460"), "{why}");
        assert_eq!(k.figure(Some(5u64)), Value::Null);
        assert_eq!(k.fields()["as_of"], 1_211_928);
        f.paused = false;
        assert_eq!(decide(&f).unknown.unwrap().0, "behind");
        // Paused but at the tip (nobody tells of more): known.
        f.paused = true;
        f.tip = Some(1_215_460);
        assert!(decide(&f).known());
    }

    #[test]
    fn an_index_off_or_still_building_is_not_known() {
        let mut f = own();
        f.index_on = false;
        assert_eq!(decide(&f).unknown.unwrap().0, "no_index");
        f.index_on = true;
        f.index_pending = true;
        f.index_at = Some(900_000);
        let (code, why) = decide(&f).unknown.unwrap();
        assert_eq!(code, "index_building");
        assert!(why.contains("at block 900,000 of 1,215,458"), "{why}");
    }

    #[test]
    fn installing_or_not_kept_is_not_known() {
        let mut f = own();
        f.installing = true;
        assert_eq!(decide(&f).unknown.unwrap().0, "installing");
        f.installing = false;
        f.tip = None;
        assert_eq!(decide(&f).unknown.unwrap().0, "installing");
        let f = Facts { name: "Luckycoin".into(), ..Default::default() };
        assert_eq!(decide(&f).unknown.unwrap().0, "not_kept");
    }

    /// Node 2, 12-09: Luckycoin's own copy paused at 1,211,928, borrowed meanwhile, its one lender timing out and the
    /// coin scan never done. Its balance showed 0.
    #[test]
    fn borrowed_with_the_lender_failing_is_not_known_and_says_to_resume() {
        let mut f = own();
        f.tip = Some(1_211_928);
        f.paused = true;
        f.borrowed = true;
        f.borrow_tip = Some(1_214_000);
        f.lenders_failing = true;
        f.borrow_unknown = Some(("lender", "your coins older than block 1,214,000 come from a lender's coin scan, and no lender answered (io: connection timed out)".into()));
        let k = decide(&f);
        let (code, why) = k.unknown.clone().unwrap();
        assert_eq!(code, "paused", "the fix is resuming the own copy");
        assert!(why.starts_with("Luckycoin is paused here at block 1,211,928") && why.contains("no lender answered"), "{why}");
        // Not installed, only borrowed: the lender's code.
        f.kept = false;
        f.tip = None;
        f.paused = false;
        let (code, why) = decide(&f).unknown.unwrap();
        assert_eq!(code, "lender");
        assert!(why.starts_with("Luckycoin is borrowed here and"), "{why}");
    }

    #[test]
    fn borrowed_and_read_is_known_unless_its_copy_stopped() {
        let f = Facts { name: "Luckycoin".into(), borrowed: true, borrow_tip: Some(1_215_455), network: Some(1_215_460), slack: 30, ..Default::default() };
        let k = decide(&f);
        assert!(k.known());
        assert_eq!(k.as_of, Some(1_215_455));
        let mut f = f;
        f.borrow_tip = Some(1_200_000);
        f.lenders_failing = true;
        assert_eq!(decide(&f).unknown.unwrap().0, "lender");
        f.lenders_failing = false;
        assert_eq!(decide(&f).unknown.unwrap().0, "behind");
    }

    #[test]
    fn about_half_an_hour_of_blocks() {
        assert_eq!(slack(arcade_chain::params::by_key("dgb").unwrap()), 120);
        assert_eq!(slack(arcade_chain::params::by_key("doge").unwrap()), 30);
        assert_eq!(slack(arcade_chain::params::by_key("ltc").unwrap()), 12);
        assert_eq!(slack(arcade_chain::params::by_key("btc").unwrap()), 6);
    }

    /// On the node: the home chain kept with its Addresses index is known; with the index off, not, and wallet.keys
    /// says so with null figures, never a 0.
    #[test]
    fn the_node_says_known_and_not_known() {
        let t = crate::sitesvc::tests::setup();
        t.node.app.create_wallet(Some("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about")).unwrap();
        let k = of_wallet(&t.node, t.p);
        assert!(k.known(), "{k:?}");
        assert_eq!(k.as_of, Some(2));
        // Known: a 0 is a real 0.
        let keys = crate::api::dispatch(&t.node, &json!({"cmd": "wallet.keys"})).unwrap();
        assert_eq!((keys[0]["balance"].clone(), keys[0]["known"].clone(), keys[0]["as_of"].clone()), (json!(0), json!(true), json!(2)));
        t.node.chain.set_addresses_off(t.p.chain_no).unwrap();
        let k = of_wallet(&t.node, t.p);
        assert_eq!(k.unknown.as_ref().unwrap().0, "no_index");
        let keys = crate::api::dispatch(&t.node, &json!({"cmd": "wallet.keys"})).unwrap();
        let k0 = &keys[0];
        assert_eq!((k0["balance"].clone(), k0["free"].clone(), k0["confirmed"].clone(), k0["known"].clone()), (Value::Null, Value::Null, Value::Null, json!(false)), "{k0}");
        assert_eq!(k0["unknown_code"], "no_index");
        assert!(k0["unknown_why"].as_str().unwrap().contains("Addresses index"), "{k0}");
        // A send refused for too few coins says it can't tell.
        let e = not_enough_note(&t.node, None, "not enough coins: have 0, need 5".into());
        assert!(e.contains("can't tell your whole balance"), "{e}");
        assert_eq!(not_enough_note(&t.node, None, "bad address".into()), "bad address");
        // explorer.address, whoever answered: no balance given is null and not known, with why; one given is known.
        let mut v = json!({"address": "P1", "note": "Balance and history need the Addresses index for X; add it in Chains & Coins."});
        crate::explorer::settle_known(&t.node, &json!({}), &mut v);
        assert_eq!((v["balance"].clone(), v["tx_count"].clone(), v["known"].clone(), v["unknown_code"].clone()), (Value::Null, Value::Null, json!(false), json!("no_index")), "{v}");
        let mut v = json!({"address": "P1", "balance": 0, "tx_count": 0, "unknown_code": "lender", "unknown_why": "x"});
        crate::explorer::settle_known(&t.node, &json!({}), &mut v);
        assert_eq!((v["known"].clone(), v.get("unknown_why")), (json!(true), None), "{v}");
    }
}
