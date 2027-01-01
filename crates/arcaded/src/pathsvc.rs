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
//! `wallet.other_paths_move` moves everything of one such address to the account's own address of the same kind: plain
//! coins as one sum, and each coin carrying an inscription, a .arcade item or dunes whole, so what is on it goes along;
//! tokens held by the address itself stay, with a small coin kept there for their transfers.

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
            if !arcade_wallet::keys::tells_scheme(p) {
                continue; // both schemes give this coin the same keys (or did): it tells nothing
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
    for p in chains.filter(|p| arcade_wallet::keys::tells_scheme(p)) {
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

/// One address of the active account's words outside its own scheme: where it is, the key that spends it, and which
/// address it stands for (`kind`, tag slot `idx`, `pos` in [`crate::coinsend::kind_scripts`]'s list), so what is moved
/// lands on the same kind of address under the account's own scheme.
struct Find {
    p: &'static ChainParams,
    address: String,
    script: Vec<u8>,
    key: SecretKey,
    path: String,
    why: &'static str,
    kind: AddrKind,
    idx: u32,
    pos: usize,
}

/// Every address worth looking at on `p` for the account in use: each tag slot's (at least slot 0) of every kind under
/// the other scheme, and for a Standard account its home key's hash on `p` (old same-key payments). Its own addresses
/// are left out.
fn finds_on(node: &Node, seed: &[u8], paths: Paths, p: &'static ChainParams) -> Vec<Find> {
    let own_ct = coin_type(p, paths);
    let other_ct = coin_type(p, paths.other());
    let own: Vec<Vec<u8>> = crate::coinsend::own_scripts(node, p).unwrap_or_default().into_iter().map(|(_, s)| s).collect();
    let mut out: Vec<Find> = Vec::new();
    let mut push = |f: Find| {
        if !own.contains(&f.script) && !out.iter().any(|x| x.script == f.script) {
            out.push(f);
        }
    };
    if other_ct != own_ct {
        let slots = node.app.tag_keys(p.chain_no).map(|k| k.iter().map(|k| k.index + 1).max().unwrap_or(1)).unwrap_or(1).clamp(1, 8);
        for idx in 0..slots {
            for &kind in kinds_for(p) {
                let Ok(x) = kind_key(seed, kind, other_ct, idx) else { continue };
                for (pos, (address, script)) in crate::coinsend::kind_scripts(p, kind, &x.public()).into_iter().enumerate() {
                    push(Find { p, address, script, key: x.key, path: kind.path(other_ct, idx), why: "other_scheme", kind, idx, pos });
                }
            }
        }
    }
    if paths == Paths::Standard {
        let home = node.ledger_home();
        let home_ct = coin_type(home, paths);
        if home_ct != own_ct {
            if let Ok(x) = tag_key(seed, home_ct, 0) {
                for (pos, (address, script)) in crate::coinsend::key_scripts(p, &x.public()).into_iter().enumerate() {
                    push(Find { p, address, script, key: x.key, path: AddrKind::Legacy.path(home_ct, 0), why: "home_key", kind: AddrKind::Legacy, idx: 0, pos });
                }
            }
        }
    }
    out
}

/// Where a find's coins go: the same kind of address, same tag slot, under the account's own scheme (a Taproot
/// address's to its Taproot address); a home-key find's to slot 0's. Always one of the wallet's own addresses: when
/// the same-kind one isn't (yet) among them, slot 0's receiving address, as before.
fn destination(node: &Node, seed: &[u8], paths: Paths, f: &Find) -> Result<(String, Vec<u8>), String> {
    let p = f.p;
    let own = crate::coinsend::own_scripts(node, p)?;
    let same: Option<(String, Vec<u8>)> = if f.why == "home_key" {
        node.app.tag_key(p, 0).ok().and_then(|(_, sk)| crate::coinsend::key_scripts(p, &pubkey(&sk)).into_iter().nth(f.pos))
    } else {
        kind_key(seed, f.kind, coin_type(p, paths), f.idx).ok().and_then(|x| crate::coinsend::kind_scripts(p, f.kind, &x.public()).into_iter().nth(f.pos))
    };
    if let Some(d) = same.filter(|d| own.iter().any(|(_, s)| *s == d.1)) {
        return Ok(d);
    }
    let (_, sk) = node.app.tag_key(p, 0).map_err(|e| e.to_string())?;
    crate::coinsend::key_scripts(p, &pubkey(&sk)).into_iter().next().ok_or_else(|| "no receiving address".into())
}

/// The active account's seed and path scheme, from one read of its words.
fn seed(node: &Node) -> Result<(impl std::ops::Deref<Target = [u8; 64]>, Paths), String> {
    let (words, paths) = node.app.words().map_err(|e| e.to_string())?;
    Ok((arcade_wallet::keys::seed_from_phrase(&words).map_err(|e| e.to_string())?, paths))
}

/// `wallet.other_paths {chain?}`: per chain read here, the active account's addresses at the other scheme's paths
/// (and a Standard account's home-key addresses) that hold coins or tokens, each with what is on it ([`contents`]).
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
            let b = b.unwrap_or(0);
            let toks = tokens_at(node, p, &f.address, b > 0);
            if b == 0 && !toks.any() {
                continue;
            }
            let mut row = json!({"chain": p.key, "address": f.address, "path": f.path, "why": f.why, "balance": b, "unit": crate::explorer::unit(p),
                                 "tokens": toks.json()});
            if b > 0 {
                match coins_of(node, f) {
                    Ok(coins) => contents(node, p, &split(node, p, coins), &mut row),
                    Err(e) => row["coins_error"] = json!(e),
                }
            }
            found.push(row);
        }
    }
    Ok(json!({"paths": paths.id(), "other": paths.other().id(), "found": found, "looked": looked, "unread": unread,
              "note": other_wallets_note(paths)}))
}

/// Every spendable coin of one find: confirmed, mature, not spent by a waiting transaction. What each carries is
/// sorted out by [`split`].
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
    Ok(coins)
}

/// One find's coins, sorted for a move:
/// - `free`: plain coins (crate::ordsafe::keep_free): they pay the fee, and the rest goes as one sum;
/// - `carried`: coins carrying, or maybe carrying, an inscription, a .arcade item or dunes (or nobody can tell and
///   they are small): each goes WHOLE to the new address, as its own output of the same value, so whatever sits on
///   it (at any offset) lands there;
/// - `frozen`: coins the owner froze or a mint job holds (crate::coinctl): left where they are.
struct Split {
    free: Vec<Utxo>,
    carried: Vec<Utxo>,
    frozen: Vec<Utxo>,
}

fn split(node: &Node, p: &'static ChainParams, coins: Vec<Utxo>) -> Split {
    let held = crate::coinctl::frozen(node, p);
    let (frozen, rest): (Vec<Utxo>, Vec<Utxo>) = coins.into_iter().partition(|u| held.contains(&u.outpoint));
    let free = crate::ordsafe::ord_free(node, p, rest.clone());
    let carried = rest.into_iter().filter(|u| !free.iter().any(|x| x.outpoint == u.outpoint)).collect();
    Split { free, carried, frozen }
}

/// Coins one move spends at most: those that go whole (an input and an output each, about 182 bytes), and plain ones
/// (about 148). Both full, that is about 81,000 bytes: a network passes on no transaction over 100,000.
const MOVE_CARRIED: usize = 200;
const MOVE_PLAIN: usize = 300;

/// What of `s` one move takes, and how many coins wait for the next one. Coins known to hold something go first, then
/// the larger ones, so small coins don't hold them back. On Dogecoin at most one coin that may hold dunes goes in a
/// move, as its first: dunes with no dunestone all go to the first output, which is that coin's.
fn batch(node: &Node, p: &'static ChainParams, mut s: Split) -> (Split, usize) {
    let all = s.carried.len() + s.free.len();
    if s.carried.len() > MOVE_CARRIED {
        let known = |u: &Utxo| !arcade_ledger::ord::on_coin(&node.chain, p, &u.outpoint).is_empty() || p.net == "doge" && !crate::ordsafe::dunes_on(node, p, u).1.is_empty();
        s.carried.sort_by_cached_key(|u| (!known(u), std::cmp::Reverse(u.value)));
    }
    if p.net == "doge" && s.carried.len() > 1 {
        let (mut dunes, rest): (Vec<Utxo>, Vec<Utxo>) = s.carried.into_iter().partition(|u| crate::ordsafe::dunes_on(node, p, u).0.held != crate::ordsafe::Held::No);
        dunes.truncate(1);
        dunes.extend(rest);
        s.carried = dunes;
    }
    s.carried.truncate(MOVE_CARRIED);
    if s.free.len() > MOVE_PLAIN {
        s.free.sort_by_key(|u| std::cmp::Reverse(u.value));
        s.free.truncate(MOVE_PLAIN);
    }
    let left = all - s.carried.len() - s.free.len();
    (s, left)
}

/// What is on a find's coins, into `row`: `plain` (the free coins' sum), `carried` (each coin with the inscriptions
/// this arcade's ord index reads on it and, on Dogecoin, its dunes), `frozen` (how many, and their sum).
fn contents(node: &Node, p: &'static ChainParams, s: &Split, row: &mut Value) {
    row["plain"] = json!(s.free.iter().map(|u| u.value).sum::<u64>());
    row["carried"] = json!(s.carried.iter().map(|u| carried_json(node, p, u)).collect::<Vec<_>>());
    row["frozen"] = json!({"coins": s.frozen.len(), "value": s.frozen.iter().map(|u| u.value).sum::<u64>()});
}

fn carried_json(node: &Node, p: &'static ChainParams, u: &Utxo) -> Value {
    let mut v = json!({"coin": format!("{}:{}", u.outpoint.txid.to_hex(), u.outpoint.vout), "value": u.value,
                       "inscriptions": arcade_ledger::ord::on_coin(&node.chain, p, &u.outpoint)});
    if p.net == "doge" {
        let (view, names) = crate::ordsafe::dunes_on(node, p, u);
        v["dunes"] = json!(names);
        v["dunes_held"] = json!(view.held != crate::ordsafe::Held::No);
    }
    v
}

/// Tokens held by an address itself rather than by one of its coins: DRC-20 / LTC-20 / PRC-20 style balances (the
/// ord index's, and other arcades' tick groups when `ask_mesh`), arcade ledger tokens, and Omni balances (Litecoin,
/// when an Omni sidecar is named). Moving coins doesn't move them: they move by their own transfers, signed with the
/// old address's key and paid from a coin there, so a move keeps one small coin at that address ([`reserve`]).
struct Toks {
    ticks: Vec<Value>,
    ledger: Vec<Value>,
    omni: Vec<Value>,
    /// Omni is on for the chain but its sidecar didn't answer: whether the address has Omni tokens is not known.
    omni_unread: bool,
}

impl Toks {
    fn any(&self) -> bool {
        !self.ticks.is_empty() || !self.ledger.is_empty() || !self.omni.is_empty()
    }
    fn json(&self) -> Value {
        json!({"ticks": self.ticks, "ledger": self.ledger, "omni": self.omni, "omni_unread": self.omni_unread})
    }
}

fn tokens_at(node: &Node, p: &'static ChainParams, address: &str, ask_mesh: bool) -> Toks {
    let c = p.chain_no;
    let mut ticks: Vec<Value> = arcade_ledger::tokens::balances(&node.chain, c, &arcade_ledger::tokens::owner_of(p, address))
        .into_iter()
        .filter(|(_, o, _)| nonzero(o))
        .map(|(t, o, tr)| json!({"tick": t, "overall": o, "transferable": tr}))
        .collect();
    if ask_mesh {
        for (t, o, tr, from) in crate::shares::foreign_balances(node, p, address, 4) {
            ticks.push(json!({"tick": t, "overall": o, "transferable": tr, "from_arcade": from}));
        }
    }
    let ledger = arcade_ledger::engine::holdings(&node.chain, c, address).into_iter().map(|(pid, units)| json!({"propertyid": pid, "units": units})).collect();
    let (omni, omni_unread) = if crate::omnisvc::on(node, p.key) {
        match crate::omnisvc::address_balances(node, p.key, address) {
            Some(b) => (b.into_iter().filter(|x| x["balance"].as_str().is_none_or(nonzero)).collect(), false),
            None => (Vec::new(), true),
        }
    } else {
        (Vec::new(), false)
    };
    Toks { ticks, ledger, omni, omni_unread }
}

/// What a move keeps at an old address holding tokens: enough for three token transfers from there (each paid at the
/// chain's own fee for a kilobyte, or its least fee), plus dust.
fn reserve(p: &ChainParams) -> u64 {
    let fp = crate::coinsend::fee_policy(p);
    let one = arcade_wallet::tx::fee_for_size(p, 1000, fp.fallback_per_kb.max(fp.floor_per_kb)).max(crate::swaps::fee_floor(p));
    3 * one + fp.dust
}

/// `wallet.other_paths_move {chain, address, send?}`: everything of one address [`other_paths`] found, moved to the
/// account's own address of the same kind and slot, signed here like an ordinary send (send false: built and shown,
/// nothing sent). One transaction:
/// - inputs: the coins carrying something first, in order, then the plain coins (and, only when those can't pay the
///   fee, plain coins of the wallet's own);
/// - outputs: each carried coin's value, alone, to the new address (so input i's sats are output i's, and an
///   inscription anywhere on the coin lands on the new address); then, when the address holds tokens, one small coin
///   back to it ([`reserve`]) for their transfers; then the rest to the new address.
///
/// Left where they are, and said: frozen coins, coins still waiting, the tokens themselves, and (`left`) the coins over
/// what one transaction can hold ([`batch`]): the next move takes those.
pub fn other_paths_move(node: &Node, chain: &str, address: &str, broadcast: bool) -> R {
    let p = arcade_chain::params::by_key(chain).ok_or_else(|| format!("unknown chain {chain}"))?;
    move_on(node, p, address, broadcast)
}

fn move_on(node: &Node, p: &'static ChainParams, address: &str, broadcast: bool) -> R {
    let (seed, paths) = seed(node)?;
    let address = address.trim();
    let f = finds_on(node, &seed[..], paths, p).into_iter().find(|f| f.address == address).ok_or("that address is not one of this account's addresses at other paths on that chain")?;
    let s = split(node, p, coins_of(node, &f)?);
    let toks = tokens_at(node, p, address, true);
    let keep = toks.any() || toks.omni_unread;
    if s.free.is_empty() && s.carried.is_empty() {
        let why = if s.frozen.is_empty() { "none, or still waiting" } else { "its coins are frozen (coin control) or held by a mint job" };
        return Err(format!("{address} has no coins that can be moved now ({why})"));
    }
    let (s, left) = batch(node, p, s);
    let (to, to_script) = destination(node, &seed[..], paths, &f)?;
    let kept = if keep { reserve(p) } else { 0 };
    let mut outs: Vec<arcade_wallet::tx::TxOutSpec> = s.carried.iter().map(|u| arcade_wallet::tx::TxOutSpec { value: u.value, script: to_script.clone() }).collect();
    if kept > 0 {
        outs.push(arcade_wallet::tx::TxOutSpec { value: kept, script: f.script.clone() });
    }
    let mut first: Vec<Utxo> = s.carried.clone();
    first.extend(s.free.iter().cloned());
    let mut keys = vec![f.key];
    // The wallet's own plain coins, offered only if the old address's can't pay (build_keys takes them last), and
    // only for carried coins: an address holding just tokens and their kept coin would otherwise stay on the list
    // and cost a fee on every Move, the wallet's coins going in and its change coming back (review of PR 184).
    let mut extra: Vec<Utxo> = Vec::new();
    let free_sum: u64 = s.free.iter().map(|u| u.value).sum();
    if !s.carried.is_empty() {
        let probe = crate::swaps::build_keys(node, p, &keys, first.clone(), Vec::new(), outs.clone(), &to_script);
        if probe.is_err() {
            if let Ok(Some(own)) = crate::coinsend::own_spend(node, p, None, None, true, |sc| Ok(crate::ordsafe::keep_free(node, p, crate::swaps::script_coins(node, p, sc, &[]))))
            {
                extra = own.coins;
                keys.extend(own.keys);
            }
        }
    }
    let tx = crate::swaps::build_keys(node, p, &keys, first, extra.clone(), outs.clone(), &to_script).map_err(|e| {
        if s.carried.is_empty() && kept > 0 {
            format!("{address} holds tokens, so a coin of {} smallest units stays there for their transfers, and it has too little beside it to move: {e}", kept)
        } else {
            e
        }
    })?;
    if tx.outputs.is_empty() || outs.is_empty() && tx.outputs.len() != 1 {
        return Err(format!("{address} holds less than the fee and dust: nothing to move"));
    }
    if s.carried.is_empty() && !tx.outputs.iter().any(|o| o.script_pubkey == to_script) {
        // Only the kept coin would come back to the old address: a fee for nothing.
        return Err(format!("{address} holds tokens, so a coin of {kept} smallest units stays there for their transfers, and what is beside it is under the fee and dust: nothing to move"));
    }
    // What makes the move safe: input i is carried coin i, and output i its whole value, to the new address.
    for (i, u) in s.carried.iter().enumerate() {
        if tx.inputs.get(i).map(|x| x.prevout) != Some(u.outpoint) || tx.outputs.get(i).map(|o| (o.value, &o.script_pubkey)) != Some((u.value, &to_script)) {
            return Err("the transaction built does not carry each coin whole to the new address: nothing sent".into());
        }
    }
    let spent: Vec<Utxo> = tx.inputs.iter().filter_map(|x| s.carried.iter().chain(&s.free).chain(&extra).find(|u| u.outpoint == x.prevout).cloned()).collect();
    let total_in: u64 = spent.iter().map(|u| u.value).sum();
    let fee = total_in.saturating_sub(tx.outputs.iter().map(|o| o.value).sum());
    let from_wallet: u64 = spent.iter().filter(|u| extra.iter().any(|x| x.outpoint == u.outpoint)).map(|u| u.value).sum();
    // What lands on the new address (the carried coins' values among it).
    let amount: u64 = tx.outputs.iter().filter(|o| o.script_pubkey == to_script).map(|o| o.value).sum();
    let carried: Vec<Value> = s.carried.iter().map(|u| carried_json(node, p, u)).collect();
    let mut stays: Vec<String> = Vec::new();
    if left > 0 {
        stays.push(format!("{left} more coin{} for the next move (one transaction takes only so many): Move again after this one", if left == 1 { "" } else { "s" }));
    }
    if kept > 0 {
        stays.push(if toks.any() {
            format!("its tokens ({}), with a coin of {} kept there to pay for moving them", toks_names(&toks), amt(p, kept))
        } else {
            format!("a coin of {} (the Omni sidecar didn't answer, so whether Omni tokens are there isn't known)", amt(p, kept))
        });
    }
    if !s.frozen.is_empty() {
        stays.push(format!("{} frozen coin{} ({} in all)", s.frozen.len(), if s.frozen.len() == 1 { "" } else { "s" }, amt(p, s.frozen.iter().map(|u| u.value).sum())));
    }
    let mut out = json!({"chain": p.key, "from": address, "path": f.path, "to": to, "amount": amount, "plain": free_sum, "fee": fee,
                         "inputs": tx.inputs.len(), "carried": carried, "kept": kept, "tokens": toks.json(), "stays": stays, "left": left,
                         "fee_from_wallet": from_wallet > 0,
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
        let _ = node.app.event("wallet", &format!("moved {} {} and {} coin(s) carrying inscriptions or more from {address} ({}) to {to}",
                                                  amount as f64 / 1e8, p.name, s.carried.len(), f.path));
    }
    Ok(out)
}

fn nonzero(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_digit() && c != '0')
}

fn amt(p: &ChainParams, v: u64) -> String {
    format!("{} {}", v as f64 / 1e8, crate::explorer::unit(p))
}

fn toks_names(t: &Toks) -> String {
    let mut v: Vec<String> = t.ticks.iter().filter_map(|x| x["tick"].as_str().map(str::to_string)).collect();
    v.extend(t.ledger.iter().map(|x| format!("arcade token #{}", x["propertyid"])));
    v.extend(t.omni.iter().map(|x| format!("Omni #{}", x["propertyid"])));
    v.join(", ")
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

    /// Many small coins at an old address don't stop a move: one takes what a transaction can hold, the larger first,
    /// and says how many are left. On Dogecoin one coin that may hold dunes goes at a time, first.
    #[test]
    fn a_move_takes_what_one_transaction_holds() {
        use crate::sitesvc::tests::{block, p2pkh, setup_with, tx};
        let t = setup_with(|p| p.slip44_coin_type = 2);
        let (node, p) = (&t.node, t.p);
        node.app.create_wallet_with(Some(ABOUT), Paths::Standard).unwrap();
        let seed = arcade_wallet::keys::seed_from_phrase(ABOUT).unwrap();
        let old = tag_key(&seed[..], p.bip44_coin_type, 0).unwrap().public();
        let (old_addr, old_script) = (p2pkh_address(&old, p.p2pkh_version), arcade_wallet::keys::p2pkh_script_for(&old));
        // 700 coins in one transaction pass 100,000 bytes; the one worth moving is the last.
        let mut outs = vec![(2_000_000u64, old_script.clone()); 699];
        outs.push((900_000_000, old_script.clone()));
        let fund = tx(&[(t.spend.txid, 0)], &outs, 0);
        let tip = node.chain.tip(p.chain_no).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, p2pkh(3))], 4), fund], 4)]).unwrap();
        let m = move_on(node, p, &old_addr, false).unwrap();
        assert_eq!((m["inputs"].as_u64(), m["left"].as_u64()), (Some(MOVE_PLAIN as u64), Some(700 - MOVE_PLAIN as u64)));
        assert!(m["size"].as_u64().unwrap() < 90_000 && m["amount"].as_u64().unwrap() > 900_000_000, "the large one went: {m}");
        assert!(m["stays"].to_string().contains("Move again"));
        // Coins that go whole are held to a number too, the larger first.
        let coins = |n: usize| (0..n).map(|i| Utxo { outpoint: arcade_chain::OutPoint { txid: arcade_chain::Hash256([3; 32]), vout: i as u32 }, value: 1_000 + i as u64, script: old_script.clone() }).collect::<Vec<_>>();
        let (s, left) = batch(node, p, Split { free: vec![], carried: coins(MOVE_CARRIED + 50), frozen: vec![] });
        assert_eq!((s.carried.len(), left, s.carried[0].value), (MOVE_CARRIED, 50, 1_000 + MOVE_CARRIED as u64 + 49));
        let doge = crate::chains::find("doge").unwrap();
        let (s, left) = batch(node, doge, Split { free: coins(1), carried: coins(3), frozen: vec![] });
        assert_eq!((s.carried.len(), s.free.len(), left), (1, 1, 2), "nobody can say here whether they hold dunes");
    }

    /// Review 2026-12-19 (the user: "is it inscription aware? We want to make sure everything we've built is accounted
    /// for"): an old-path address with two coins carrying inscriptions (one of them 300 sats into its coin) and a plain
    /// coin. The listing names them; the move sends each inscribed coin WHOLE, first and in order, to the same kind of
    /// address under the account's own scheme, and the plain coin pays the fee, the rest landing there too. The
    /// inscriptions are never offered as fee or change.
    #[test]
    fn inscribed_coins_at_the_other_scheme_move_whole() {
        use crate::sitesvc::tests::{block, p2pkh, setup_with, tx};
        let t = setup_with(|p| {
            p.slip44_coin_type = 2;
            p.key = "ltcregtest";
            p.net = "dgbreg";
            p.format.segwit = true;
            p.bech32_hrp = Some("rltc");
            p.p2sh_version = 58;
        });
        let (node, p) = (&t.node, t.p);
        node.app.create_wallet_with(Some(ABOUT), Paths::Standard).unwrap();
        let seed = arcade_wallet::keys::seed_from_phrase(ABOUT).unwrap();
        let old = tag_key(&seed[..], p.bip44_coin_type, 0).unwrap().public();
        let (old_addr, old_script) = (p2pkh_address(&old, p.p2pkh_version), arcade_wallet::keys::p2pkh_script_for(&old));
        let (own, own_script) = { let k = node.app.tag_key(p, 0).unwrap().0; (k.address.clone(), arcade_ledger::address::script_for_address(p, &k.address).unwrap()) };
        let outs = vec![(100_000u64, old_script.clone()), (200_000_000, old_script.clone()), (50_000, old_script.clone())];
        let fund = tx(&[(t.spend.txid, 0)], &outs, 0);
        let tip = node.chain.tip(p.chain_no).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, p2pkh(3))], 4), fund.clone()], 4)]).unwrap();
        // The ord index's rows: an inscription at the start of coin 0, and one 300 sats into coin 2.
        let c = p.chain_no;
        node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::ord::OrdIndexer::new(&[]))).unwrap();
        let iid = |n: u8| arcade_ledger::ord::iid_bytes(&arcade_chain::Hash256([0x50 + n; 32]), 0);
        node.chain.store(c).write(|w| {
            for (vout, off) in [(0u32, 0u64), (2, 300)] {
                let mut at = fund.txid.0.to_vec();
                at.extend_from_slice(&vout.to_be_bytes());
                at.extend_from_slice(&off.to_be_bytes());
                w.put(arcade_ledger::ord::AT, &arcade_store::KeyBuf::new().u16(c).bytes(&iid(vout as u8)).done(), &at)?;
                w.put(arcade_ledger::ord::LOC, &arcade_store::KeyBuf::new().u16(c).bytes(&fund.txid.0).u32(vout).u64(off).bytes(&iid(vout as u8)).done(), &[])?;
            }
            Ok(())
        }).unwrap();
        let r = other_paths_on(node, &[p]).unwrap();
        let row = &r["found"][0];
        assert_eq!((row["balance"].as_u64(), row["plain"].as_u64()), (Some(200_150_000), Some(200_000_000)), "{r}");
        let carried = row["carried"].as_array().unwrap();
        assert_eq!(carried.len(), 2, "{r}");
        assert_eq!(carried[0]["inscriptions"][0], arcade_ledger::ord::iid_str(&iid(0)));
        assert_eq!(carried[1]["inscriptions"][0], arcade_ledger::ord::iid_str(&iid(2)));
        let m = move_on(node, p, &old_addr, false).unwrap();
        assert_eq!(m["to"], own.as_str(), "{m}");
        assert_eq!((m["carried"].as_array().unwrap().len(), m["kept"].as_u64()), (2, Some(0)), "{m}");
        let txn = arcade_chain::Tx::parse_with(&hex::decode(m["hex"].as_str().unwrap()).unwrap(), &p.format).unwrap();
        let op = |vout: u32| arcade_chain::OutPoint { txid: fund.txid, vout };
        assert_eq!(txn.inputs.iter().map(|x| x.prevout).collect::<Vec<_>>(), vec![op(0), op(2), op(1)], "inscribed coins first, in order");
        assert_eq!((txn.outputs[0].value, &txn.outputs[0].script_pubkey), (100_000, &own_script), "coin 0 whole");
        assert_eq!((txn.outputs[1].value, &txn.outputs[1].script_pubkey), (50_000, &own_script), "coin 2 whole: its sat 300 stays inside");
        assert_eq!(txn.outputs.len(), 3);
        assert_eq!(txn.outputs[2].script_pubkey, own_script);
        assert_eq!(txn.outputs.iter().map(|o| o.value).sum::<u64>() + m["fee"].as_u64().unwrap(), 200_150_000);
        let spent: Vec<Utxo> = txn.inputs.iter().map(|x| Utxo { outpoint: x.prevout, value: outs[x.prevout.vout as usize].0, script: old_script.clone() }).collect();
        assert_eq!(arcade_wallet::verify::all(p, &txn, &spent), Ok(()));
    }

    /// An old-path address holding only inscribed coins: the fee comes from the wallet's own plain coins, and the
    /// inscribed coin still goes whole as output 0.
    #[test]
    fn the_wallet_pays_when_the_old_address_has_only_inscriptions() {
        use crate::sitesvc::tests::{block, p2pkh, setup_with, tx};
        let t = setup_with(|p| {
            p.slip44_coin_type = 2;
            p.key = "ltcregtest";
            p.net = "dgbreg";
            p.format.segwit = true;
            p.bech32_hrp = Some("rltc");
            p.p2sh_version = 58;
        });
        let (node, p) = (&t.node, t.p);
        node.app.create_wallet_with(Some(ABOUT), Paths::Standard).unwrap();
        let seed = arcade_wallet::keys::seed_from_phrase(ABOUT).unwrap();
        let old = tag_key(&seed[..], p.bip44_coin_type, 0).unwrap().public();
        let (old_addr, old_script) = (p2pkh_address(&old, p.p2pkh_version), arcade_wallet::keys::p2pkh_script_for(&old));
        let own_script = arcade_ledger::address::script_for_address(p, &node.app.tag_key(p, 0).unwrap().0.address).unwrap();
        let fund = tx(&[(t.spend.txid, 0)], &[(100_000, old_script.clone()), (300_000_000, own_script.clone())], 0);
        let tip = node.chain.tip(p.chain_no).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, p2pkh(3))], 4), fund.clone()], 4)]).unwrap();
        let c = p.chain_no;
        node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::ord::OrdIndexer::new(&[]))).unwrap();
        let iid = arcade_ledger::ord::iid_bytes(&arcade_chain::Hash256([0x61; 32]), 0);
        node.chain.store(c).write(|w| {
            let mut at = fund.txid.0.to_vec();
            at.extend_from_slice(&0u32.to_be_bytes());
            at.extend_from_slice(&0u64.to_be_bytes());
            w.put(arcade_ledger::ord::AT, &arcade_store::KeyBuf::new().u16(c).bytes(&iid).done(), &at)?;
            w.put(arcade_ledger::ord::LOC, &arcade_store::KeyBuf::new().u16(c).bytes(&fund.txid.0).u32(0).u64(0).bytes(&iid).done(), &[])
        }).unwrap();
        let m = move_on(node, p, &old_addr, false).unwrap();
        assert_eq!(m["fee_from_wallet"], true, "{m}");
        let txn = arcade_chain::Tx::parse_with(&hex::decode(m["hex"].as_str().unwrap()).unwrap(), &p.format).unwrap();
        assert_eq!(txn.inputs[0].prevout, arcade_chain::OutPoint { txid: fund.txid, vout: 0 });
        assert_eq!((txn.outputs[0].value, &txn.outputs[0].script_pubkey), (100_000, &own_script));
        let spent: Vec<Utxo> = txn.inputs.iter().map(|x| if x.prevout.vout == 0 { Utxo { outpoint: x.prevout, value: 100_000, script: old_script.clone() } } else { Utxo { outpoint: x.prevout, value: 300_000_000, script: own_script.clone() } }).collect();
        assert_eq!(arcade_wallet::verify::all(p, &txn, &spent), Ok(()));
    }
}
