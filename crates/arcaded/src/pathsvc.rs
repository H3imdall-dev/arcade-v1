//! Address path schemes (docs/WALLET.md "Address paths"): which coin type an account's keys use, and coins sitting at
//! the other scheme's paths.
//!
//! - Shared: ARCADE's first scheme, Dogecoin's coin type 3 on every mainnet coin but Bitcoin. Every account made before
//!   the standard scheme stays on it, so its @tags and coins stay where they are.
//! - Standard: each coin's registered SLIP-0044 number, as other wallets derive. New words made here.
//!
//! Restored words: the scheme is found from what the chains show ([`detect`]): wallet proofs naming one scheme's
//! addresses, else history at one scheme's addresses and none at the other's, else an @tag held by the home key that
//! both schemes share (an account made before the standard scheme). When none of that tells, nothing is guessed: the
//! restore is refused with code `paths_unknown` (Martin's review of PR 97: a silent Standard left an ARCADE user's coins
//! out of sight on a fresh install) and the caller says which (`paths`). An account's scheme can be switched later
//! (`wallet.paths_set`), and `wallet.paths {check: true}` looks at the chains again.
//!
//! `wallet.other_paths` lists coins of the active account sitting at the other scheme's paths (and, for a Standard
//! account, at its home key's hash on each chain, where a payment made by the old same-key rule would land);
//! `wallet.other_paths_move` sends one such address's coins to the account's own address.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_wallet::keys::{coin_type, kind_key, kinds_for, p2pkh_address, tag_key, AddrKind, Paths};
use arcade_wallet::secp256k1::{PublicKey, SecretKey, SECP256K1};
use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};

type R = Result<Value, String>;

/// A `paths` request parameter: "shared" (or "arcade": words from ARCADE), "standard" (or "other": words from another
/// wallet). None when not given.
pub fn parse(s: Option<&str>) -> Result<Option<Paths>, String> {
    match s.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => match s.to_ascii_lowercase().as_str() {
            "arcade" => Ok(Some(Paths::Shared)),
            "other" => Ok(Some(Paths::Standard)),
            x => Paths::from_id(x).map(Some).ok_or_else(|| "paths is \"shared\" (words from ARCADE) or \"standard\" (words from another wallet)".into()),
        },
    }
}

/// The words other wallets need to find an account's coins, by its scheme (shown with the words).
pub fn other_wallets_note(paths: Paths) -> &'static str {
    match paths {
        Paths::Shared => "In other wallets use coin type 3 (Dogecoin's) for every coin except Bitcoin.",
        Paths::Standard => "Works in standard wallets.",
    }
}

/// Whether the chain is read here well enough to tell an address's coins: kept with its address index, or borrowed.
fn readable(node: &Node, p: &'static ChainParams) -> bool {
    (crate::chains::kept(node, p) && node.chain.addresses_on(p.chain_no).unwrap_or(false)) || crate::borrow::is_borrowed(p.key)
}

/// Has `script` ever been used on `p` (a coin received), as far as this arcade can see: None when it can't tell.
fn seen(node: &Node, p: &'static ChainParams, address: &str, script: &[u8]) -> Option<bool> {
    if crate::chains::kept(node, p) && node.chain.addresses_on(p.chain_no).unwrap_or(false) {
        return node.chain.history_count_for_script(p.chain_no, script).ok().map(|n| n > 0);
    }
    if crate::borrow::is_borrowed(p.key) {
        return crate::borrow::lender_coins(node, p, &[address.to_string()]).ok().map(|c| !c.is_empty());
    }
    None
}

/// The confirmed balance of `script` on `p` as this arcade can read it (its own index, or a lender's): None when it
/// can't tell.
pub fn script_balance(node: &Node, p: &'static ChainParams, script: &[u8]) -> Option<u64> {
    if crate::chains::kept(node, p) && node.chain.addresses_on(p.chain_no).unwrap_or(false) {
        return node.chain.balance_for_script(p.chain_no, script).ok();
    }
    if crate::borrow::is_borrowed(p.key) {
        let a = arcade_ledger::address::address_of(script, p)?;
        return crate::borrow::lender_coins(node, p, &[a]).ok().map(|c| c.iter().map(|c| c.value).sum());
    }
    None
}

fn pubkey(sk: &SecretKey) -> PublicKey {
    PublicKey::from_secret_key(SECP256K1, sk)
}

/// Tag slot 0's Legacy address on `p` for these words under `paths`.
fn first_address(seed: &[u8], p: &ChainParams, paths: Paths) -> Option<String> {
    tag_key(seed, coin_type(p, paths), 0).ok().map(|x| p2pkh_address(&x.public(), p.p2pkh_version))
}

/// What the holder's published wallet proofs say: the proofs of the ARCADE owner of the home key (each scheme's, where
/// they differ) compared with the addresses each scheme derives.
enum ByProofs {
    /// They point at one scheme.
    Scheme(Paths, String),
    /// They were read, and there are none (or none on a coin where the schemes differ).
    Nothing,
    /// They can't be read here (no ARCADE, or no keeper answering).
    Unread,
}

fn by_proofs(node: &Node, seed: &[u8], home: &'static ChainParams) -> ByProofs {
    match by_proofs_read(node, seed, home) {
        Some(Some((s, why))) => ByProofs::Scheme(s, why),
        Some(None) => ByProofs::Nothing,
        None => ByProofs::Unread,
    }
}

/// None: unreadable; Some(None): read, nothing that tells; Some(Some(..)): the scheme they name.
fn by_proofs_read(node: &Node, seed: &[u8], home: &'static ChainParams) -> Option<Option<(Paths, String)>> {
    // Tests have no ARCADE service: the home chain's own tables stand in (as in crate::walletproofs::proofs_of).
    let arc = if cfg!(test) { home } else { crate::arcsvc::defined().filter(|p| crate::arcsvc::usable(p))? };
    let mut score = [0usize; 2];
    let mut owners: Vec<String> = Vec::new();
    for s in [Paths::Shared, Paths::Standard] {
        let a = first_address(seed, home, s)?;
        let Some(o) = crate::hometag::address_on(arc, &a) else { continue };
        if !owners.contains(&o) {
            owners.push(o);
        }
    }
    for owner in owners {
        for (coin, address, _) in crate::walletproofs::proofs_of(node, arc, &owner)? {
            let Some(p) = arcade_chain::params::by_key(&coin) else { continue };
            if p.bip44_coin_type == p.slip44_coin_type {
                continue; // both schemes give this coin the same keys: it tells nothing
            }
            for (i, s) in [Paths::Shared, Paths::Standard].into_iter().enumerate() {
                let hit = (0..4u32).any(|idx| {
                    tag_key(seed, coin_type(p, s), idx).is_ok_and(|x| crate::coinsend::key_scripts(p, &x.public()).iter().any(|(a, _)| *a == address))
                });
                if hit {
                    score[i] += 1;
                }
            }
        }
    }
    Some(match (score[0] > 0, score[1] > 0) {
        (true, false) => Some((Paths::Shared, "its wallet proofs name the shared-path addresses".into())),
        (false, true) => Some((Paths::Standard, "its wallet proofs name the standard-path addresses".into())),
        _ => None,
    })
}

/// What history at the two schemes' addresses says about restored words.
#[derive(Debug, PartialEq, Eq)]
enum History {
    /// One scheme's addresses were used and the other's were not: that scheme.
    Says(Paths, &'static str),
    /// It doesn't tell (the words why): the caller is asked.
    Unsure(&'static str),
    /// No history at either.
    Nothing,
}

/// [`detect`]'s history rule. `used`: history found at the [shared, standard] addresses; `blind`: some lookup for that
/// scheme wasn't answered; `proofs_read`: the account's wallet proofs could be read (and name no scheme).
///
/// History at one scheme only says "that scheme" when the other side is known to be empty: every lookup for it
/// answered, and the wallet proofs were read. Words can have old coins at the shared paths and be a standard account
/// since; its proofs say so, so while they can't be read (a fresh install, ARCADE not reached yet) one-sided history
/// is not trusted, and neither is "none" from a chain that didn't answer (PR 97 re-review, F6). Then nothing is
/// guessed: the caller is asked (`paths_unknown`).
fn by_history(used: [bool; 2], blind: [bool; 2], proofs_read: bool) -> History {
    let (says, other, why) = match used {
        [true, true] => return History::Unsure("both the shared-path and the standard-path addresses have history"),
        [false, false] => return History::Nothing,
        [true, false] => (Paths::Shared, 1, "the shared-path addresses have history, the standard ones none"),
        [false, true] => (Paths::Standard, 0, "the standard-path addresses have history, the shared ones none"),
    };
    if !proofs_read {
        return History::Unsure("only one scheme's addresses have history, and this account's wallet proofs, which would say for sure, can't be read here yet");
    }
    if blind[other] {
        return History::Unsure("only one scheme's addresses have history so far, and not every chain answered for the other scheme's");
    }
    History::Says(says, why)
}

/// How long restore detection waits for lenders of borrowed chains.
const DETECT_WAIT: std::time::Duration = std::time::Duration::from_secs(6);

/// The scheme restored words most likely use, with the reasons (`{paths, why, shared: {...}, standard: {...}}`). None
/// (`paths` null) when the chains read here don't tell.
pub fn detect(node: &Node, phrase: &str) -> Result<(Option<Paths>, Value), String> {
    let seed = arcade_wallet::keys::seed_from_phrase(phrase).map_err(|e| e.to_string())?;
    let home = node.ledger_home();
    let sides = |s: Paths| {
        let a = first_address(&seed[..], home, s).unwrap_or_default();
        json!({"address": a, "tag": crate::hometag::of_address(node, &a)})
    };
    let mut ev = json!({"home": home.key, "shared": sides(Paths::Shared), "standard": sides(Paths::Standard)});
    let done = |paths: Option<Paths>, why: &str, mut ev: Value| -> Result<(Option<Paths>, Value), String> {
        ev["paths"] = json!(paths.map(Paths::id));
        ev["why"] = json!(why);
        Ok((paths, ev))
    };
    let proofs = by_proofs(node, &seed[..], home);
    if let ByProofs::Scheme(s, why) = &proofs {
        return done(Some(*s), why, ev);
    }
    // History on the chains where the two schemes give different keys: the home chain first, then each chain read here.
    let mut used = [false; 2];
    // A scheme some lookup didn't answer for (a chain that couldn't be read just now, a lender that was too slow):
    // "no history" there is not known.
    let mut blind = [false; 2];
    let mut looked = Vec::new();
    // (scheme, chain, address, script) to look up: kept chains answer at once; borrowed ones ask lenders, at once and
    // for at most DETECT_WAIT (the words are saved only after this, and a restore must answer quickly).
    let mut jobs: Vec<(usize, &'static ChainParams, String, Vec<u8>)> = Vec::new();
    let chains = std::iter::once(home).chain(arcade_chain::params::ALL_CHAINS.iter().copied().filter(|p| p.chain_no != home.chain_no));
    for p in chains.filter(|p| coin_type(p, Paths::Shared) != coin_type(p, Paths::Standard)) {
        if p.chain_no != home.chain_no && !readable(node, p) {
            continue;
        }
        looked.push(p.key);
        for (i, s) in [Paths::Shared, Paths::Standard].into_iter().enumerate() {
            let Some(a) = first_address(&seed[..], p, s) else { continue };
            let Some(script) = arcade_ledger::address::script_for_address(p, &a) else { continue };
            if p.chain_no == home.chain_no && crate::hometag::of_address(node, &a).is_some() {
                used[i] = true;
            }
            jobs.push((i, p, a, script));
        }
    }
    let (now, later): (Vec<_>, Vec<_>) = jobs.into_iter().partition(|(_, p, ..)| !crate::borrow::is_borrowed(p.key) || crate::chains::kept(node, p));
    for (i, p, a, script) in now {
        match seen(node, p, &a, &script) {
            Some(true) => used[i] = true,
            Some(false) => {}
            None => blind[i] = true,
        }
    }
    match node.me.get().and_then(|w| w.upgrade()) {
        Some(me) if !later.is_empty() => {
            let (tx, rx) = std::sync::mpsc::channel();
            // How many answers each scheme still owes: what is left when the wait ends was not answered.
            let mut owed = [0usize; 2];
            for (i, p, a, script) in later {
                owed[i] += 1;
                let (tx, me) = (tx.clone(), me.clone());
                std::thread::spawn(move || {
                    let _ = tx.send((i, seen(&me, p, &a, &script)));
                });
            }
            drop(tx);
            let until = std::time::Instant::now() + DETECT_WAIT;
            while owed != [0, 0] {
                let Some(left) = until.checked_duration_since(std::time::Instant::now()) else { break };
                match rx.recv_timeout(left) {
                    Ok((i, answer)) => {
                        owed[i] -= 1;
                        match answer {
                            Some(true) => used[i] = true,
                            Some(false) => {}
                            None => blind[i] = true,
                        }
                    }
                    Err(_) => break,
                }
            }
            for i in 0..2 {
                blind[i] |= owed[i] > 0;
            }
        }
        // Nobody to ask the lenders through (a bare node): those lookups were not answered.
        _ => {
            for (i, ..) in &later {
                blind[*i] = true;
            }
        }
    }
    ev["looked"] = json!(looked);
    match by_history(used, blind, !matches!(proofs, ByProofs::Unread)) {
        History::Says(s, why) => return done(Some(s), why, ev),
        History::Unsure(why) => return done(None, why, ev),
        History::Nothing => {}
    }
    // The home key is the same under both schemes (ARCADE, test chains) and holds an @tag, and its wallet proofs were
    // read and there are none: an account made before the standard scheme (a standard one claims its @tag only after its
    // proofs are in a block, crate::claims::start_on). Proofs that can't be read here tell nothing.
    if ev["shared"]["address"] == ev["standard"]["address"] && !ev["shared"]["tag"].is_null() && matches!(proofs, ByProofs::Nothing) {
        return done(Some(Paths::Shared), "its @tag was claimed with no wallet proofs: an account made before standard paths", ev);
    }
    let why = if looked.len() <= 1 { "no chain read here yet can tell" } else { "no history at either path on the chains read here" };
    done(None, why, ev)
}

/// The error text (code `paths_unknown`, crate::api::error_code) when restored words' scheme can't be found.
pub const UNKNOWN: &str = "paths_unknown: this arcade can't tell yet whether these words come from ARCADE or from another wallet. \
Say which (\"Words from ARCADE\" or \"Words from another wallet\"); you can switch later in Options";

/// The scheme for words being added here: `asked` when the request says, else [`detect`]ed. (scheme, evidence).
/// Refused (`paths_unknown`, [`UNKNOWN`]) when the chains don't tell: never a silent default.
pub fn for_restore(node: &Node, phrase: &str, asked: Option<Paths>) -> Result<(Paths, Value), String> {
    if let Some(s) = asked {
        return Ok((s, json!({"paths": s.id(), "why": "chosen"})));
    }
    match detect(node, phrase)? {
        (Some(s), ev) => Ok((s, ev)),
        (None, ev) => Err(format!("{UNKNOWN} ({})", ev["why"].as_str().unwrap_or("nothing found"))),
    }
}

/// `wallet.paths {check?}`: the active account's scheme and what other wallets need; with `check`, what the chains
/// read here point at now (`detected`), and `differs` when that is the other scheme (Wallet offers the switch); also
/// each coin's first address under both schemes (`coins`) and what stands in the way of a switch (`blockers`).
pub fn status(node: &Node, check: bool) -> R {
    let paths = node.app.paths().map_err(|e| e.to_string())?;
    let mut out = json!({"paths": paths.id(), "paths_note": other_wallets_note(paths), "has_wallet": node.app.has_wallet().unwrap_or(false),
                         "proofs_conflict": crate::walletproofs::conflict(node)});
    if check && out["has_wallet"] == true {
        let phrase = node.app.phrase().map_err(|e| e.to_string())?;
        let (found, ev) = detect(node, &phrase)?;
        out["differs"] = json!(found.is_some_and(|f| f != paths));
        out["detected"] = ev;
        out["coins"] = coins_both(node)?;
        out["blockers"] = json!(blockers(node)?.iter().map(|b| json!({"kind": b.kind, "what": b.what, "todo": b.todo})).collect::<Vec<_>>());
    }
    Ok(out)
}

/// What stands in the way of switching the active account's scheme now, in words (None: nothing). On every coin where
/// the two schemes differ the account's key changes with the switch, so work that was started with the old key must
/// be over first (PR 97 re-review, F1):
/// - a swap still running: its lock names the old key, and its claim or refund is signed with it (crate::swaps);
/// - an open order (the swap book's, a DigiDollar order): a taker's lock would name a key this account no longer signs
///   with;
/// - an @tag claim on its way on a chain where the schemes differ: it is paid from, and lands on, the old key.
///
/// An @tag already held on such a chain is refused by the switch itself (arcade_app::AppDb::set_paths, inside its one
/// write); it is named here too, so the owner hears of everything at once.
fn switch_blocked(node: &Node) -> Result<Option<String>, String> {
    let open = blockers(node)?;
    if open.is_empty() {
        return Ok(None);
    }
    let open: Vec<String> = open.iter().map(|b| format!("{} ({})", b.what, b.todo)).collect();
    Ok(Some(format!("not switched: this account still has {}. Their keys are this scheme's: after a switch they could not be signed for. Nothing was changed", open.join("; "))))
}

/// One thing in the way of a switch ([`switch_blocked`]): its kind (swap, order, dd_order, claim, tag), what it is and
/// what to do about it, in words. `wallet.paths` lists them so Wallet can show a checklist before the switch is asked.
struct Blocker {
    kind: &'static str,
    what: String,
    todo: &'static str,
}

fn blockers(node: &Node) -> Result<Vec<Blocker>, String> {
    let account = node.app.active_account();
    let mut open: Vec<Blocker> = Vec::new();
    let n = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let (swaps, orders) = crate::swaps::open_for(node, &account);
    if swaps > 0 {
        open.push(Blocker { kind: "swap", what: n(swaps, "swap still running", "swaps still running"), todo: "it finishes or is refunded by itself: see Swaps" });
    }
    if orders > 0 {
        open.push(Blocker { kind: "order", what: n(orders, "open swap order", "open swap orders"), todo: "cancel it, or wait until it is taken and finished" });
    }
    let dd = crate::ddmarket::orders(node, None, false).iter().filter(|o| o["account"].as_str().is_none_or(|a| a == account)).count();
    if dd > 0 {
        open.push(Blocker { kind: "dd_order", what: n(dd, "open DigiDollar order", "open DigiDollar orders"), todo: "cancel it, or wait until it is filled" });
    }
    // Claims are kept per arcade and signed by the account in use (crate::claims::advance_one).
    for c in node.app.claims().map_err(|e| e.to_string())? {
        if matches!(c.status, arcade_app::ClaimStatus::Checking | arcade_app::ClaimStatus::Funding | arcade_app::ClaimStatus::Sent) && arcade_app::schemes_differ(c.chain) {
            let on = arcade_chain::params::ALL_CHAINS.iter().find(|p| p.chain_no == c.chain).map_or("another chain", |p| p.name);
            open.push(Blocker { kind: "claim", what: format!("the claim for @{} on {on}", c.tag), todo: "wait until it is confirmed or has failed" });
        }
    }
    for (chain, tag) in node.app.tags_on_differing_chains().map_err(|e| e.to_string())? {
        let on = arcade_chain::params::ALL_CHAINS.iter().find(|p| p.chain_no == chain).map_or("another chain", |p| p.name);
        open.push(Blocker {
            kind: "tag",
            what: format!("@{tag} held on {on}, where the two schemes give different keys"),
            todo: "this wallet would no longer hold its key: keep this scheme while you hold it",
        });
    }
    Ok(open)
}

/// Per mainnet coin, this account's first address under each scheme and whether a switch changes it (Wallet's Address
/// type table): every coin, so the owner sees which stay the same as well as which change.
fn coins_both(node: &Node) -> Result<Value, String> {
    let (seed, paths) = seed(node)?;
    let rows: Vec<Value> = arcade_chain::params::ALL_CHAINS
        .iter()
        .filter(|p| p.bip44_coin_type != 1 || p.slip44_coin_type != 1)
        .map(|p| {
            json!({"key": p.key, "name": p.name, "changes": p.bip44_coin_type != p.slip44_coin_type,
                   "now": first_address(&seed[..], p, paths), "other": first_address(&seed[..], p, paths.other())})
        })
        .collect();
    Ok(json!(rows))
}

/// `wallet.paths_set {paths}`: switch the active account to the other scheme (the same words; the other scheme's
/// addresses from now on). The signer gets the words with the new scheme. An @tag on ARCADE, the test chains, Bitcoin
/// or Dogecoin stays (their key is the same under both schemes). Coins left at the old scheme's addresses show in
/// `wallet.other_paths`.
///
/// Refused, with what is open, while the account has a swap still running, an open order, an @tag claim on its way on
/// a chain where the schemes differ, or an @tag held on such a chain ([`switch_blocked`]).
pub fn set(node: &Node, paths: Paths) -> R {
    let was = node.app.paths().map_err(|e| e.to_string())?;
    if was != paths {
        if let Some(why) = switch_blocked(node)? {
            return Err(why);
        }
        // One write: words, scheme and forgotten rows (and its own refusal for a held tag).
        node.app.set_paths(paths).map_err(|e| e.to_string())?;
        // The signer's own sealed copy follows; were this cut off, the next start copies it again (main.rs).
        let (words, now) = node.app.words().map_err(|e| e.to_string())?;
        crate::signer::publish(&node.home, &node.app.active_account(), &words, now);
        // A proof conflict found under the old scheme says nothing about the new one.
        crate::walletproofs::forget_conflict(node);
    }
    Ok(json!({"paths": paths.id(), "was": was.id(), "changed": was != paths, "paths_note": other_wallets_note(paths)}))
}

// ---------------------------------------------------------------- coins at other paths

/// One address of the active account's words outside its own scheme: where it is and the key that spends it.
struct Find {
    p: &'static ChainParams,
    address: String,
    script: Vec<u8>,
    key: SecretKey,
    path: String,
    why: &'static str,
}

/// Every address worth looking at on `p` for the account in use: each tag slot's (at least slot 0) of every kind under
/// the other scheme, and for a Standard account its home key's hash on `p` (old same-key payments). Its own addresses
/// are left out.
fn finds_on(node: &Node, seed: &[u8], paths: Paths, p: &'static ChainParams) -> Vec<Find> {
    let own_ct = coin_type(p, paths);
    let other_ct = coin_type(p, paths.other());
    let own: Vec<Vec<u8>> = crate::coinsend::own_scripts(node, p).unwrap_or_default().into_iter().map(|(_, s)| s).collect();
    let mut out: Vec<Find> = Vec::new();
    let push = |out: &mut Vec<Find>, address: String, script: Vec<u8>, key: SecretKey, path: String, why: &'static str| {
        if !own.contains(&script) && !out.iter().any(|f| f.script == script) {
            out.push(Find { p, address, script, key, path, why });
        }
    };
    if other_ct != own_ct {
        let slots = node.app.tag_keys(p.chain_no).map(|k| k.iter().map(|k| k.index + 1).max().unwrap_or(1)).unwrap_or(1).clamp(1, 8);
        for idx in 0..slots {
            for &kind in kinds_for(p) {
                let Ok(x) = kind_key(seed, kind, other_ct, idx) else { continue };
                for (a, sc) in crate::coinsend::kind_scripts(p, kind, &x.public()) {
                    push(&mut out, a, sc, x.key, kind.path(other_ct, idx), "other_scheme");
                }
            }
        }
    }
    if paths == Paths::Standard {
        let home = node.ledger_home();
        let home_ct = coin_type(home, paths);
        if home_ct != own_ct {
            if let Ok(x) = tag_key(seed, home_ct, 0) {
                for (a, sc) in crate::coinsend::key_scripts(p, &x.public()) {
                    push(&mut out, a, sc, x.key, AddrKind::Legacy.path(home_ct, 0), "home_key");
                }
            }
        }
    }
    out
}

/// The active account's seed and path scheme, from one read of its words.
fn seed(node: &Node) -> Result<(impl std::ops::Deref<Target = [u8; 64]>, Paths), String> {
    let (words, paths) = node.app.words().map_err(|e| e.to_string())?;
    Ok((arcade_wallet::keys::seed_from_phrase(&words).map_err(|e| e.to_string())?, paths))
}

/// `wallet.other_paths {chain?}`: per chain read here, the active account's addresses at the other scheme's paths
/// (and a Standard account's home-key addresses) that hold coins.
pub fn other_paths(node: &Node, chain: Option<&str>) -> R {
    let chains: Vec<&'static ChainParams> = match chain.filter(|c| !c.is_empty()) {
        Some(k) => vec![arcade_chain::params::by_key(k).ok_or_else(|| format!("unknown chain {k}"))?],
        None => arcade_chain::params::ALL_CHAINS.to_vec(),
    };
    other_paths_on(node, &chains)
}

fn other_paths_on(node: &Node, chains: &[&'static ChainParams]) -> R {
    let (seed, paths) = seed(node)?;
    let (mut found, mut unread, mut looked) = (Vec::new(), Vec::new(), 0usize);
    for p in chains.iter().copied() {
        let finds = finds_on(node, &seed[..], paths, p);
        if finds.is_empty() {
            continue;
        }
        if !readable(node, p) {
            unread.push(p.key);
            continue;
        }
        looked += finds.len();
        let balances: Vec<Option<u64>> = if crate::borrow::is_borrowed(p.key) && !crate::chains::kept(node, p) {
            // One lender scan for the chain's addresses.
            let addrs: Vec<String> = finds.iter().map(|f| f.address.clone()).collect();
            match crate::borrow::lender_coins(node, p, &addrs) {
                Ok(coins) => finds.iter().map(|f| Some(coins.iter().filter(|c| c.script == f.script).map(|c| c.value).sum())).collect(),
                Err(_) => {
                    unread.push(p.key);
                    continue;
                }
            }
        } else {
            finds.iter().map(|f| script_balance(node, p, &f.script)).collect()
        };
        for (f, b) in finds.iter().zip(balances) {
            if let Some(b) = b.filter(|b| *b > 0) {
                found.push(json!({"chain": p.key, "address": f.address, "path": f.path, "why": f.why, "balance": b, "unit": crate::explorer::unit(p)}));
            }
        }
    }
    Ok(json!({"paths": paths.id(), "other": paths.other().id(), "found": found, "looked": looked, "unread": unread,
              "note": other_wallets_note(paths)}))
}

/// The spendable coins of one find: confirmed, mature, not spent by a waiting transaction, no inscription on them.
fn coins_of(node: &Node, f: &Find) -> Result<Vec<Utxo>, String> {
    let p = f.p;
    let mut coins = Vec::new();
    if crate::chains::kept(node, p) && node.chain.addresses_on(p.chain_no).unwrap_or(false) && !crate::arcsvc::runs(p) {
        let tip = node.chain.tip(p.chain_no).map_err(|e| e.to_string())?.map(|t| t.height).unwrap_or(0);
        for (op, value, _) in node.chain.coins_for_script(p, &f.script).map_err(|e| e.to_string())? {
            if node.chain.mempool_spender(p.chain_no, &op).map_err(|e| e.to_string())?.is_some() {
                continue;
            }
            if let Some(c) = node.chain.coin(p, &op).map_err(|e| e.to_string())? {
                if c.coinbase && c.height + p.coinbase_maturity > tip || crate::coinsend::young_pegout(node, p, &op, c.height, tip) {
                    continue;
                }
            }
            coins.push(Utxo { outpoint: op, value, script: f.script.clone() });
        }
    } else if crate::borrow::is_borrowed(p.key) {
        coins = crate::borrow::spendable(node, p, &f.script);
        if coins.is_empty() {
            // Not one of the addresses the borrowed copy watches: a lender's index, each coin checked.
            for c in crate::borrow::lender_coins(node, p, std::slice::from_ref(&f.address))? {
                if c.coinbase && c.confirmations < p.coinbase_maturity {
                    continue;
                }
                coins.push(Utxo { outpoint: c.op, value: c.value, script: f.script.clone() });
            }
        }
    } else {
        return Err(format!("{} is neither kept with its address index nor borrowed here", p.name));
    }
    Ok(crate::ordsafe::keep_free(node, p, coins))
}

/// `wallet.other_paths_move {chain, address, broadcast?}`: every coin of one address [`other_paths`] found, to the
/// account's own receiving address on that chain, signed here like an ordinary send (broadcast false: built and shown,
/// nothing sent).
pub fn other_paths_move(node: &Node, chain: &str, address: &str, broadcast: bool) -> R {
    let p = arcade_chain::params::by_key(chain).ok_or_else(|| format!("unknown chain {chain}"))?;
    move_on(node, p, address, broadcast)
}

fn move_on(node: &Node, p: &'static ChainParams, address: &str, broadcast: bool) -> R {
    let (seed, paths) = seed(node)?;
    let address = address.trim();
    let f = finds_on(node, &seed[..], paths, p).into_iter().find(|f| f.address == address).ok_or("that address is not one of this account's addresses at other paths on that chain")?;
    let coins = coins_of(node, &f)?;
    if coins.is_empty() {
        return Err(format!("{address} has no coins that can be moved now (none, still waiting, or carrying an inscription)"));
    }
    let (_, sk) = node.app.tag_key(p, 0).map_err(|e| e.to_string())?;
    let (to, to_script) = crate::coinsend::key_scripts(p, &pubkey(&sk)).into_iter().next().ok_or("no receiving address")?;
    let fp = crate::coinsend::fee_policy(p);
    let rate = fp.fallback_per_kb.max(fp.floor_per_kb);
    let total: u64 = coins.iter().map(|c| c.value).sum();
    let vsize = arcade_wallet::tx::estimate_vsize_coins(&coins, &[to_script.len()]) as u64;
    let fee = arcade_wallet::tx::fee_for_size(p, vsize, rate);
    let amount = total.checked_sub(fee).filter(|a| *a >= fp.dust).ok_or_else(|| format!("{address} holds less than the fee and dust ({} smallest units)", fee + fp.dust))?;
    let outs = vec![arcade_wallet::tx::TxOutSpec { value: amount, script: to_script }];
    let tx = arcade_wallet::tx::sign_keys(p, if p.format.segwit { 2 } else { 1 }, &coins, &outs, std::slice::from_ref(&f.key), arcade_app::now() as u32)?;
    if !arcade_wallet::tx::verify_keyhash(p, &tx, &coins) {
        return Err("the signed transaction didn't verify".into());
    }
    let mut out = json!({"chain": p.key, "from": address, "path": f.path, "to": to, "amount": amount, "fee": fee, "inputs": coins.len(),
                         "txid": tx.txid.to_hex(), "size": tx.raw.len(), "sent": false, "hex": hex::encode(&tx.raw)});
    if broadcast {
        crate::receipts::signed(node, p.key, &tx.txid);
        let r = if crate::chains::kept(node, p) && !crate::borrow::is_borrowed(p.key) {
            crate::sitesvc::broadcast(node, &json!({"hex": hex::encode(&tx.raw), "chain": p.key}))?
        } else {
            crate::borrow::broadcast_tx(node, p, &tx).map_err(|(e, _)| e)?
        };
        out["sent"] = json!(true);
        out["broadcast"] = r;
        let _ = node.app.event("wallet", &format!("moved {} {} from {address} ({}) to {to}", amount as f64 / 1e8, p.name, f.path));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABOUT: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn the_paths_parameter() {
        assert_eq!(parse(None).unwrap(), None);
        assert_eq!(parse(Some("")).unwrap(), None);
        assert_eq!(parse(Some("Shared")).unwrap(), Some(Paths::Shared));
        assert_eq!(parse(Some("arcade")).unwrap(), Some(Paths::Shared));
        assert_eq!(parse(Some("standard")).unwrap(), Some(Paths::Standard));
        assert_eq!(parse(Some("other")).unwrap(), Some(Paths::Standard));
        assert!(parse(Some("bip84")).is_err());
    }

    /// Restored words with nothing on the chains are not guessed (refused with paths_unknown until the caller says); with
    /// an @tag on the shared home address (an account made before standard paths, no proofs), Shared; and the caller's
    /// choice wins.
    #[test]
    fn restore_detection_follows_the_tag() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        let home = node.ledger_home();
        let _ = node.chain.add_indexer(home.chain_no, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        let (s, ev) = detect(node, ABOUT).unwrap();
        assert_eq!(s, None, "{ev}");
        let e = for_restore(node, ABOUT, None).unwrap_err();
        assert_eq!(crate::api::error_code(&e), "paths_unknown", "{e}");
        assert_eq!(for_restore(node, ABOUT, Some(Paths::Shared)).unwrap().0, Paths::Shared);
        // The home key is the same under both schemes on a test chain; an @tag held by it says "made before".
        let seed = arcade_wallet::keys::seed_from_phrase(ABOUT).unwrap();
        let a = first_address(&seed[..], home, Paths::Shared).unwrap();
        assert_eq!(Some(&a), first_address(&seed[..], home, Paths::Standard).as_ref());
        crate::hometag::tests::put_tag(node, home.chain_no, "abandon", &a);
        let (s, ev) = detect(node, ABOUT).unwrap();
        assert_eq!(s, Some(Paths::Shared), "{ev}");
        assert_eq!(ev["shared"]["tag"], "abandon");
        assert_eq!(for_restore(node, ABOUT, Some(Paths::Standard)).unwrap().0, Paths::Standard);
        assert_eq!(for_restore(node, ABOUT, None).unwrap().0, Paths::Shared);
    }

    fn meta(node: &Node, key: &str, v: Option<Value>) {
        node.app.store.write(|w| match &v {
            Some(v) => w.put(arcade_app::META, key.as_bytes(), v.to_string().as_bytes()),
            None => w.del(arcade_app::META, key.as_bytes()).map(|_| ()),
        }).unwrap();
    }

    fn ltc_address(node: &Node) -> String {
        node.app.tag_key(&arcade_chain::params::LITECOIN_MAIN, 0).unwrap().0.address
    }

    /// The switch is refused, naming what is open, while the account has a swap still running, an open order, a claim
    /// on its way or an @tag on a chain where the schemes differ: their keys are the old scheme's (a swap's claim or
    /// refund is signed with the key its lock names). Nothing changes until all of it is over; then it switches, and
    /// the signer's copy follows.
    #[test]
    fn a_switch_waits_for_swaps_orders_claims_and_tags() {
        use arcade_chain::params::{LITECOIN_MAIN, PEPECOIN_MAIN};
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        node.app.create_wallet_with(Some(ABOUT), Paths::Shared).unwrap();
        let shared_ltc = ltc_address(node);
        let refused = |what: &str| {
            let e = set(node, Paths::Standard).unwrap_err();
            assert!(e.starts_with("not switched") && e.contains(what) && e.contains("Nothing was changed"), "{what}: {e}");
            assert_eq!(node.app.paths().unwrap(), Paths::Shared, "{what}");
            assert_eq!(ltc_address(node), shared_ltc, "{what}: the key is the one before");
            assert_eq!(crate::swaps::account_key(node, &LITECOIN_MAIN, "").unwrap().1, arcade_wallet::secp256k1::PublicKey::from_slice(&hex::decode(node.app.tag_key(&LITECOIN_MAIN, 0).unwrap().0.pubkey).unwrap()).unwrap(), "{what}: a swap still signs with it");
        };
        // A swap of this account that is not over (locked, its claim or refund still to sign).
        meta(node, "swap:aa", Some(json!({"id": "aa", "role": "taker", "account": "", "step": "locked"})));
        refused("1 swap still running");
        // "refunding" is not over either (the refund is sent, no block holds it); another account's swaps don't count.
        meta(node, "swap:aa", Some(json!({"id": "aa", "role": "taker", "account": "", "step": "refunding"})));
        meta(node, "swap:bb", Some(json!({"id": "bb", "role": "maker", "account": "someone", "step": "locked"})));
        refused("1 swap still running");
        // One from before swaps named their account may be this account's: it counts.
        meta(node, "swap:aa", Some(json!({"id": "aa", "role": "taker", "account": "", "step": "claimed"})));
        meta(node, "swap:cc", Some(json!({"id": "cc", "role": "maker", "step": "waiting"})));
        refused("1 swap still running");
        meta(node, "swap:cc", Some(json!({"id": "cc", "role": "maker", "step": "refunded"})));
        // An open order on the swap book, and a DigiDollar order.
        meta(node, "sorder:o1", Some(json!({"id": "o1", "account": "", "status": "open"})));
        refused("1 open swap order");
        meta(node, "sorder:o1", Some(json!({"id": "o1", "account": "", "status": "cancelled"})));
        meta(node, "ddorder:d1", Some(json!({"id": "d1", "account": "", "status": "open", "chain": "dgb"})));
        refused("1 open DigiDollar order");
        meta(node, "ddorder:d1", Some(json!({"id": "d1", "account": "", "status": "closed", "chain": "dgb"})));
        // A claim on its way on a chain where the schemes differ.
        let mut claim = arcade_app::Claim { id: "c1".into(), chain: PEPECOIN_MAIN.chain_no, tag: "martin".into(), key_index: 0, status: arcade_app::ClaimStatus::Funding,
                                            txid: None, note: String::new(), created: 1, updated: 1 };
        node.app.put_claim(&claim).unwrap();
        refused("the claim for @martin on Pepecoin");
        claim.status = arcade_app::ClaimStatus::Failed;
        node.app.put_claim(&claim).unwrap();
        // One on a chain where both schemes give the same key (the home test chain) is signed by the same key after.
        node.app.put_claim(&arcade_app::Claim { id: "c2".into(), chain: node.ledger_home().chain_no, status: arcade_app::ClaimStatus::Funding, ..claim.clone() }).unwrap();
        // An @tag held on a chain where the schemes differ.
        let mut k = node.app.tag_key(&PEPECOIN_MAIN, 0).unwrap().0;
        k.tag = Some("martin".into());
        node.app.put_tag_key(&k).unwrap();
        refused("@martin held on Pepecoin");
        k.tag = None;
        node.app.put_tag_key(&k).unwrap();
        // Everything over: it switches, and switching back needs the same.
        let r = set(node, Paths::Standard).unwrap();
        assert_eq!((r["changed"].as_bool(), r["paths"].as_str(), r["was"].as_str()), (Some(true), Some("standard"), Some("shared")));
        assert_eq!(node.app.paths().unwrap(), Paths::Standard);
        assert_ne!(ltc_address(node), shared_ltc);
        assert!(!arcade_signer::import_account(&node.home, "", ABOUT, Paths::Standard).unwrap(), "the signer already holds the words on the new scheme");
        meta(node, "swap:dd", Some(json!({"id": "dd", "role": "taker", "account": "", "step": "locked"})));
        assert!(set(node, Paths::Shared).unwrap_err().contains("1 swap still running"));
        // Asking for the scheme it has is not a switch: nothing to refuse.
        assert_eq!(set(node, Paths::Standard).unwrap()["changed"], false);
    }

    /// Wallet's Address type table and switch checklist (`wallet.paths {check}`): every mainnet coin with its address
    /// now and under the other scheme, marked where they differ (test chains left out); what is in the way as a list
    /// with its kind; and after a switch the table turns round.
    #[test]
    fn the_address_type_table_and_checklist() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        node.app.create_wallet_with(Some(ABOUT), Paths::Shared).unwrap();
        let rows = coins_both(node).unwrap();
        let row = |rows: &Value, k: &str| rows.as_array().unwrap().iter().find(|r| r["key"] == k).cloned().unwrap_or_else(|| panic!("{k} listed"));
        let ltc = row(&rows, "ltc");
        assert_eq!((ltc["changes"].as_bool(), ltc["now"].as_str()), (Some(true), Some(ltc_address(node).as_str())));
        assert_ne!(ltc["now"], ltc["other"]);
        let doge = row(&rows, "doge");
        assert_eq!((doge["changes"].as_bool(), &doge["now"]), (Some(false), &doge["other"]));
        assert!(rows.as_array().unwrap().iter().all(|r| r["key"] != "dgbtest" && r["key"] != "peptest"), "test chains are left out: {rows}");
        assert!(blockers(node).unwrap().is_empty());
        meta(node, "ddorder:d1", Some(json!({"id": "d1", "account": "", "status": "open", "chain": "dgb"})));
        let b = blockers(node).unwrap();
        assert_eq!((b.len(), b[0].kind, b[0].what.as_str()), (1, "dd_order", "1 open DigiDollar order"));
        assert!(set(node, Paths::Standard).unwrap_err().contains("1 open DigiDollar order (cancel it, or wait until it is filled)"), "the refusal still names it");
        meta(node, "ddorder:d1", Some(json!({"id": "d1", "account": "", "status": "closed", "chain": "dgb"})));
        set(node, Paths::Standard).unwrap();
        let after = row(&coins_both(node).unwrap(), "ltc");
        assert_eq!((&after["now"], &after["other"]), (&ltc["other"], &ltc["now"]));
    }

    /// History at one scheme's addresses names that scheme only when the other side is known to be empty: the wallet
    /// proofs were read, and every lookup for the other scheme answered. Otherwise it is not a guess but a question.
    #[test]
    fn one_sided_history_counts_only_when_the_other_side_was_read() {
        let (seen, none) = ([false; 2], [false, false]);
        assert_eq!(by_history([true, false], seen, true), History::Says(Paths::Shared, "the shared-path addresses have history, the standard ones none"));
        assert_eq!(by_history([false, true], seen, true), History::Says(Paths::Standard, "the standard-path addresses have history, the shared ones none"));
        // The proofs couldn't be read: shared history alone doesn't make it a shared account (and the other way).
        assert!(matches!(by_history([true, false], seen, false), History::Unsure(w) if w.contains("wallet proofs")));
        assert!(matches!(by_history([false, true], seen, false), History::Unsure(_)));
        // A chain didn't answer for the other scheme's addresses: "none there" is not known.
        assert!(matches!(by_history([true, false], [false, true], true), History::Unsure(w) if w.contains("not every chain answered")));
        assert!(matches!(by_history([false, true], [true, false], true), History::Unsure(_)));
        // Unanswered lookups on the side that has history change nothing: it has history.
        assert!(matches!(by_history([true, false], [true, false], true), History::Says(Paths::Shared, _)));
        // Both, or neither, as before.
        assert!(matches!(by_history([true, true], seen, true), History::Unsure(w) if w.starts_with("both")));
        assert_eq!(by_history(none, [true, true], false), History::Nothing);
    }

    /// ARCADE derives the same keys under both schemes (3 on mainnet, 1 on testnet).
    #[test]
    fn arcade_is_the_same_either_way() {
        for net in [&arcade_arc::params::MAINNET, &arcade_arc::params::TESTNET] {
            let p = arcade_arc::store::chain_params(net, &arcade_chain::Hash256::default());
            assert_eq!(coin_type(p, Paths::Shared), coin_type(p, Paths::Standard), "{}", p.key);
        }
    }

    /// A standard account on a chain whose two coin types differ (a test chain given SLIP-0044 number 2): coins sent to
    /// its shared-path address are found, and moved to its own address, all of them less the fee.
    #[test]
    fn coins_at_the_other_scheme_are_found_and_moved() {
        use crate::sitesvc::tests::{block, p2pkh, setup_with, tx};
        let t = setup_with(|p| p.slip44_coin_type = 2);
        let (node, p) = (&t.node, t.p);
        node.app.create_wallet_with(Some(ABOUT), Paths::Standard).unwrap();
        let seed = arcade_wallet::keys::seed_from_phrase(ABOUT).unwrap();
        let old = tag_key(&seed[..], p.bip44_coin_type, 0).unwrap().public();
        let (old_addr, old_script) = (p2pkh_address(&old, p.p2pkh_version), arcade_wallet::keys::p2pkh_script_for(&old));
        let own = node.app.tag_key(p, 0).unwrap().0.address;
        assert_ne!(own, old_addr, "the standard account's own address is another key");
        let r = other_paths_on(node, &[p]).unwrap();
        assert!(r["found"].as_array().unwrap().is_empty(), "{r}");
        let fund = tx(&[(t.spend.txid, 0)], &[(300_000_000, old_script)], 0);
        let tip = node.chain.tip(p.chain_no).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, p2pkh(3))], 4), fund], 4)]).unwrap();
        let r = other_paths_on(node, &[p]).unwrap();
        let found = r["found"].as_array().unwrap();
        assert_eq!(found.len(), 1, "{r}");
        assert_eq!((found[0]["address"].as_str(), found[0]["path"].as_str(), found[0]["balance"].as_u64()), (Some(old_addr.as_str()), Some("m/44'/1'/0'/0/0"), Some(300_000_000)));
        assert_eq!(r["paths"], "standard");
        let m = move_on(node, p, &old_addr, false).unwrap();
        assert_eq!(m["to"], own.as_str());
        assert_eq!(m["amount"].as_u64().unwrap() + m["fee"].as_u64().unwrap(), 300_000_000);
        assert_eq!(m["sent"], false);
        // Not one of its other-path addresses: refused.
        assert!(move_on(node, p, &own, false).is_err());
    }
}
