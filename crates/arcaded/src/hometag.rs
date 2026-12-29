//! @tags across the ARCADE chain and the ledger home (docs/HOMECHAIN.md phase 2): ARCADE first, then the ledger home.
//! One key, one person: the same key hash is the same wallet on both chains (ARCADE's BIP44 coin type is the home
//! chain's under both path schemes), so a tag held on either belongs to that key. Until phase 3 the ledger is still written on the home chain;
//! these reads let a tag that lives only on ARCADE count everywhere a tag is asked for.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_ledger::address::{base58check, decode_base58check};
use arcade_ledger::index::{tag_of, tag_row};

/// The ARCADE chain when it can be used here (installed or borrowed) and isn't the ledger home itself.
fn arcade(node: &Node) -> Option<&'static ChainParams> {
    crate::arcsvc::defined().filter(|p| crate::arcsvc::usable(p) && p.chain_no != node.ledger_home().chain_no)
}

/// Who holds `tag` on one chain (`p`'s own namespace), as an address on `p` and the claim's height (0 when unknown):
/// this arcade's own ledger, else, with `p`'s tag tables borrowed here, lenders' rows, else a keeper asked.
pub fn owner_on(node: &Node, p: &'static ChainParams, tag: &str) -> Option<(String, u32)> {
    owner_on_checked(node, p, tag).ok().flatten()
}

/// [`owner_on`], telling "nobody holds it" (Ok(None)) from "can't tell": Err while `p`'s tags are borrowed here and no
/// arcade keeping them answered.
pub fn owner_on_checked(node: &Node, p: &'static ChainParams, tag: &str) -> Result<Option<(String, u32)>, String> {
    let tag = norm(tag);
    if let Some(r) = tag_row(&node.chain, p.chain_no, &tag).ok().flatten() {
        return Ok(Some((r.address, r.block_height)));
    }
    if !borrowed_tags(node, p) {
        return Ok(None);
    }
    if crate::lentrows::tags_lent(node, p) {
        if let Some(o) = crate::lentrows::tag_owner(node, p, &tag) {
            return Ok(Some(o));
        }
    }
    asked(node, p, &tag)
}

/// The @tag held on chain `p` by the key of `address` (any chain's p2pkh form): this arcade's own ledger (under `p`'s
/// own form, or the old home's when a snapshot carried it), else lenders' rows when `p`'s tag tables are borrowed.
pub fn of_address_on(node: &Node, p: &'static ChainParams, address: &str) -> Option<String> {
    let h = key_hash(address)?;
    [p.p2pkh_version, node_home_version(node)].into_iter().find_map(|v| tag_of(&node.chain, p.chain_no, &base58check(v, &h)).ok().flatten())
        .or_else(|| crate::lentrows::tags_lent(node, p).then(|| crate::lentrows::tag_of_key(node, p, &h)).flatten())
        // A borrowed ARCADE: a keeper's explorer.address (not limited to arcades with a handle, as lent rows are).
        .or_else(|| (crate::arcborrow::is(p) && crate::arcsvc::borrowed(p)).then(|| crate::claims::arc_tag_on_mesh(node, p, &base58check(p.p2pkh_version, &h))).flatten())
}

fn node_home_version(node: &Node) -> u8 {
    node.params.p2pkh_version
}

fn norm(tag: &str) -> String {
    tag.trim().trim_start_matches('@').to_lowercase()
}

/// What keepers answered of a name on a borrowed chain ([`asked`]), and when.
type Answers = std::collections::HashMap<(u16, String), (Result<Option<(String, u32)>, String>, u64)>;
static ASKED: std::sync::Mutex<Option<Answers>> = std::sync::Mutex::new(None);

/// Tests: the keeper asked for `tag` on `p` just said `r`.
#[cfg(test)]
pub(crate) fn answered_for_test(p: &ChainParams, tag: &str, r: Option<(String, u32)>) {
    ASKED.lock().unwrap().get_or_insert_with(Default::default).insert((p.chain_no, tag.into()), (Ok(r), arcade_app::now()));
}

/// Who holds `tag` on borrowed chain `p` by a keeper's explorer.tag, for a claim newer than the lent rows: asked at
/// most once a minute per (chain, tag). Err: no keeper answered.
fn asked(node: &Node, p: &'static ChainParams, tag: &str) -> Result<Option<(String, u32)>, String> {
    use std::collections::HashMap;
    let now = arcade_app::now();
    let key = (p.chain_no, tag.to_string());
    if let Some((r, at)) = ASKED.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        if at + 60 > now {
            return r.clone();
        }
    }
    // own_chain: this chain's own @tag (tags per chain); a keeper from before that ignores it and answers its one
    // namespace, with its "chain" telling which (checked below).
    let q = serde_json::json!({"chain": p.key, "tag": tag, "local": true, "own_chain": true});
    let r = match crate::explorer::mesh_ask(node, p, if crate::arcborrow::is(p) { "" } else { "ledger" }, "explorer.tag", &q) {
        // The keeper's answer names the chain it read (its "chain"); one for another chain isn't this chain's tag.
        Ok((v, _)) if v["chain"].as_str().is_some_and(|c| c != p.key) => Ok(None),
        Ok((v, _)) => Ok(v["home_address"].as_str().filter(|a| !a.is_empty()).map(|a| (a.to_string(), v["claimed_at"].as_u64().unwrap_or(0) as u32))),
        Err(e) if e.contains("not claimed") => Ok(None),
        Err(e) => Err(e),
    };
    let mut g = ASKED.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > 10_000 {
        m.clear();
    }
    m.insert(key, (r.clone(), now));
    r
}

/// How many independent arcades must say the same before a payment or a sealed message rests on a borrowed ARCADE's word,
/// how many are asked at once, and how many answers end the wait.
const AGREE: usize = 2;
const AGREE_ASK: (usize, usize) = (5, 3);
const AGREE_MS: u64 = 6000;

/// The ARCADE chain while it is borrowed here.
fn borrowed_arcade() -> Option<&'static ChainParams> {
    crate::arcsvc::defined().filter(|p| crate::arcsvc::borrowed(p))
}

/// Before money or a sealed message goes to @`name`'s holder: `holder` on chain `on`, as looked up here. While ARCADE is
/// borrowed that lookup is one arcade's word, so [`AGREE`] independent ones must name the same holder (or, for a
/// `bare` name held on another chain, that nobody has it on ARCADE) and none another. Err with the words why not.
pub fn agreed(node: &Node, on: &ChainParams, name: &str, bare: bool, holder: &str) -> Result<(), String> {
    let Some(arc) = borrowed_arcade() else { return Ok(()) };
    let name = norm(name);
    let want = if on.chain_no == arc.chain_no { Some(holder) } else if bare { None } else { return Ok(()) };
    // (In this arcade's own tables already: its own check.)
    if want.is_some() && tag_row(&node.chain, arc.chain_no, &name).ok().flatten().is_some_and(|r| r.address == holder) {
        return Ok(());
    }
    agree_on(arc, &name, want, &keepers_say(node, arc, &name))
}

/// Who several independent keepers of `arc` say holds `name` (None: nobody), kept a minute; too few answers, a few
/// seconds (the preview and its Approve ask twice).
fn keepers_say(node: &Node, arc: &'static ChainParams, name: &str) -> Vec<Option<String>> {
    use std::time::Instant;
    type Said = std::collections::HashMap<(u16, String), (Instant, Vec<Option<String>>)>;
    static SAID: std::sync::Mutex<Option<Said>> = std::sync::Mutex::new(None);
    let key = (arc.chain_no, name.to_string());
    if let Some((at, v)) = SAID.lock().unwrap().get_or_insert_with(Default::default).get(&key) {
        if at.elapsed().as_secs() < if v.len() >= AGREE { 60 } else { 5 } {
            return v.clone();
        }
    }
    let q = serde_json::json!({"chain": arc.key, "tag": name, "local": true, "own_chain": true});
    let v = crate::shares::ask_direct_each(node, arc, crate::lentrows::index_of(arc, "tag"), "explorer.tag", &q, AGREE_ASK, AGREE_MS, |r| holder_said(arc.key, r));
    let mut g = SAID.lock().unwrap();
    let m = g.get_or_insert_with(Default::default);
    if m.len() > 10_000 {
        m.clear();
    }
    m.insert(key, (Instant::now(), v.clone()));
    v
}

/// What one keeper's explorer.tag reply says of a tag on chain `key`: Some(its holder), Some(None) when nobody has it,
/// None when it doesn't say (no answer, or an answer about another chain).
fn holder_said(key: &str, r: Result<serde_json::Value, String>) -> Option<Option<String>> {
    match r {
        Ok(v) if v["chain"] == key => v["home_address"].as_str().filter(|a| !a.is_empty()).map(|a| Some(a.to_string())),
        Ok(_) => None,
        Err(e) => e.contains("not claimed").then_some(None),
    }
}

/// [`agreed`]'s rule, given what the keepers said. One that hasn't read a new claim yet ("nobody") says nothing against
/// the holder others name; another holder named does.
fn agree_on(arc: &ChainParams, name: &str, want: Option<&str>, said: &[Option<String>]) -> Result<(), String> {
    let same = how_many_agree(arc, name, want, said)?;
    if same >= AGREE {
        return Ok(());
    }
    Err(few(&format!("who holds @{}", qualified(arc, name)), arc, same, "use their address instead, "))
}

/// How many of the keepers say what was looked up here. Err when one names somebody else.
fn how_many_agree(arc: &ChainParams, name: &str, want: Option<&str>, said: &[Option<String>]) -> Result<usize, String> {
    let full = qualified(arc, name);
    if said.iter().flatten().any(|a| want.is_none_or(|w| !same_key(a, w))) {
        return Err(match want {
            Some(_) => format!("the arcades keeping {} name different owners for @{full}, so nothing is sent: use their address instead", arc.name),
            None => format!("@{name} is also claimed on {} (@{full}): say which one, with the chain after the name", arc.name),
        });
    }
    Ok(said.iter().filter(|a| a.is_some() == want.is_some()).count())
}

/// [`agreed`], and the same asked for the other chains whose tags are borrowed here: who holds the name on `on`, and for a
/// `bare` name that nobody else does on each chain no holder is known on. A keeper naming somebody else refuses there
/// too. Fewer than [`AGREE`] that could say is a yellow word: many of these chains are borrowed at once, some kept by one
/// arcade alone. None: confirmed, or read from this arcade's own tables.
pub(crate) fn agreed_word(node: &Node, on: &'static ChainParams, name: &str, bare: bool, holder: &str) -> Result<Option<serde_json::Value>, String> {
    agreed(node, on, name, bare, holder)?;
    let name = norm(name);
    let lent = |p: &ChainParams| !crate::arcborrow::is(p) && borrowed_tags(node, p);
    let own = || tag_row(&node.chain, on.chain_no, &name).ok().flatten().is_some_and(|r| same_key(&r.address, holder));
    let mut ask = Vec::new();
    if lent(on) && !own() {
        ask.push((on, Some(holder)));
    }
    if bare {
        // (One with a holder known here was counted as it was looked up, as the same person.)
        ask.extend(tag_chains(node).into_iter().filter(|p| p.chain_no != on.chain_no && lent(p) && owner_on(node, p, &name).is_none()).map(|p| (p, None)));
    }
    let said: Vec<Vec<Option<String>>> = std::thread::scope(|s| {
        let asks: Vec<_> = ask.iter().map(|&(p, _)| s.spawn(|| keepers_say(node, p, &name))).collect();
        asks.into_iter().map(|a| a.join().unwrap_or_default()).collect()
    });
    let mut unsure = Vec::new();
    for ((p, want), mut said) in ask.into_iter().zip(said) {
        if want.is_none() {
            // (The same person on both chains is one holder: nobody else.)
            said.iter_mut().for_each(|s| *s = s.take().filter(|a| matches!(one_of_people(node, vec![(on, holder.to_string()), (p, a.clone())]), Found::Many(_))));
        }
        if how_many_agree(p, &name, want, &said)? < AGREE {
            unsure.push(if want.is_some() { format!("who holds @{}", qualified(p, &name)) } else { format!("that nobody else holds @{name} on {}", p.name) });
        }
    }
    Ok((!unsure.is_empty()).then(|| crate::shares::caution(crate::shares::Trust::Yellow, &format!("Fewer than two arcades could confirm {}. Check the address with them before you send.", unsure.join(", nor ")))))
}

/// The words when fewer than [`AGREE`] independent arcades confirmed `what`.
fn few(what: &str, arc: &ChainParams, n: usize, instead: &str) -> String {
    let who = if n == 0 { "no other arcade could confirm" } else { "only one other arcade could confirm" };
    format!("{who} {what}, and {AGREE} separate ones must agree while {} is borrowed here. Nothing was sent. Try again in a minute (this arcade is looking for more), {instead}or install {}", arc.name, arc.name)
}

/// As [`agreed`], for the address `at` on `coin` that the wallet proofs of `holder` (on `on`) lead to: while ARCADE is
/// borrowed the proofs come from one arcade, so [`AGREE`] independent ones must have that proof. The holder's own key on
/// another chain needs none.
pub(crate) fn proof_agreed(node: &Node, on: &ChainParams, holder: &str, coin: &ChainParams, at: &str) -> Result<(), String> {
    let Some(arc) = borrowed_arcade().filter(|a| a.chain_no != coin.chain_no) else { return Ok(()) };
    if coin.chain_no == on.chain_no {
        return Ok(());
    }
    if same_key(at, holder) {
        return no_proof_missed(node, arc, on, holder, coin, at);
    }
    let Proofs::Set { owner, .. } = proofs_for(node, on, holder) else { return Ok(()) };
    type Known = std::collections::HashMap<(String, String), std::time::Instant>;
    static KNOWN: std::sync::Mutex<Option<Known>> = std::sync::Mutex::new(None);
    let key = (owner.clone(), format!("{}:{at}", coin.key));
    if KNOWN.lock().unwrap().get_or_insert_with(Default::default).get(&key).is_some_and(|t| t.elapsed().as_secs() < 60) {
        return Ok(());
    }
    let q = serde_json::json!({"chain": arc.key, "op": "wallet_state", "args": {"address": owner}, "local": true});
    let said = crate::shares::ask_direct_each(node, arc, "", "explorer.arc_ledger", &q, AGREE_ASK, AGREE_MS, |r| r.ok().map(|v| has_proof(&v, coin.key, at)));
    let same = said.iter().filter(|x| **x).count();
    if same < AGREE {
        return Err(few(&format!("their address on {}", coin.name), arc, same, "use their address instead, "));
    }
    let mut g = KNOWN.lock().unwrap();
    let m = g.get_or_insert_with(Default::default);
    m.retain(|_, t| t.elapsed().as_secs() < 60);
    m.insert(key, std::time::Instant::now());
    Ok(())
}

/// The holder's own key is paid on a coin that derives other keys under the standard scheme only because no proofs of
/// theirs are known ([`pay_address`] (c)). While that is one arcade's word, others are asked: one that has their proofs,
/// and none of that address, stops it. With nobody to ask, the payment goes on.
fn no_proof_missed(node: &Node, arc: &'static ChainParams, on: &ChainParams, holder: &str, coin: &ChainParams, at: &str) -> Result<(), String> {
    if same_keys(coin, on) || !same_keys(on, arc) || !matches!(proofs_for(node, on, holder), Proofs::None) {
        return Ok(());
    }
    let Some(owner) = address_on(arc, holder) else { return Ok(()) };
    let q = serde_json::json!({"chain": arc.key, "op": "wallet_state", "args": {"address": owner}, "local": true});
    let said = crate::shares::ask_direct_each(node, arc, "", "explorer.arc_ledger", &q, AGREE_ASK, AGREE_MS, |r| r.ok().map(|v| proves_others(&v, coin.key, at)));
    if said.contains(&true) {
        return Err(format!("the arcades keeping {} don't agree on which address of theirs is paid on {}, so nothing is sent: use their address instead", arc.name, coin.name));
    }
    Ok(())
}

/// Whether a keeper's wallet_state answer lists proofs, but none of `at` on `coin`.
fn proves_others(v: &serde_json::Value, coin: &str, at: &str) -> bool {
    v["proven"].as_array().is_some_and(|a| !a.is_empty()) && !has_proof(v, coin, at)
}

/// As [`agreed`], for the messaging key `key` the holder of `address` published on `p`: while that is a borrowed ARCADE,
/// [`AGREE`] independent arcades must have it in that address's profile before a message is sealed to it.
pub(crate) fn key_agreed(node: &Node, p: &'static ChainParams, address: &str, key: &str) -> Result<(), String> {
    if borrowed_arcade().is_none_or(|a| a.chain_no != p.chain_no) || arcade_ledger::index::profile(&node.chain, p.chain_no, address).ok().flatten().is_some_and(|v| v["pubkey"] == key) {
        return Ok(());
    }
    // (Not explorer.msg_rows: a keeper answers that only for an arcade whose @handle it has seen proven.)
    let q = serde_json::json!({"chain": p.key, "op": "profile", "args": {"address": address}, "local": true});
    let said = crate::shares::ask_direct_each(node, p, "", "explorer.arc_ledger", &q, AGREE_ASK, AGREE_MS, |r| r.ok().map(|v| has_key(&v, address, key)));
    let same = said.iter().filter(|x| **x).count();
    if same < AGREE { Err(few("their messaging key", p, same, "")) } else { Ok(()) }
}

/// Whether a keeper's profile answer is `address`'s, naming `key`.
fn has_key(v: &serde_json::Value, address: &str, key: &str) -> bool {
    v["address"] == address && v["profile"]["pubkey"] == key
}

/// Whether a keeper's wallet_state answer lists a proof of `at` on `coin`.
fn has_proof(v: &serde_json::Value, coin: &str, at: &str) -> bool {
    v["proven"].as_array().is_some_and(|a| a.iter().any(|x| x[0] == coin && x[1] == at))
}

/// [`owner`], telling "nobody holds it" from "can't tell": Err while a chain's tags are borrowed and no keeper could
/// be asked, so a caller that would treat a free tag as anyone's (vault.put's reservations) doesn't.
pub fn owner_checked(node: &Node, tag: &str) -> Result<Option<(&'static ChainParams, String)>, String> {
    let (name, chain) = parse(node, tag)?;
    let asked = match chain {
        Some(p) => vec![p],
        None => tag_chains(node),
    };
    let mut rows = Vec::new();
    for p in asked {
        if let Some((a, _)) = owner_on_checked(node, p, &name).map_err(|e| format!("can't tell whether @{name} is claimed on {}: {e}", p.name))? {
            rows.push((p, a));
        }
    }
    match one_of_people(node, rows) {
        Found::One(p, a) => Ok(Some((p, a))),
        Found::Many(rows) => Err(which_text(&name, &rows)),
        Found::None => Ok(None),
    }
}

/// Who a payment to the name `tag` is for: (the chain it is held on, its holder there, the bare name), and a caution
/// ([`agreed_word`]). `@alice.doge` names its chain; a plain @alice is asked about on the others too.
pub(crate) fn owner_to_pay(node: &Node, tag: &str) -> Result<(&'static ChainParams, String, String, Option<serde_json::Value>), String> {
    let (name, chain) = parse(node, tag)?;
    let (on, holder) = owner_checked(node, tag)?.ok_or_else(|| format!("@{} is not claimed", norm(tag)))?;
    let word = agreed_word(node, on, &name, chain.is_none(), &holder)?;
    Ok((on, holder, name, word))
}

/// Whether chain `p`'s tag tables are borrowed here (ARCADE borrowed; another ledger chain not kept with its ledger).
fn borrowed_tags(node: &Node, p: &ChainParams) -> bool {
    if crate::arcborrow::is(p) {
        crate::arcsvc::borrowed(p)
    } else {
        crate::borrow::is_borrowed(p.key) && !node.chain.indexers_for(p.chain_no).contains(&"ledger.v1")
    }
}

/// The chains asked, in order: ARCADE, then the ledger home; with ARCADE as the home, Pepecoin testnet too (its tags
/// count again since writes fail over there while ARCADE is stalled, Martin 2026-11-17).
pub(crate) fn chains(node: &Node) -> Vec<&'static ChainParams> {
    let mut out: Vec<&'static ChainParams> = arcade(node).into_iter().chain([node.ledger_home()]).collect();
    if !out.iter().any(|p| p.chain_no == node.params.chain_no) {
        out.push(node.params);
    }
    out
}

/// An address's key hash (any chain's p2pkh form). A script address isn't a key's: its hash is of a script, and the
/// same 20 bytes as a key's name nobody. (One whose version is another chain's plain one reads as that chain's.)
fn key_hash(address: &str) -> Option<Vec<u8>> {
    let plain = |v: u8| {
        arcade_chain::params::ALL_CHAINS.iter().any(|p| p.p2pkh_version == v) || [arcade_arc::params::MAINNET.p2pkh_version, arcade_arc::params::TESTNET.p2pkh_version].contains(&v)
    };
    decode_base58check(address).filter(|(v, h)| h.len() == 20 && plain(*v)).map(|(_, h)| h)
}

/// Whether two addresses (any chain's p2pkh form) are the same key.
pub fn same_key(a: &str, b: &str) -> bool {
    a == b || key_hash(a).is_some_and(|x| Some(x) == key_hash(b))
}

/// The same key's address on chain `p`.
pub fn address_on(p: &ChainParams, address: &str) -> Option<String> {
    key_hash(address).map(|h| base58check(p.p2pkh_version, &h))
}

// ---------------------------------------------------------------- tags per chain (Martin 2026-11-18)
//
// Every chain has its own @tags: @alice on Dogecoin and @alice on ARCADE can be two people. A tag's full name is its
// name and the chain it was claimed on, written `@alice.doge` (tags are [a-z0-9_], so the dot can't be part of a
// name); the app labels it `@alice · DOGE`. A plain `@alice` is used only when one chain has it (or every chain that
// has it has it for the same key: one person); otherwise the caller is told which ones there are.

/// The chains a tag can be claimed and looked up on: ARCADE, the ledger home and Pepecoin testnet, then the mainnet
/// chains arcades index posts and messages on (crate::chains::MESSAGE_CHAINS) when this arcade keeps their ledger or
/// borrows them (their tags then come from arcades keeping them).
pub fn tag_chains(node: &Node) -> Vec<&'static ChainParams> {
    let mut out = chains(node);
    for key in crate::chains::MESSAGE_CHAINS {
        let Some(p) = crate::chains::find(key) else { continue };
        let kept = node.chain.indexers_for(p.chain_no).contains(&"ledger.v1");
        if (kept || crate::borrow::is_borrowed(p.key)) && !out.iter().any(|o| o.chain_no == p.chain_no) {
            out.push(p);
        }
    }
    out
}

/// Whether tags can be claimed (and looked up) on `p` here.
pub fn is_tag_chain(node: &Node, p: &ChainParams) -> bool {
    tag_chains(node).iter().any(|c| c.chain_no == p.chain_no)
}

/// `@alice.doge`, `alice.doge`, `@alice` or `alice`: the name (lowercase, no @) and the chain named after the dot,
/// if any. Err for a dot naming no chain tags live on here.
pub fn parse(node: &Node, input: &str) -> Result<(String, Option<&'static ChainParams>), String> {
    let s = norm(input);
    match s.rsplit_once('.') {
        None => Ok((s, None)),
        Some((name, key)) => {
            let p = crate::chains::find(key).filter(|p| is_tag_chain(node, p)).ok_or_else(|| {
                let keys: Vec<String> = tag_chains(node).iter().map(|p| p.key.to_string()).collect();
                format!("@{name}.{key}: {key} isn't a chain @tags live on here ({})", keys.join(", "))
            })?;
            Ok((name.to_string(), Some(p)))
        }
    }
}

/// A tag's full name: `alice.doge` (no @).
pub fn qualified(p: &ChainParams, tag: &str) -> String {
    format!("{}.{}", norm(tag), p.key)
}

/// A tag as the app shows it: `@alice · DOGE`.
pub fn label(p: &ChainParams, tag: &str) -> String {
    format!("@{} · {}", norm(tag), crate::explorer::unit(p))
}

/// What a tag names.
#[derive(Clone)]
pub enum Found {
    /// One holder: the chain (the one named, or the only one with it) and the owner's address there.
    One(&'static ChainParams, String),
    /// Different holders on several chains: each chain and owner. The caller asks which one.
    Many(Vec<(&'static ChainParams, String)>),
    None,
}

/// Several chains' holders of one name, as one answer: the same key on all (one person, as the ledger snapshot made
/// on ARCADE and Pepecoin testnet) is one holder, the first chain's; different keys are several.
#[cfg(test)]
fn one_of(rows: Vec<(&'static ChainParams, String)>) -> Found {
    match rows.first() {
        None => Found::None,
        Some(first) if rows.iter().all(|r| same_key(&r.1, &first.1)) => Found::One(first.0, first.1.clone()),
        Some(_) => Found::Many(rows),
    }
}

/// What `input` (`@alice.doge` or `@alice`) names. Err when the chain named can't be asked (its tags borrowed and no
/// keeper answered) or the dot names no tag chain.
pub fn find(node: &Node, input: &str) -> Result<Found, String> {
    let (name, chain) = parse(node, input)?;
    match chain {
        Some(p) => Ok(owner_on_checked(node, p, &name)?.map_or(Found::None, |(a, _)| Found::One(p, a))),
        None => Ok(one_of_people(node, owners_everywhere(node, &name))),
    }
}

/// [`one_of`] by person: holders whose addresses lead to one person's home address ([`person_home`]: the same key, or
/// proven by the same person) are one holder; a holder no person is known for is one of its own.
fn one_of_people(node: &Node, rows: Vec<(&'static ChainParams, String)>) -> Found {
    let who = |(p, a): &(&'static ChainParams, String)| person_home(node, p, a).and_then(|h| key_hash(&h));
    match rows.first() {
        None => Found::None,
        Some(first) if rows.len() == 1 || (who(first).is_some() && rows.iter().all(|r| who(r) == who(first))) => Found::One(first.0, first.1.clone()),
        Some(_) => Found::Many(rows),
    }
}

/// How long a bare @name waits for chains whose tags are borrowed (asked over the mesh): one chain whose keepers don't
/// answer made every unknown name wait ~31 s on an arcade borrowing its tags (txtok.app, 2026-11-20).
const FIND_WAIT: std::time::Duration = std::time::Duration::from_secs(6);

/// Each tag chain's holder of `name`, the chains asked at once: kept here answers at once; one borrowed whose keepers
/// haven't answered in FIND_WAIT is left out (its answer lands in the caches for the next ask).
fn owners_everywhere(node: &Node, name: &str) -> Vec<(&'static ChainParams, String)> {
    let chains = tag_chains(node);
    // A node not yet shared (unit tests): one chain after another, as before.
    let Some(me) = node.me.get().and_then(|w| w.upgrade()) else {
        return chains.into_iter().filter_map(|p| owner_on(node, p, name).map(|(a, _)| (p, a))).collect();
    };
    let (tx, rx) = std::sync::mpsc::channel();
    for (i, p) in chains.iter().copied().enumerate() {
        let (tx, n, name) = (tx.clone(), me.clone(), name.to_string());
        std::thread::spawn(move || {
            let _ = tx.send((i, owner_on(&n, p, &name).map(|(a, _)| (p, a))));
        });
    }
    drop(tx);
    let until = std::time::Instant::now() + FIND_WAIT;
    let mut got: Vec<(usize, (&'static ChainParams, String))> = Vec::new();
    for _ in 0..chains.len() {
        let Some(left) = until.checked_duration_since(std::time::Instant::now()) else { break };
        match rx.recv_timeout(left) {
            Ok((i, Some(hit))) => got.push((i, hit)),
            Ok((_, None)) => {}
            Err(_) => break,
        }
    }
    // The order tag_chains gives (home first), as before.
    got.sort_by_key(|(i, _)| *i);
    got.into_iter().map(|(_, h)| h).collect()
}

/// The "which @alice?" answer for a name held on several chains: each as {tag, chain, label, address, name}, the
/// last the holder's profile name where one is known.
pub fn choices(node: &Node, name: &str, rows: &[(&'static ChainParams, String)]) -> Vec<serde_json::Value> {
    rows.iter()
        .map(|(p, a)| {
            let shown = crate::msgsvc::profile_on(node, p, a).and_then(|v| v["n"].as_str().or(v["name"].as_str()).map(String::from));
            serde_json::json!({"tag": qualified(p, name), "chain": p.key, "label": label(p, name), "address": a, "name": shown})
        })
        .collect()
}

/// The words for a name held on several chains: "@alice is claimed on 2 chains: @alice.arctest, @alice.doge; say which".
pub fn which_text(name: &str, rows: &[(&'static ChainParams, String)]) -> String {
    let all: Vec<String> = rows.iter().map(|(p, _)| format!("@{}", qualified(p, name))).collect();
    format!("@{name} is claimed on {} chains by different people: {}; say which", rows.len(), all.join(", "))
}

/// Who `input` names, or the words why not (not claimed; claimed on several chains, say which; can't tell).
pub fn owner_or_err(node: &Node, input: &str) -> Result<(&'static ChainParams, String), String> {
    let (name, _) = parse(node, input)?;
    match find(node, input)? {
        Found::One(p, a) => Ok((p, a)),
        Found::Many(rows) => Err(which_text(&name, &rows)),
        Found::None => Err(format!("@{name} is not claimed")),
    }
}

/// Where a payment on `coin` to the holder of a tag on chain `on` (owner `holder`) goes, never to an address nobody's
/// wallet watches (docs/WALLET.md "Address paths"):
/// - `coin` is the tag's own chain: the holder's address;
/// - `coin` and `on` derive the same key under either path scheme: that key's address, which the holder's wallet
///   watches whatever its scheme, and whatever the proofs say (as before proofs counted);
/// - (a) the holder has published wallet proofs (A:// op 7 on ARCADE, found through the person: the tag's ARCADE key, or
///   the ARCADE owner that proved the tag's address) naming an address on `coin`: that proven address
///   ([`proven_address`]);
/// - (b) proofs for other coins but none for `coin`: refused ("paste their address");
/// - (c) no proofs at all: today's same-key rule where `coin` derives keys as the tag's chain does under the shared
///   scheme (legacy holders: ARCADE testnet beside Pepecoin testnet); otherwise refused.
///
/// Err with the words why when there's none.
pub fn pay_address(node: &Node, coin: &'static ChainParams, on: &'static ChainParams, tag: &str, holder: &str) -> Result<String, String> {
    if coin.chain_no == on.chain_no {
        return Ok(holder.to_string());
    }
    let who = format!("@{}", qualified(on, tag));
    let proofs = match proofs_for(node, on, holder) {
        Proofs::Unreadable(_) => Proofs::Unreadable(match proof_chain() {
            None => format!("{who}'s {} address isn't known here: paste their address", coin.name),
            Some(arc) => format!("{who}'s proven {} address is on {}, which this arcade borrows and no keeper answered for: paste their address", coin.name, arc.name),
        }),
        p => p,
    };
    let at = pay_rule(coin, on, &who, holder, proofs)?;
    proof_agreed(node, on, holder, coin, &at)?;
    Ok(at)
}

/// Whether two chains derive the same key for a slot under either path scheme (both coin types equal).
pub fn same_keys(a: &ChainParams, b: &ChainParams) -> bool {
    a.bip44_coin_type == b.bip44_coin_type && a.slip44_coin_type == b.slip44_coin_type
}

// ---------------------------------------------------------------- one person across chains (path schemes)
//
// "The same key hash is the same person" holds for every holder only between chains that derive the same keys under
// both path schemes ([`same_keys`]): a holder on the standard scheme (docs/WALLET.md "Address paths") has another key
// on each coin. So who a person is on another chain, for profiles, messaging keys and tags as for payments:
// 1. the same key where `same_keys` holds, first: proofs never move a person between chains that share keys;
//    elsewhere their wallet proofs (A:// op 7 on ARCADE) map their address on each coin;
// 2. the same key where they have published no proofs at all (holders on the shared
//    scheme, as before; proofs that can't be read here count as none: a same-key address found on a chain was
//    written by that key, so it is never someone else);
// 3. never another chain's same-key address for a holder whose proofs don't name it.
// Nothing found is "not known": never a guess.

#[cfg(test)]
thread_local! {
    /// Tests: the chain whose A_WALLET rows stand for ARCADE's wallet proofs (unit tests have no ARCADE chain).
    pub(crate) static TEST_PROOF_CHAIN: std::cell::Cell<Option<&'static ChainParams>> = const { std::cell::Cell::new(None) };
}

/// The ARCADE chain whose wallet proofs are read here, when it can be used.
fn proof_chain() -> Option<&'static ChainParams> {
    #[cfg(test)]
    if let Some(p) = TEST_PROOF_CHAIN.with(|c| c.get()) {
        return Some(p);
    }
    crate::arcsvc::defined().filter(|p| crate::arcsvc::usable(p))
}

/// The wallet proofs of the person holding `holder` on chain `on`: found through the person on ARCADE, the same key
/// there (where the two chains share keys under both schemes), or whoever proved `holder` on `on`.
pub(crate) fn proofs_for(node: &Node, on: &ChainParams, holder: &str) -> Proofs {
    let Some(arc) = proof_chain() else { return Proofs::Unreadable(String::new()) };
    let by_key = same_keys(on, arc).then(|| address_on(arc, holder)).flatten();
    let candidates = by_key.into_iter().chain(crate::walletproofs::owner_of_proven(node, arc.chain_no, on.key, holder));
    for owner in candidates {
        match crate::walletproofs::proofs_of(node, arc, &owner) {
            Some(set) if !set.is_empty() => {
                let pay = crate::walletproofs::pay_choice_of(node, arc, &owner);
                return Proofs::Set { arc_chain: arc.chain_no, owner, set, pay };
            }
            Some(_) => {}
            None => return Proofs::Unreadable(String::new()),
        }
    }
    Proofs::None
}

/// The identity rule (above), given what is known of the proofs of the person holding `holder` on `on`: their address
/// on `target`, and whether a proof names it. None: not known there.
pub(crate) fn identity_on(target: &ChainParams, on: &ChainParams, holder: &str, proofs: &Proofs) -> Option<(String, bool)> {
    if target.chain_no == on.chain_no {
        return Some((holder.to_string(), false));
    }
    // The owner's own pay-to choice comes first, also on a coin that shares keys (2026-12-20, #193 review M1: on test
    // chains every coin shares keys, so the choice never counted while the card said "paid here"). Safe: it must name an
    // address the owner proved, and only the owner writes it.
    if let Proofs::Set { set, pay, .. } = proofs {
        if let Some(a) = chosen(set, target, pay) {
            return Some((a, true));
        }
    }
    // Chains that share keys under both schemes: the same key, whatever the proofs say. It is the holder's key there
    // under either scheme, and what every holder was known by before proofs counted (v0.1.212). A proof on that
    // coin (an imported wallet's, say) must not move them (PR 97 re-review, F2).
    if same_keys(target, on) {
        return address_on(target, holder).map(|a| (a, false));
    }
    match proofs {
        Proofs::Set { arc_chain, owner, set, pay } => {
            if target.chain_no == *arc_chain {
                return Some((owner.clone(), true));
            }
            proven_address(set, target, holder, pay).map(|a| (a, true))
        }
        Proofs::None | Proofs::Unreadable(_) => address_on(target, holder).map(|a| (a, false)),
    }
}

/// The address a proof set names on `coin` for the person holding `holder` elsewhere, one answer whatever order the
/// set came in (a keeper's copy, this arcade's own tables):
/// - the one its owner chose to be paid at on `coin` (`pay`), when the set names it;
/// - the same key's address on `coin`, when the set names it: a holder on the shared scheme proves that very address
///   among others (an imported wallet's), and is found and paid where they were before proofs counted;
/// - else a Legacy (P2PKH) address when the set names one: a set names each address type of a slot (SegWit, Taproot),
///   and a payment goes where every sender can pay;
/// - of those, the newest proof; of several from one block, the greatest address (what this arcade's own tables, read
///   in key order, always answered).
/// The address the owner chose to be paid at on `coin`, when their proof set names it.
pub(crate) fn chosen(set: &[(String, String, u64)], coin: &ChainParams, pay: &[(String, String)]) -> Option<String> {
    pay.iter().find(|(c, a)| c == coin.key && set.iter().any(|(sc, b, _)| sc == coin.key && b == a)).map(|(_, a)| a.clone())
}

pub(crate) fn proven_address(set: &[(String, String, u64)], coin: &ChainParams, holder: &str, pay: &[(String, String)]) -> Option<String> {
    let on_coin = || set.iter().filter(|(c, ..)| c == coin.key);
    if let Some(a) = chosen(set, coin, pay) {
        return Some(a);
    }
    if let Some(same) = address_on(coin, holder).filter(|s| on_coin().any(|(_, a, _)| a == s)) {
        return Some(same);
    }
    let legacy = |a: &str| decode_base58check(a).is_some_and(|(v, h)| v == coin.p2pkh_version && h.len() == 20);
    on_coin().max_by(|x, y| (legacy(&x.1), x.2, &x.1).cmp(&(legacy(&y.1), y.2, &y.1))).map(|(_, a, _)| a.clone())
}

/// The person holding `holder` on chain `on`: their address on `target` (see the identity rule above).
pub fn person_on(node: &Node, on: &ChainParams, holder: &str, target: &ChainParams) -> Option<String> {
    person_on_how(node, on, holder, target).map(|(a, _)| a)
}

/// [`person_on`], and whether a wallet proof names the address.
pub fn person_on_how(node: &Node, on: &ChainParams, holder: &str, target: &ChainParams) -> Option<(String, bool)> {
    if target.chain_no == on.chain_no {
        return Some((holder.to_string(), false));
    }
    identity_on(target, on, holder, &proofs_for(node, on, holder))
}

/// Whose `address` on chain `from` is, as that person's address on the ledger home: whoever proved it; else the same
/// key, unless that key's holder has proofs that don't name it (rule 3). None: no person is known for it.
pub fn person_home(node: &Node, from: &ChainParams, address: &str) -> Option<String> {
    let home = node.ledger_home();
    if from.chain_no == home.chain_no {
        return Some(address.to_string());
    }
    if let Some(arc) = proof_chain() {
        if let Some(o) = crate::walletproofs::owner_of_proven(node, arc.chain_no, from.key, address) {
            return person_on(node, arc, &o, home);
        }
    }
    let h = address_on(home, address)?;
    if same_keys(from, home) {
        return Some(h);
    }
    match proofs_for(node, home, &h) {
        Proofs::Set { set, .. } if !set.iter().any(|(c, a, _)| c == from.key && a == address) => None,
        _ => Some(h),
    }
}

/// [`person_home`], or the address as it is when no person is known for it (it then names nobody's home address).
pub fn home_on(node: &Node, from: &ChainParams, address: &str) -> String {
    person_home(node, from, address).unwrap_or_else(|| address.to_string())
}

/// The chains a p2pkh address could be on when it is in none of the forms of ARCADE, the home or Pepecoin testnet
/// (by its version byte; Dogecoin and DigiByte share one), those sharing keys with the home first. Empty for those.
fn foreign_chains(node: &Node, address: &str) -> Vec<&'static ChainParams> {
    let Some((v, h)) = decode_base58check(address) else { return Vec::new() };
    if h.len() != 20 || chains(node).iter().any(|p| p.p2pkh_version == v) {
        return Vec::new();
    }
    let home = node.ledger_home();
    let mut out: Vec<&'static ChainParams> = crate::chains::all().filter(|p| p.p2pkh_version == v).collect();
    out.sort_by_key(|p| !same_keys(p, home));
    out
}

/// An address in any chain's p2pkh form as its person's ledger-home address: ARCADE's, the home's and Pepecoin
/// testnet's are the same key; another chain's (the chain read from its version byte) by who proved it, else
/// [`person_home`]. None: not an address, or no person is known for it.
pub fn home_of(node: &Node, address: &str) -> Option<String> {
    let f = foreign_chains(node, address);
    if f.is_empty() {
        return address_on(node.ledger_home(), address);
    }
    if let Some(arc) = proof_chain() {
        for p in &f {
            if let Some(o) = crate::walletproofs::owner_of_proven(node, arc.chain_no, p.key, address) {
                return person_on(node, arc, &o, node.ledger_home());
            }
        }
    }
    f.into_iter().find_map(|p| person_home(node, p, address))
}

/// The @tag held on chain `p` by the person of `address`: a ledger-home address is followed to their address on `p`
/// ([`person_on`]); any other address only as it is, on `p` itself.
pub fn tag_on(node: &Node, p: &'static ChainParams, address: &str) -> Option<String> {
    let home = node.ledger_home();
    if address_on(home, address).as_deref() == Some(address) {
        return of_address_on(node, p, &person_on(node, home, address, p)?);
    }
    (address_on(p, address).as_deref() == Some(address)).then(|| of_address_on(node, p, address)).flatten()
}

/// What is known of a tag holder's wallet proofs.
pub(crate) enum Proofs {
    /// They can't be read here (no ARCADE, or borrowed with no keeper answering): the words why.
    Unreadable(String),
    /// None published.
    None,
    /// The set the ARCADE owner `owner` published: (coin, address, height), and where they chose to be paid on each
    /// coin that isn't the default (coin, address: crate::walletproofs::pay_choice_of).
    Set { arc_chain: u16, owner: String, set: Vec<(String, String, u64)>, pay: Vec<(String, String)> },
}

/// [`pay_address`]'s rule, given what is known of the holder's proofs.
pub(crate) fn pay_rule(coin: &'static ChainParams, on: &'static ChainParams, who: &str, holder: &str, proofs: Proofs) -> Result<String, String> {
    let same_key = || address_on(coin, holder).ok_or_else(|| format!("{who}'s address doesn't read"));
    // The owner's own choice first, on any coin (see identity_on).
    if let Proofs::Set { set, pay, .. } = &proofs {
        if let Some(a) = chosen(set, coin, pay) {
            return Ok(a);
        }
    }
    // Chains that share keys under both schemes pay the same key, as before proofs counted (v0.1.212): the holder's
    // wallet watches it whatever its scheme, and a proof on that coin (an imported wallet's) must not move the
    // payment (PR 97 re-review, F2). Proofs decide only where the keys can differ.
    if same_keys(coin, on) {
        return same_key();
    }
    match proofs {
        Proofs::Set { arc_chain, owner, set, pay } => {
            if coin.chain_no == arc_chain {
                return Ok(owner);
            }
            if let Some(a) = proven_address(&set, coin, holder, &pay) {
                return Ok(a);
            }
            Err(format!("{who} has proven addresses on other coins but none on {} (wallet proofs): paste their address, or ask them to publish one", coin.name))
        }
        Proofs::None => {
            if coin.bip44_coin_type == on.bip44_coin_type {
                return same_key();
            }
            Err(format!("{who} hasn't proven a {} address (wallet proofs): paste their address, or ask them to publish one", coin.name))
        }
        Proofs::Unreadable(why) => Err(why),
    }
}

/// Every tag the key of `address` holds, each with its chain (a profile lists them all).
/// The person of `address` ([`home_of`]) on each tag chain: their proven address there, or the same key where the
/// identity rule allows it (never another chain's same-key address for a holder whose proofs don't name it).
pub fn all_of_address(node: &Node, address: &str) -> Vec<(&'static ChainParams, String)> {
    let Some(h) = home_of(node, address) else { return Vec::new() };
    let home = node.ledger_home();
    let proofs = proofs_for(node, home, &h);
    tag_chains(node)
        .into_iter()
        .filter_map(|p| identity_on(p, home, &h, &proofs).and_then(|(a, _)| of_address_on(node, p, &a)).map(|t| (p, t)))
        .collect()
}

/// The @tag held by the key of `address` (given in any chain's form): ARCADE first, then the ledger home.
/// Another chain's address counts for the person it belongs to ([`home_of`]).
pub fn of_address(node: &Node, address: &str) -> Option<String> {
    let address = &home_of(node, address)?;
    let h = key_hash(address)?;
    // On ARCADE a tag is filed under the chain's own form when claimed there, or under the old home's (Pepecoin
    // testnet's) form when the ledger snapshot carried it over: both are asked.
    chains(node).into_iter().find_map(|p| of_address_on(node, p, address)).or_else(|| own_on_borrowed(node, &h))
}

/// ARCADE borrowed here (not installed, or installed and still catching up): its tags aren't in this arcade's own
/// ledger, so this wallet's own handle is the one its claim confirmed (recorded on the key, crate::claims).
fn own_on_borrowed(node: &Node, h: &[u8]) -> Option<String> {
    let arc = crate::arcsvc::usable_chain().filter(|p| crate::arcsvc::borrowed(p))?;
    node.app.tag_keys(arc.chain_no).ok()?.into_iter().find(|k| k.tag.is_some() && key_hash(&k.address).as_deref() == Some(h)).and_then(|k| k.tag)
}

/// Does the key of `address` hold `tag`: on the chain named (`@alice.doge`), or on any tag chain (a plain `@alice`:
/// each chain's @alice is its own holder's)?
pub fn holds(node: &Node, tag: &str, address: &str) -> bool {
    let (Ok((name, chain)), Some(h)) = (parse(node, tag), key_hash(address)) else { return false };
    let asked = chain.map_or_else(|| tag_chains(node), |p| vec![p]);
    asked.into_iter().any(|p| owner_on(node, p, &name).is_some_and(|(a, _)| key_hash(&a).as_deref() == Some(&h[..])))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use arcade_store::KeyBuf;
    use serde_json::json;

    pub(crate) fn put_tag(node: &Node, c: u16, tag: &str, address: &str) {
        let v = json!({"a": address, "t": "00", "h": 2, "p": 0});
        node.chain.store(c).write(|w| {
            w.put(arcade_ledger::index::TAG, &KeyBuf::new().u16(c).bytes(tag.as_bytes()).done(), v.to_string().as_bytes())?;
            w.put(arcade_ledger::index::TAG_BY_ADDRESS, &KeyBuf::new().u16(c).bytes(address.as_bytes()).done(), tag.as_bytes())
        }).unwrap();
    }

    fn put_proof(node: &Node, c: u16, owner: &str, coin: &str, address: &str, h: u64) {
        let key = KeyBuf::new().u16(c).bytes(owner.as_bytes()).u8(0).bytes(coin.as_bytes()).u8(0).bytes(address.as_bytes()).done();
        node.chain.store(c).write(|w| w.put(arcade_ledger::engine::A_WALLET, &key, json!({"h": h, "txid": "00"}).to_string().as_bytes())).unwrap();
    }

    /// Tags per chain: full names and labels, one holder or several, and the words for "which one".
    #[test]
    fn full_names_labels_and_which() {
        let doge = arcade_chain::params::ALL_CHAINS.iter().copied().find(|p| p.key == "doge").unwrap();
        let peptest = &arcade_chain::params::PEPECOIN_TEST;
        assert_eq!(qualified(doge, "@Alice"), "alice.doge");
        assert_eq!(label(doge, "alice"), "@alice · DOGE");
        let a = base58check(peptest.p2pkh_version, &[1; 20]);
        let same = base58check(doge.p2pkh_version, &[1; 20]);
        let other = base58check(doge.p2pkh_version, &[2; 20]);
        // The same key on two chains is one holder (the ledger snapshot's case).
        assert!(matches!(one_of(vec![(peptest, a.clone()), (doge, same)]), Found::One(p, ref x) if p.key == "peptest" && *x == a));
        // Different keys: several, to pick from.
        let rows = vec![(peptest, a), (doge, other)];
        assert!(matches!(one_of(rows.clone()), Found::Many(ref r) if r.len() == 2));
        assert!(matches!(one_of(vec![]), Found::None));
        assert_eq!(which_text("alice", &rows), "@alice is claimed on 2 chains by different people: @alice.peptest, @alice.doge; say which");
    }

    /// On this arcade's home chain: `@alice.<home>` and a plain `@alice` both name its holder; a dot naming no tag chain
    /// is refused; an unclaimed tag is "not claimed".
    #[test]
    fn parse_and_find_on_the_home_chain() {
        let t = crate::sitesvc::tests::setup();
        let (node, p) = (&t.node, t.p);
        let _ = node.chain.add_indexer(p.chain_no, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        let alice = base58check(p.p2pkh_version, &[9; 20]);
        put_tag(node, p.chain_no, "alice", &alice);
        let (n, c) = parse(node, "@Alice").unwrap();
        assert!(n == "alice" && c.is_none());
        let (n, c) = parse(node, &format!("@alice.{}", p.key)).unwrap();
        assert_eq!((n.as_str(), c.map(|c| c.key)), ("alice", Some(p.key)));
        assert!(parse(node, "@alice.nochain").unwrap_err().contains("isn't a chain @tags live on"));
        assert_eq!(owner_or_err(node, "@alice").unwrap().1, alice);
        assert_eq!(owner_or_err(node, &format!("alice.{}", p.key)).unwrap().1, alice);
        assert_eq!(owner_or_err(node, "@bob").unwrap_err(), "@bob is not claimed");
        assert!(holds(node, "@alice", &alice) && !holds(node, "@alice", &base58check(p.p2pkh_version, &[8; 20])));
        assert_eq!(all_of_address(node, &alice).iter().map(|(c, t)| (c.key, t.as_str())).collect::<Vec<_>>(), [(p.key, "alice")]);
    }

    /// Inscribing "to" someone (crate::coinsend::inscribe_to): an address as given, an @tag to its holder's address
    /// (plain or with its chain), an unclaimed tag refused, and anything else refused with what it takes.
    #[test]
    fn inscribe_to_an_address_or_a_tag() {
        let t = crate::sitesvc::tests::setup();
        let (node, p) = (&t.node, t.p);
        let _ = node.chain.add_indexer(p.chain_no, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        let alice = base58check(p.p2pkh_version, &[9; 20]);
        put_tag(node, p.chain_no, "alice", &alice);
        let other = base58check(p.p2pkh_version, &[7; 20]);
        assert_eq!(crate::coinsend::inscribe_to(node, p, &format!(" {other} ")).unwrap(), other);
        assert_eq!(crate::coinsend::inscribe_to(node, p, "@Alice").unwrap(), alice);
        assert_eq!(crate::coinsend::inscribe_to(node, p, &format!("@alice.{}", p.key)).unwrap(), alice);
        assert!(crate::coinsend::inscribe_to(node, p, "@bob").unwrap_err().contains("not claimed"));
        assert!(crate::coinsend::inscribe_to(node, p, "not an address!").unwrap_err().contains("address or an @tag"));
    }

    /// A name on a borrowed chain other than ARCADE: two arcades that say the same confirm it, fewer are a word, and one
    /// that names somebody else stops it.
    #[test]
    fn a_name_on_a_borrowed_chain_is_confirmed_by_two_and_stopped_by_one_that_disagrees() {
        let t = crate::sitesvc::tests::setup();
        let (node, lent) = (&t.node, arcade_chain::params::by_key("pep").unwrap());
        let key = |n: u8| base58check(lent.p2pkh_version, &[n; 20]);
        let (alice, other) = (key(8), key(7));
        let says = |a: &str| Ok(json!({"chain": "pep", "home_address": a}));
        let nobody = || Err("arcade: not claimed on Pepecoin".to_string());
        let doge = arcade_chain::params::by_key("doge").unwrap();
        let cases = [
            ("borrowedtwo", vec![says(&alice), says(&alice)], Ok(false)),
            ("borrowedform", vec![says(&base58check(doge.p2pkh_version, &[8; 20])), says(&alice)], Ok(false)),
            // One that hasn't read the claim yet says nothing against it.
            ("borrowedlate", vec![says(&alice), nobody(), says(&alice)], Ok(false)),
            ("borrowedone", vec![says(&alice)], Ok(true)),
            ("borrowednone", vec![], Ok(true)),
            ("borrowedmute", vec![says(&alice), Err("no answer".into()), Ok(json!({"chain": "doge", "home_address": other}))], Ok(true)),
            ("borrowedother", vec![says(&alice), says(&alice), says(&other)], Err(())),
        ];
        crate::borrow::mark_for_test("pep", true);
        let got: Vec<_> = cases.iter().map(|(n, said, _)| {
            crate::shares::arcades_say(n, said.clone());
            agreed_word(node, lent, n, false, &alice)
        }).collect();
        crate::borrow::mark_for_test("pep", false);
        for ((n, _, want), got) in cases.iter().zip(got) {
            assert_eq!(got.as_ref().map(|w| w.as_ref().is_some_and(|w| w["level"] == "yellow")).map_err(|_| ()), *want, "{n}: {got:?}");
            assert!(got.is_ok() || got.unwrap_err().contains("different owners"));
        }
    }

    /// Someone paid at their own key because no proofs of theirs are known here: a keeper that has proofs, and none of that
    /// address, says otherwise.
    #[test]
    fn a_keeper_with_proofs_of_other_addresses_says_otherwise() {
        let v = json!({"proven": [["doge", "DOne", 5], ["ltc", "LOne", 6]]});
        assert!(proves_others(&v, "ltc", "LTwo") && proves_others(&v, "dgb", "DTwo"));
        assert!(!proves_others(&v, "ltc", "LOne") && !proves_others(&json!({"proven": []}), "ltc", "LTwo") && !proves_others(&json!({}), "ltc", "LTwo"));
    }

    /// A bare name held here on one chain, and on another whose tags are borrowed: the lender this arcade reads saying
    /// nobody has it there doesn't settle it, another arcade that knows a holder does. The name with its chain is paid.
    #[test]
    fn a_bare_name_someone_else_holds_on_a_borrowed_chain_is_not_paid() {
        let t = crate::sitesvc::tests::setup();
        let (node, p) = (&t.node, t.p);
        let _ = node.chain.add_indexer(p.chain_no, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        let dgb = arcade_chain::params::by_key("dgb").unwrap();
        let (mine, other) = (base58check(p.p2pkh_version, &[9; 20]), base58check(dgb.p2pkh_version, &[8; 20]));
        let nobody = || Err("arcade: @x is not claimed on DigiByte".to_string());
        let holds = |a: &str| Ok(json!({"chain": "dgb", "home_address": a}));
        let names = ["payeeone", "payeetwo", "payeesix"];
        for n in names {
            put_tag(node, p.chain_no, n, &mine);
            // What the one lender read first said, kept for a minute. (Of every such chain: another test may have one
            // borrowed just now.)
            for on in crate::chains::MESSAGE_CHAINS {
                answered_for_test(arcade_chain::params::by_key(on).unwrap(), n, None);
            }
        }
        crate::shares::arcades_say("payeeone", vec![nobody(), holds(&other)]);
        crate::shares::arcades_say("payeetwo", vec![nobody(), nobody()]);
        crate::shares::arcades_say("payeesix", vec![nobody(), Err("no answer".into())]);
        crate::borrow::mark_for_test("dgb", true);
        let pay = |n: &str| (owner_to_pay(node, n), crate::psbtbuild::pay_to(node, p, &format!("@{n}")));
        let (one, two, six, named) = (pay("payeeone"), pay("payeetwo"), pay("payeesix"), owner_to_pay(node, &format!("payeeone.{}", p.key)));
        crate::borrow::mark_for_test("dgb", false);
        assert!(one.0.unwrap_err().contains("say which") && one.1.unwrap_err().contains("say which"));
        assert!(two.0.as_ref().is_ok_and(|x| x.1 == mine && x.3.is_none()), "{:?}", two.0.map(|x| (x.1, x.3)));
        assert_eq!(two.1.unwrap().1, None);
        assert_eq!(six.0.unwrap().3.unwrap()["level"], "yellow");
        assert_eq!(six.1.unwrap().1.unwrap()["level"], "yellow");
        assert!(named.is_ok_and(|x| x.1 == mine && x.3.is_none()));
    }

    /// This arcade's own copy of a chain's tags asks nobody and says nothing.
    #[test]
    fn a_payee_read_here_has_no_caution() {
        let t = crate::sitesvc::tests::setup();
        let (node, p) = (&t.node, t.p);
        let _ = node.chain.add_indexer(p.chain_no, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        let alice = base58check(p.p2pkh_version, &[9; 20]);
        put_tag(node, p.chain_no, "alice", &alice);
        assert_eq!(agreed_word(node, p, "alice", true, &alice), Ok(None));
        // Borrowed, with nobody there to ask: it goes, with the word.
        let lent = arcade_chain::params::by_key("flop").unwrap();
        crate::borrow::mark_for_test("flop", true);
        let bob = base58check(lent.p2pkh_version, &[8; 20]);
        let word = agreed_word(node, lent, "bob", false, &bob).unwrap();
        crate::borrow::mark_for_test("flop", false);
        assert_eq!(word.unwrap()["level"], "yellow");
    }

    /// Two people, one name: @alice held by one key on the home chain and by another on Dogecoin (its ledger kept
    /// here). A plain @alice is ambiguous (each listed, to pick); `@alice.<chain>` names each one's own holder; each
    /// holds the tag only on their own chain; a payment in another coin with no proof is refused.
    #[test]
    fn one_name_two_people_on_two_chains() {
        let t = crate::sitesvc::tests::setup();
        let (node, p) = (&t.node, t.p);
        let doge = arcade_chain::params::ALL_CHAINS.iter().copied().find(|c| c.key == "doge").unwrap();
        for c in [p.chain_no, doge.chain_no] {
            let _ = node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        }
        let home_alice = base58check(p.p2pkh_version, &[1; 20]);
        let doge_alice = base58check(doge.p2pkh_version, &[2; 20]);
        put_tag(node, p.chain_no, "alice", &home_alice);
        put_tag(node, doge.chain_no, "alice", &doge_alice);
        assert!(tag_chains(node).iter().any(|c| c.key == "doge"), "Dogecoin's ledger kept: tags live there");
        let Found::Many(rows) = find(node, "@alice").unwrap() else { panic!("a plain @alice should be ambiguous") };
        assert_eq!(rows.iter().map(|(c, _)| c.key).collect::<Vec<_>>(), [p.key, "doge"]);
        assert!(owner_or_err(node, "@alice").unwrap_err().contains("say which"));
        assert!(owner_checked(node, "alice").unwrap_err().contains("say which"));
        assert_eq!(owner_or_err(node, "@alice.doge").unwrap().1, doge_alice);
        assert_eq!(owner_or_err(node, &format!("@alice.{}", p.key)).unwrap().1, home_alice);
        assert!(holds(node, "@alice.doge", &doge_alice) && !holds(node, "@alice.doge", &home_alice));
        assert!(holds(node, "@alice", &home_alice) && holds(node, "@alice", &doge_alice));
        // Claiming on each chain only looks at that chain: a free name on one is free there, whoever holds it elsewhere.
        assert!(!crate::claims::check_on(node, doge, "alice").available);
        assert!(crate::claims::check_on(node, doge, "bob").available || crate::claims::check_on(node, doge, "bob").reason.is_some_and(|r| !r.contains("taken on")));
        // Paying the Dogecoin @alice on the home chain's coin: different keys, no proof here, so refused.
        assert!(pay_address(node, p, doge, "alice", &doge_alice).is_err());
        assert_eq!(pay_address(node, doge, doge, "alice", &doge_alice).unwrap(), doge_alice);
    }

    /// Where a payment goes: the tag's own chain pays its holder; a chain deriving keys alike pays the same key; any
    /// other coin only an address the person proved (never a guess).
    #[test]
    fn payment_goes_to_the_holder_or_a_proven_address() {
        let t = crate::sitesvc::tests::setup();
        let (node, p) = (&t.node, t.p);
        let _ = node.chain.add_indexer(p.chain_no, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        let alice = base58check(p.p2pkh_version, &[9; 20]);
        assert_eq!(pay_address(node, p, p, "alice", &alice).unwrap(), alice);
        let doge = arcade_chain::params::ALL_CHAINS.iter().copied().find(|c| c.key == "doge").unwrap();
        // No ARCADE chain here: another coin's address can't be known, so it's refused.
        assert!(pay_address(node, doge, p, "alice", &alice).unwrap_err().contains("paste their address"));
        // The proofs themselves: the newest proven address on a coin, and who proved an address.
        put_proof(node, p.chain_no, "aOwner", "doge", "DOld", 5);
        put_proof(node, p.chain_no, "aOwner", "doge", "DNew", 9);
        put_proof(node, p.chain_no, "aOwner", "ltc", "LOne", 7);
        let set = crate::walletproofs::proofs_of(node, p, "aOwner").unwrap();
        let doge = arcade_chain::params::by_key("doge").unwrap();
        let proofs = Proofs::Set { arc_chain: p.chain_no, owner: "aOwner".into(), set, pay: vec![] };
        assert_eq!(identity_on(doge, p, &alice, &proofs), Some(("DNew".to_string(), true)), "the newest proof");
        assert_eq!(identity_on(arcade_chain::params::by_key("dgb").unwrap(), p, &alice, &proofs), None, "none for DigiByte: nothing guessed");
        assert_eq!(crate::walletproofs::owner_of_proven(node, p.chain_no, "ltc", "LOne").as_deref(), Some("aOwner"));
        assert_eq!(crate::walletproofs::owner_of_proven(node, p.chain_no, "ltc", "LTwo"), None);
    }

    /// A borrowed ARCADE's word on a name counts once two independent keepers say the same and none names somebody else.
    #[test]
    fn a_name_is_paid_once_two_keepers_agree() {
        let p = &arcade_chain::params::PEPECOIN_TEST;
        let (a, b) = (base58check(p.p2pkh_version, &[1; 20]), base58check(p.p2pkh_version, &[2; 20]));
        let (alice, other) = (Some(a.clone()), Some(b.clone()));
        let ok = |want: Option<&str>, said: &[Option<String>]| agree_on(p, "alice", want, said);
        assert!(ok(Some(&a), &[alice.clone(), alice.clone()]).is_ok());
        assert!(ok(Some(&a), &[alice.clone(), None, alice.clone()]).is_ok(), "one that hasn't read the claim yet");
        // Too few: said in words, with what to do.
        for (said, n) in [(vec![], "no other arcade"), (vec![alice.clone()], "only one other arcade"), (vec![None, None], "no other arcade")] {
            let why = ok(Some(&a), &said).unwrap_err();
            assert!(why.contains(n) && why.contains("use their address instead") && why.contains("Try again"), "{why}");
        }
        // The name looked up here isn't the holder others name.
        assert!(ok(Some(&b), &[alice.clone(), alice.clone()]).unwrap_err().contains("different owners"));
        assert!(ok(Some(&a), &[alice.clone(), alice.clone(), other]).unwrap_err().contains("different owners"));
        // A bare name found on another chain: nobody may hold it on ARCADE.
        assert!(ok(None, &[None, None]).is_ok() && ok(None, &[None]).is_err());
        assert!(ok(None, &[None, None, alice]).unwrap_err().contains("say which one"));
    }

    #[test]
    fn what_a_keepers_reply_says_of_a_name() {
        assert_eq!(holder_said("arctest", Ok(json!({"chain": "arctest", "home_address": "aX"}))), Some(Some("aX".into())));
        assert_eq!(holder_said("arctest", Ok(json!({"chain": "peptest", "home_address": "nX"}))), None, "another chain's tag");
        assert_eq!(holder_said("arctest", Err("@alice is not claimed on ARCADE testnet".into())), Some(None));
        assert_eq!(holder_said("arctest", Err("no answer within 30 s".into())), None);
        let v = json!({"proven": [["doge", "DOne", 5], ["ltc", "LOne", 6]]});
        let prof = json!({"address": "aAlice", "profile": {"pubkey": "ab"}});
        assert!(has_key(&prof, "aAlice", "ab") && !has_key(&prof, "aAlice", "cd") && !has_key(&prof, "aBob", "ab") && !has_key(&json!({"address": "aAlice", "profile": null}), "aAlice", "ab"));
        assert!(has_proof(&v, "doge", "DOne") && !has_proof(&v, "ltc", "DOne") && !has_proof(&json!({}), "doge", "DOne"));
    }

    /// The payment rule across chains: (a) a proven address on the coin wins; (b) proofs for other coins only: refused,
    /// unless the two chains share keys under both schemes; (c) no proofs: the shared scheme's same-key rule; and
    /// proofs that can't be read refuse wherever the schemes could disagree.
    #[test]
    fn payment_rule_proofs_first_then_same_key() {
        use arcade_chain::params::*;
        let (peptest, ltc, doge, pep) = (&PEPECOIN_TEST, &LITECOIN_MAIN, &DOGECOIN_MAIN, &PEPECOIN_MAIN);
        let holder = base58check(doge.p2pkh_version, &[5; 20]);
        let set = |v: &[(&str, &str, u64)]| Proofs::Set { arc_chain: 999, owner: "aOwner".into(), set: v.iter().map(|(c, a, h)| (c.to_string(), a.to_string(), *h)).collect(), pay: vec![] };
        // (a) proven: the newest proven address on that coin.
        assert_eq!(pay_rule(ltc, doge, "@bob", &holder, set(&[("ltc", "LOld", 1), ("ltc", "LNew", 9), ("dgb", "DGB", 3)])).unwrap(), "LNew");
        // (b) proofs, none on Litecoin: refused (Litecoin's standard key isn't Dogecoin's) ...
        assert!(pay_rule(ltc, doge, "@bob", &holder, set(&[("dgb", "DGB", 3)])).unwrap_err().contains("paste their address"));
        // ... while Dogecoin and Bitcoin-like pairs sharing keys under both schemes still pay the same key.
        assert_eq!(pay_rule(doge, &FLOPCOIN_MAIN, "@bob", &holder, set(&[("dgb", "DGB", 3)])).unwrap(), holder);
        // (c) no proofs at all: the shared scheme's same-key rule, as before.
        assert_eq!(pay_rule(ltc, doge, "@bob", &holder, Proofs::None).unwrap(), address_on(ltc, &holder).unwrap());
        assert_eq!(pay_rule(pep, doge, "@bob", &holder, Proofs::None).unwrap(), address_on(pep, &holder).unwrap());
        assert!(pay_rule(&BITCOIN_MAIN, doge, "@bob", &holder, Proofs::None).is_err(), "Bitcoin never shared Dogecoin's keys");
        // Proofs that can't be read: only where both schemes agree.
        assert!(pay_rule(ltc, doge, "@bob", &holder, Proofs::Unreadable("no".into())).is_err());
        assert_eq!(pay_rule(peptest, &LITECOIN_TEST, "@bob", &holder, Proofs::Unreadable("no".into())).unwrap(), address_on(peptest, &holder).unwrap());
        // The owner's own choice counts even where the chains share keys (test chains: #193 review M1), but only when
        // the set proves the chosen address.
        let chose = |pay: &str| Proofs::Set { arc_chain: 999, owner: "aOwner".into(), set: vec![("flop".into(), "KSeg".into(), 4)], pay: vec![("flop".into(), pay.into())] };
        assert_eq!(pay_rule(&FLOPCOIN_MAIN, doge, "@bob", &holder, chose("KSeg")).unwrap(), "KSeg");
        assert_eq!(identity_on(&FLOPCOIN_MAIN, doge, &holder, &chose("KSeg")), Some(("KSeg".to_string(), true)));
        assert_eq!(pay_rule(&FLOPCOIN_MAIN, doge, "@bob", &holder, chose("KNotProven")).unwrap(), address_on(&FLOPCOIN_MAIN, &holder).unwrap());
        // ARCADE itself: the proofs' owner.
        let on_arc = Proofs::Set { arc_chain: peptest.chain_no, owner: "aOwner".into(), set: vec![("ltc".into(), "L".into(), 1)], pay: vec![] };
        assert_eq!(pay_rule(peptest, doge, "@bob", &holder, on_arc).unwrap(), "aOwner");
    }

    fn put_profile(node: &Node, c: u16, address: &str, pubkey: &str) {
        let v = json!({"address": address, "name": pubkey, "pubkey": pubkey, "stated": true});
        node.chain.store(c).write(|w| w.put(arcade_ledger::index::PROFILE, &KeyBuf::new().u16(c).bytes(address.as_bytes()).done(), v.to_string().as_bytes())).unwrap();
    }

    /// A test arcade whose home chain stands in for ARCADE's wallet proofs, with Litecoin, DigiByte, Pepecoin and
    /// Dogecoin tag tables beside it. (node, home, ltc, dgb, pep, doge).
    fn people() -> (crate::sitesvc::tests::T, [&'static ChainParams; 4]) {
        use arcade_chain::params::*;
        let t = crate::sitesvc::tests::setup();
        TEST_PROOF_CHAIN.with(|c| c.set(Some(t.p)));
        let others = [&LITECOIN_MAIN, &DIGIBYTE_MAIN, &PEPECOIN_MAIN, &DOGECOIN_MAIN];
        for c in std::iter::once(t.p.chain_no).chain(others.iter().map(|p| p.chain_no)) {
            let _ = t.node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
            let _ = t.node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::index::ProfileIndexer));
        }
        (t, others)
    }

    /// A holder on the standard path scheme with wallet proofs: their Litecoin, DigiByte and Pepecoin addresses (other
    /// keys than their home key) are found through the proofs, for payments, profiles (messaging keys) and tags, both
    /// ways; their home key's same-key addresses on those chains are never theirs.
    #[test]
    fn a_standard_holder_is_found_through_wallet_proofs() {
        let (t, [ltc, dgb, pep, _]) = people();
        let (node, p) = (&t.node, t.p);
        let me = base58check(p.p2pkh_version, &[9; 20]);
        let (l, d, pp) = (base58check(ltc.p2pkh_version, &[21; 20]), base58check(dgb.p2pkh_version, &[22; 20]), base58check(pep.p2pkh_version, &[23; 20]));
        for (coin, a) in [("ltc", &l), ("dgb", &d), ("pep", &pp)] {
            put_proof(node, p.chain_no, &me, coin, a, 5);
        }
        // Their address on each chain, and back.
        assert_eq!(person_on(node, p, &me, ltc).as_deref(), Some(l.as_str()));
        assert_eq!(person_on_how(node, p, &me, dgb), Some((d.clone(), true)));
        assert_eq!(person_on(node, p, &me, pep).as_deref(), Some(pp.as_str()));
        for a in [&l, &d, &pp] {
            assert_eq!(home_of(node, a).as_deref(), Some(me.as_str()), "{a}");
            assert_eq!(node.home_address(a), me);
        }
        assert_eq!(person_home(node, dgb, &d).as_deref(), Some(me.as_str()));
        // Rule 3: their home key's hash on those chains is not theirs (no person known for it, left as it is).
        for c in [ltc, dgb, pep] {
            let same = address_on(c, &me).unwrap();
            assert_eq!(person_home(node, c, &same), None, "{}", c.key);
            assert_eq!(home_of(node, &same), None, "{}", c.key);
            assert_eq!(node.home_address(&same), same);
        }
        // Tags: the one their proven DigiByte address holds counts for them; one on the same-key address doesn't.
        put_tag(node, p.chain_no, "me", &me);
        put_tag(node, dgb.chain_no, "medgb", &d);
        put_tag(node, dgb.chain_no, "fake", &address_on(dgb, &me).unwrap());
        assert_eq!(of_address(node, &d).as_deref(), Some("me"));
        assert_eq!(of_address(node, &address_on(dgb, &me).unwrap()), None);
        let all: Vec<(&str, String)> = all_of_address(node, &me).into_iter().map(|(c, t)| (c.key, t)).collect();
        assert!(all.contains(&(p.key, "me".to_string())) && all.contains(&("dgb", "medgb".to_string())), "{all:?}");
        assert!(!all.iter().any(|(_, t)| t == "fake"), "{all:?}");
        assert_eq!(tag_on(node, dgb, &me).as_deref(), Some("medgb"));
        // @me and @medgb are one person.
        assert!(matches!(one_of_people(node, vec![(p, me.clone()), (dgb, d.clone())]), Found::One(..)));
        // Profiles (messaging keys) at their own address on each chain, never the same-key one.
        for (c, a, key) in [(ltc, &l, "aa"), (dgb, &d, "bb"), (pep, &pp, "cc")] {
            put_profile(node, c.chain_no, a, key);
            put_profile(node, c.chain_no, &address_on(c, &me).unwrap(), "decoy");
            let (_, here, v) = crate::msgsvc::profile_across(node, &[c], &me, |_, _, _| true).unwrap();
            assert_eq!((here.as_str(), v["pubkey"].as_str()), (a.as_str(), Some(key)), "{}", c.key);
        }
        // Payments follow the same proofs.
        assert_eq!(pay_address(node, ltc, p, "me", &me).unwrap(), l);
    }

    /// A holder on the shared scheme with no wallet proofs: the same key on every chain, as before.
    #[test]
    fn a_shared_holder_without_proofs_is_the_same_key() {
        let (t, [ltc, dgb, pep, _]) = people();
        let (node, p) = (&t.node, t.p);
        let me = base58check(p.p2pkh_version, &[7; 20]);
        put_tag(node, p.chain_no, "old", &me);
        for c in [ltc, dgb, pep] {
            let same = address_on(c, &me).unwrap();
            assert_eq!(person_on_how(node, p, &me, c), Some((same.clone(), false)), "{}", c.key);
            assert_eq!(home_of(node, &same).as_deref(), Some(me.as_str()), "{}", c.key);
            put_profile(node, c.chain_no, &same, c.key);
            let (_, here, v) = crate::msgsvc::profile_across(node, &[c], &me, |_, _, _| true).unwrap();
            assert_eq!((here.as_str(), v["pubkey"].as_str()), (same.as_str(), Some(c.key)));
        }
        put_tag(node, dgb.chain_no, "olddgb", &address_on(dgb, &me).unwrap());
        assert_eq!(of_address(node, &address_on(dgb, &me).unwrap()).as_deref(), Some("old"));
        let all: Vec<String> = all_of_address(node, &me).into_iter().map(|(_, t)| t).collect();
        assert!(all.contains(&"old".to_string()) && all.contains(&"olddgb".to_string()), "{all:?}");
        // With no ARCADE here at all (proofs can't be read), the same.
        TEST_PROOF_CHAIN.with(|c| c.set(None));
        assert_eq!(person_on(node, p, &me, dgb), address_on(dgb, &me));
        assert_eq!(node.home_address(&address_on(pep, &me).unwrap()), me);
    }

    /// A standard holder whose proofs name no address on a coin: nothing there is guessed (no address, profile, tag or
    /// payment), even where something sits at their home key's hash.
    #[test]
    fn a_standard_holder_without_a_proof_on_a_coin_is_not_guessed() {
        let (t, [ltc, _, _, doge]) = people();
        let (node, p) = (&t.node, t.p);
        let me = base58check(p.p2pkh_version, &[9; 20]);
        put_proof(node, p.chain_no, &me, "ltc", &base58check(ltc.p2pkh_version, &[21; 20]), 5);
        let same = address_on(doge, &me).unwrap();
        put_profile(node, doge.chain_no, &same, "decoy");
        put_tag(node, doge.chain_no, "decoy", &same);
        assert_eq!(person_on(node, p, &me, doge), None);
        assert!(crate::msgsvc::profile_across(node, &[doge], &me, |_, _, _| true).is_none());
        assert_eq!(tag_on(node, doge, &me), None);
        assert!(!all_of_address(node, &me).iter().any(|(_, t)| t == "decoy"));
        assert!(pay_address(node, doge, p, "me", &me).unwrap_err().contains("paste their address"));
    }

    /// An account from before the standard scheme that has published wallet proofs is found and paid where it was in
    /// v0.1.212, whatever its proofs name. There, a coin sharing the tag chain's coin type paid the same key
    /// (`pay_address`: `coin.bip44_coin_type == on.bip44_coin_type`), and a person was their key hash on every chain
    /// (`Node::home_address`, `all_of_address`); proofs were asked only where the coin types differed, newest first.
    /// PR 97 let any proof on the coin win, so an imported wallet's proof moved the holder's payments and identity
    /// even between chains that share keys under both schemes.
    #[test]
    fn a_shared_holder_with_proofs_stays_where_v0_1_212_had_them() {
        use arcade_chain::params::*;
        let (t, [ltc, _, _, doge]) = people();
        let (node, p) = (&t.node, t.p);
        let (ltct, dgbt, flop) = (&LITECOIN_TEST, &DIGIBYTE_TEST, &FLOPCOIN_MAIN);
        assert!(same_keys(p, ltct) && same_keys(p, dgbt) && same_keys(doge, flop) && !same_keys(doge, &KOTIA_MAIN) && !same_keys(doge, ltc));
        // The holder: @old on the home chain, proofs published with their profile. The set names an imported
        // Litecoin-testnet wallet (another key, proven later than everything else) beside their own addresses.
        let me = base58check(p.p2pkh_version, &[7; 20]);
        put_tag(node, p.chain_no, "old", &me);
        let imported = base58check(ltct.p2pkh_version, &[31; 20]);
        put_proof(node, p.chain_no, &me, ltct.key, &address_on(ltct, &me).unwrap(), 5);
        put_proof(node, p.chain_no, &me, ltct.key, &imported, 9);
        put_proof(node, p.chain_no, &me, dgbt.key, &base58check(dgbt.p2pkh_version, &[32; 20]), 9);
        assert!(matches!(proofs_for(node, p, &me), Proofs::Set { .. }), "the proofs are found");
        for c in [ltct, dgbt] {
            // v0.1.212: the same coin type as the tag's chain, so the same key's address.
            let was = address_on(c, &me).unwrap();
            assert_eq!(pay_address(node, c, p, "old", &me).unwrap(), was, "paid on {}", c.key);
            assert_eq!(person_on_how(node, p, &me, c), Some((was.clone(), false)), "identified on {}", c.key);
            assert_eq!(person_home(node, c, &was).as_deref(), Some(me.as_str()));
            assert_eq!(node.home_address(&was), me);
        }
        // The imported wallet is still theirs (whoever proved an address is its person); it just isn't where they're paid.
        assert_eq!(person_home(node, ltct, &imported).as_deref(), Some(me.as_str()));
        // The rule itself, between mainnet chains sharing keys under both schemes (Dogecoin beside Flopcoin), and when the
        // coin is the chain the proofs are on: the same key, never the proofs' pick.
        let holder = base58check(doge.p2pkh_version, &[5; 20]);
        let set = |v: &[(&str, String, u64)]| Proofs::Set { arc_chain: flop.chain_no, owner: "aOwner".into(), set: v.iter().map(|(c, a, h)| (c.to_string(), a.clone(), *h)).collect(), pay: vec![] };
        let other = base58check(flop.p2pkh_version, &[33; 20]);
        let same = address_on(flop, &holder).unwrap();
        assert_eq!(pay_rule(flop, doge, "@bob", &holder, set(&[("flop", other.clone(), 9)])).unwrap(), same);
        assert_eq!(identity_on(flop, doge, &holder, &set(&[("flop", other.clone(), 9)])), Some((same, false)));
        // Where v0.1.212 paid the same key and the keys can now differ (Dogecoin's holder paid in Litecoin: one coin type
        // under the shared scheme, two under the standard one), the proofs decide, and a shared holder's set names
        // that same key: still paid there, though an imported Litecoin wallet was proven later.
        let (same_ltc, imported_ltc) = (address_on(ltc, &holder).unwrap(), base58check(ltc.p2pkh_version, &[34; 20]));
        let both = set(&[("ltc", imported_ltc.clone(), 9), ("ltc", same_ltc.clone(), 5)]);
        assert_eq!(identity_on(ltc, doge, &holder, &both), Some((same_ltc.clone(), true)));
        assert_eq!(pay_rule(ltc, doge, "@bob", &holder, both).unwrap(), same_ltc);
        // A standard holder's set doesn't name the same key: their proven address, as PR 97 intends.
        assert_eq!(pay_rule(ltc, doge, "@bob", &holder, set(&[("ltc", imported_ltc.clone(), 9)])).unwrap(), imported_ltc);
    }

    /// Several proofs on one coin from one block: one answer, whatever order the set is read in (this arcade's own
    /// tables come in key order, a keeper's copy as it sends them): the greatest address, which is what the own
    /// tables gave in v0.1.212 (`proven_on`: the last of the newest in key order).
    #[test]
    fn proofs_from_one_block_give_one_answer_in_any_order() {
        use arcade_chain::params::*;
        let (ltc, doge) = (&LITECOIN_MAIN, &DOGECOIN_MAIN);
        let holder = base58check(doge.p2pkh_version, &[5; 20]);
        let rows = [("ltc", "LaaaOne", 7u64), ("ltc", "LzzzTwo", 7), ("ltc", "LmmmOld", 3), ("dgb", "DGB", 9)];
        let set = |order: &[usize]| Proofs::Set { arc_chain: 999, owner: "aOwner".into(), set: order.iter().map(|i| (rows[*i].0.to_string(), rows[*i].1.to_string(), rows[*i].2)).collect(), pay: vec![] };
        for order in [[0, 1, 2, 3], [1, 0, 2, 3], [3, 2, 1, 0], [2, 1, 3, 0]] {
            assert_eq!(pay_rule(ltc, doge, "@bob", &holder, set(&order)).unwrap(), "LzzzTwo", "{order:?}");
            assert_eq!(identity_on(ltc, doge, &holder, &set(&order)), Some(("LzzzTwo".to_string(), true)), "{order:?}");
        }
        // And as this arcade's own tables hold them (what v0.1.212 read).
        let t = crate::sitesvc::tests::setup();
        let _ = t.node.chain.add_indexer(t.p.chain_no, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        for (c, a, h) in rows {
            put_proof(&t.node, t.p.chain_no, "aOwner", c, a, h);
        }
        let own = crate::walletproofs::proven(&t.node, t.p.chain_no, "aOwner");
        assert_eq!(own.iter().filter(|(c, ..)| c == "ltc").max_by_key(|(.., h)| *h).map(|(_, a, _)| a.as_str()), Some("LzzzTwo"), "v0.1.212's proven_on");
        assert_eq!(proven_address(&own, ltc, &holder, &[]).as_deref(), Some("LzzzTwo"));
    }

    /// A set naming a slot's every address type pays to its Legacy address, whatever sorts last.
    #[test]
    fn a_payment_goes_to_the_proven_legacy_address() {
        use arcade_chain::params::*;
        let (ltc, doge) = (&LITECOIN_MAIN, &DOGECOIN_MAIN);
        let holder = base58check(doge.p2pkh_version, &[5; 20]);
        let legacy = base58check(ltc.p2pkh_version, &[6; 20]);
        let nested = base58check(ltc.p2sh_version, &[7; 20]);
        let native = arcade_ledger::address::bech32::encode_segwit("ltc", 0, &[6; 20]);
        let rows = [(legacy.clone(), 7u64), (nested, 7), (native, 7)];
        for order in [[0, 1, 2], [2, 1, 0], [1, 2, 0]] {
            let set: Vec<(String, String, u64)> = order.iter().map(|i| ("ltc".to_string(), rows[*i].0.clone(), rows[*i].1)).collect();
            assert_eq!(proven_address(&set, ltc, &holder, &[]).as_deref(), Some(legacy.as_str()), "{order:?}");
            // The owner chose Native SegWit: paid there; a choice the set doesn't prove, or on another coin, counts not.
            let chose = |a: &str, c: &str| vec![(c.to_string(), a.to_string())];
            assert_eq!(proven_address(&set, ltc, &holder, &chose(&rows[2].0, "ltc")), Some(rows[2].0.clone()), "{order:?}");
            assert_eq!(proven_address(&set, ltc, &holder, &chose("ltc1qnotproven", "ltc")).as_deref(), Some(legacy.as_str()));
            assert_eq!(proven_address(&set, ltc, &holder, &chose(&rows[2].0, "dgb")).as_deref(), Some(legacy.as_str()));
        }
        // No Legacy proof: the newest, then the greatest, as before.
        let set = vec![("ltc".to_string(), rows[1].0.clone(), 7), ("ltc".to_string(), rows[2].0.clone(), 7)];
        assert_eq!(proven_address(&set, ltc, &holder, &[]), Some(rows[2].0.clone()));
    }

    #[test]
    fn an_address_on_another_chain_is_the_same_key() {
        let home = &arcade_chain::params::PEPECOIN_TEST;
        let a = base58check(home.p2pkh_version, &[7; 20]);
        let arc = crate::arcsvc::params_for("arctest").or_else(|| arcade_chain::params::ALL_CHAINS.iter().copied().find(|p| p.key == "doge")).unwrap();
        let b = address_on(arc, &a).unwrap();
        assert_ne!(a, b, "another version byte");
        assert_eq!(key_hash(&a), key_hash(&b));
        assert_eq!(address_on(home, &b).as_deref(), Some(a.as_str()));
        assert!(address_on(home, "not an address").is_none());
        // A script address with the same 20 bytes is not that key, and has no address elsewhere.
        let ltc = &arcade_chain::params::LITECOIN_MAIN;
        let nested = base58check(ltc.p2sh_version, &[7; 20]);
        assert!(!same_key(&nested, &a) && address_on(home, &nested).is_none() && same_key(&nested, &nested));
        // ARCADE's own addresses are keys' on both its networks.
        for net in ["arc", "arctest"] {
            if let Some(p) = crate::arcsvc::params_for(net) {
                assert!(same_key(&base58check(p.p2pkh_version, &[7; 20]), &a), "{net}");
            }
        }
    }
}
