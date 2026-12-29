//! Borrowed coins: every coin another arcade lends its Core node for (coreshare "cr" offers),
//! usable without installing its chain. On by default; one global switch and one per chain.
//!
//! A borrowed chain keeps, in arcade.mdbx META under "borrow/<key>/":
//!   st              {floor, tip, tip_hash, ...}   floor = the height borrowing started
//!   h/<height>      block hash (32) | header (80)  every header from the floor, PoW-checked
//!   c/<txid><vout>  {v, s, h, cb, sp, sh, src}     coins paying this wallet's scripts
//!   u/<height>      what a block changed           (to undo it on a reorg)
//! Full blocks are never stored: each new block is read from a lender as it arrives, checked
//! (its hash, merkle root, proof of work incl. AuxPoW, against our own params and our stored
//! parent header), and scanned for outputs to / spends from the watched scripts. Coins older
//! than the floor come from the lender's arcade_coinscan, each one checked (its transaction in
//! a checked block) before it is kept. Tips, unspent status (gettxout) and the mempool are taken
//! on trust; with several lenders their tips are compared and a disagreement is shown.
//!
//! How far a borrowed chain's blocks rest on more than one lender's word is shown as a colour
//! (`trust`): green when lenders on AGREE or more different hosts named the block this arcade
//! follows when they were last compared (AGREE_FRESH), yellow with one lender host or before
//! lenders are compared (everything still works on one lender's word), grey with none, red on
//! a problem (hosts naming different blocks, or another block than ours, or a block far easier
//! than the chain's recent difficulty, `too_cheap`). The chain keeps following its own blocks
//! while red, and a real reorganisation comes in block by block (MAX_REORG), once the other
//! branch shows more checked work than ours. Nothing waits for a second lender.
//!
//! What counts for money (`depth`, `money_depth`): a transaction in a block of the chain
//! followed here, never one a lender only names (`stand_all`). Where a chain's colour is red,
//! blocks from the trouble on confirm nothing, and where headers' work isn't tied to the
//! chain's difficulty (DigiByte) confirmations count checked work, as on an installed chain.
//! In a swap, a chain only one arcade lends counts nothing until this person lets that arcade
//! vouch alone for it (`only_holder`, `trust_alone`: asked on the swap's card).
//!
//! An installed chain (Chains & Coins) takes over once it is ready (caught up, its address
//! rows built); until then its borrowed copy keeps running and answers balances and sends.
//!
//! The ARCADE chain is borrowed the same way, from arcades that have it installed. It has no
//! proof of work to check a block by: its blocks are checked against its headers, which the
//! borrowed copy follows from block 0 by the chain's own rules (`arcborrow`).

use crate::node::Node;
use crate::chains::{find as by_key, find_net as by_net};
use arcade_chain::asert::Anchor;
use arcade_chain::params::{check_asert, check_block_work, check_context, check_header, ChainParams, PowCheck, MEDIAN_TIME_SPAN};
use arcade_chain::pow::{bits_from_target, target_from_bits, U256};
use arcade_chain::{Block, Hash256, Header, OutPoint, Tx};
use arcade_ledger::address::script_for_address;
use arcade_mesh::link::{Frame, Link};
use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

type R = Result<Value, String>;
fn e(x: impl std::fmt::Display) -> String {
    x.to_string()
}

/// Lender limits (mesh/coreshare.py): answers at most 512 KiB/s per borrower; we stay under.
const PACE_BYTES_PER_S: f64 = 384.0 * 1024.0;
/// At most this many blocks behind are read one by one; further behind, borrowing starts again
/// at the lender's tip (a new floor) and the coin scan covers what is older.
const MAX_GAP: u32 = 360;
/// Blocks undone at most on a reorg before starting again at a new floor.
const MAX_REORG: u32 = 100;
/// After a failed coin scan, ask again this much later.
const SCAN_RETRY: u64 = 300;
/// Lenders on this many different hosts naming the same blocks make a borrowed chain green.
const AGREE: usize = 2;
/// Most lenders asked when looking for agreement.
const AGREE_ASK: usize = 8;
/// Lenders are compared at most this often per chain (each look asks one lender per host); the
/// last answer is used in between.
const AGREE_AGAIN: u64 = 60;
/// Green needs lenders on AGREE+ hosts to have named our block at least this recently.
const AGREE_FRESH: u64 = 900;
/// A lender whose blocks didn't pass on a chain with a new difficulty rule rests this long, for that chain alone.
const REFUSED_REST: u64 = 3600;
/// A lender's host name, looked up for counting lenders by address, is kept this long.
const RESOLVE_KEEP: u64 = 600;
/// Most block hashes asked of a lender in one call when comparing (coin scans).
const AGREE_BATCH: usize = 100;
/// A chain stays red this long after hosts last named different blocks or told tips far apart
/// (so one lender a few blocks behind for a moment doesn't turn it red and back each round).
const RED_HOLD: u64 = 600;
/// Blocks in a row that meet the reference difficulty after a far easier one, before that one
/// stops marking the chain red (lenders agreeing on a block above it ends it at once).
const REF_RECOVER: u64 = 24;
/// A new floor sits this many blocks under the tip the lenders share, so lenders a block or two
/// apart still name the same block there.
const FLOOR_DEPTH: u32 = 6;
/// A borrowed block's target may be at most this many times the chain's reference target (its
/// recent difficulty as this arcade has followed it); an easier one is still taken, and marks the
/// chain red: a lender could make such blocks for next to no work.
const REF_EASIER: u64 = 16;
/// The reference follows a harder block at once and an easier one by at most 1/REF_EASE per
/// block: blocks made easier on purpose take thousands of them to bring it down far.
const REF_EASE: u64 = 1440;
/// Coins verified per scan (each needs its block).
const SCAN_MAX_COINS: usize = 200;

// ---------------- settings ----------------

fn cfg(node: &Node) -> Value {
    node.app.store.read(|r| r.get(arcade_app::META, b"borrow.cfg")).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or(json!({"on": true, "off": []}))
}

fn chain_on(c: &Value, key: &str) -> bool {
    c["on"] != false && !c["off"].as_array().is_some_and(|a| a.iter().any(|k| k == key))
}

/// Turn borrowing on or off: everywhere (chain None) or for one chain.
pub fn set(node: &Node, chain: Option<&str>, on: bool) -> R {
    let mut c = cfg(node);
    match chain {
        None => c["on"] = json!(on),
        Some(k) => {
            let p = by_key(k).ok_or_else(|| format!("unknown chain {k}"))?;
            let mut off: Vec<String> = c["off"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            off.retain(|x| x != p.key);
            if !on {
                off.push(p.key.to_string());
            }
            c["off"] = json!(off);
        }
    }
    node.app.store.write(|w| w.put(arcade_app::META, b"borrow.cfg", c.to_string().as_bytes())).map_err(e)?;
    let what = chain.and_then(by_key).map(|p| p.name).unwrap_or("every coin");
    let _ = node.app.event("borrow", &format!("borrowing {} for {what}", if on { "on" } else { "off" }));
    manage(node);
    Ok(status_all(node))
}

// ---------------- who may vouch alone ----------------

/// The arcade behind a lender: the node key its link proved (None until it was dialled once).
fn lender_key(addr: &str) -> Option<String> {
    crate::crvia::peer_of(addr).map(String::from).or_else(|| ST.proved.lock().unwrap().get(addr).cloned())
}

/// The arcades this person lets vouch alone for a chain. Nobody until they say so.
pub fn trusted_alone(node: &Node, key: &str) -> Vec<String> {
    cfg(node)["alone"][key].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
}

/// Let the arcade `id` (its whole node key) vouch alone for a chain's payments, or take that back.
pub fn trust_alone(node: &Node, key: &str, id: &str, on: bool) -> R {
    let p = by_key(key).ok_or_else(|| format!("unknown chain {key}"))?;
    if id.len() != 64 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("node: the arcade's whole key, 64 hex characters".into());
    }
    let id = id.to_ascii_lowercase();
    let mut list = trusted_alone(node, p.key);
    list.retain(|x| *x != id);
    if on {
        list.push(id.clone());
    }
    let mut c = cfg(node);
    if !c["alone"].is_object() {
        c["alone"] = json!({});
    }
    c["alone"][p.key] = json!(list);
    node.app.store.write(|w| w.put(arcade_app::META, b"borrow.cfg", c.to_string().as_bytes())).map_err(e)?;
    let _ = node.app.event("borrow", &format!("{}: arcade {} {} vouch alone for its payments", p.name, &id[..16], if on { "may" } else { "may no longer" }));
    Ok(json!({"chain": p.key, "alone": trusted_alone(node, p.key)}))
}

/// Whether money may rest on the lender hosts there are now (one lender on each: [`answering`]): two or more, whose
/// words are compared ([`backed`]), or one arcade that this person lets vouch alone.
fn may_rest(hosts: &[(String, String)], may_alone: impl Fn(&str) -> bool) -> bool {
    match hosts {
        [] => false,
        [(l, _)] => may_alone(l),
        _ => true,
    }
}

/// Who a borrowed chain rests on, for a card: `who` speaks for its host, which `n` arcades count as.
fn held_by(name: &str, who: &str, n: usize) -> String {
    match n {
        0 | 1 => format!("Only one arcade ({who}) holds {name} right now."),
        n => format!("{n} arcades hold {name} right now, but they may all be one person's: they share an address, or are reached only through other arcades. This rests on one of them ({who})."),
    }
}

/// The one arcade a borrowed chain rests on, when nobody else lends it and this person hasn't let it vouch alone:
/// {chain, name, node, tag, note}. What a card shows before a swap there. None: nothing to warn about.
pub fn only_holder(node: &Node, p: &ChainParams) -> Option<Value> {
    if !is_borrowed(p.key) || crate::arcborrow::is(p) {
        return None;
    }
    let listed = one_per_host(node, p);
    if answering(node, p).len() < AGREE {
        // Those not dialled yet: whether they are there, and their keys, is known once they answered.
        std::thread::scope(|s| {
            for (l, _) in listed.iter().filter(|x| lender_key(&x.0).is_none()) {
                s.spawn(move || call(node, l, p, json!([["getblockcount", []]])));
            }
        });
    }
    let there = answering(node, p);
    let (l, host) = match &there[..] {
        [] => listed.first()?,
        [one] => one,
        _ => return None,
    };
    let id = lender_key(l);
    if id.as_ref().is_some_and(|k| trusted_alone(node, p.key).contains(k)) {
        return None;
    }
    let tag = id.as_deref().and_then(crate::handlegate::proven);
    let who = tag.as_ref().map(|t| format!("@{t}")).or(id.as_ref().map(|k| format!("arcade {}", &k[..16]))).unwrap_or("one arcade".into());
    // Others that count as no second host (reached through relays, or beside one another): they may be one person's.
    let ids = dial_ids(node, p);
    let beside: BTreeSet<String> = lender_host_list(node, p, &all_lenders(node, p)).into_iter().filter(|x| (x.1 == *host || x.1 == RELAYED) && lender_key(&x.0).is_some())
        .map(|(l, _)| crate::crvia::peer_of(&l).map(String::from).or_else(|| ids.get(&l).cloned()).unwrap_or(l)).collect();
    Some(json!({"chain": p.key, "name": p.name, "node": id, "tag": tag, "arcades": beside.len(),
        "note": format!("{} If it is wrong about a payment, you could lose what you put into this swap. For the most security, install {} on this computer first.", held_by(p.name, &who, beside.len()), p.name)}))
}

// ---------------- the wallet's scripts ----------------

/// Where a watched script's key is.
#[derive(Clone, Debug)]
pub enum KeySrc {
    /// Home wallet tag slot (m/44'/coin'/0'/0/i).
    Tag(u32),
    /// Another address kind of a home wallet tag slot (m/49', m/84', m/86').
    TagKind(u32, arcade_wallet::keys::AddrKind),
    /// An imported key (wallet.link), by its name in the secrets ("<net>/<address>").
    Imported(String),
    /// Watched only here (no key known to this module).
    None,
}

#[derive(Clone, Debug)]
pub struct Watched {
    pub address: String,
    pub script: Vec<u8>,
    pub key: KeySrc,
}

/// Every script this wallet watches on a chain: home-wallet tag keys, and keys imported via
/// wallet.link. HOOK: further sources (e.g. importsvc::wallets_on, which also gives
/// p2sh-p2wpkh and p2wpkh scripts) go here; everything else works by script.
pub fn watched(node: &Node, p: &ChainParams) -> Vec<Watched> {
    let mut out: Vec<Watched> = Vec::new();
    let add = |out: &mut Vec<Watched>, w: Watched| {
        if !out.iter().any(|x| x.script == w.script) {
            out.push(w);
        }
    };
    let mut keys = node.app.tag_keys(p.chain_no).unwrap_or_default();
    if keys.is_empty() && node.app.has_wallet().unwrap_or(false) {
        if let Ok((k, _)) = node.app.tag_key(p, 0) {
            keys.push(k);
        }
    }
    for k in keys {
        let pk = hex::decode(&k.pubkey).ok().and_then(|b| arcade_wallet::secp256k1::PublicKey::from_slice(&b).ok());
        match pk {
            // Every address of the key: on DigiByte its dgb1... address first, then D...; then
            // the slot's other address kinds (nested and native SegWit, Taproot).
            Some(pk) => {
                for (a, s) in crate::coinsend::key_scripts(p, &pk) {
                    add(&mut out, Watched { address: a, script: s, key: KeySrc::Tag(k.index) });
                }
                for (kd, v) in crate::coinsend::own_addresses(node, p, &k) {
                    if kd != arcade_wallet::keys::AddrKind::Legacy {
                        for (a, s) in v {
                            add(&mut out, Watched { address: a, script: s, key: KeySrc::TagKind(k.index, kd) });
                        }
                    }
                }
                // DigiDollar coins sit at the key's Taproot output (zero-value outputs).
                if let Some((a, _, s)) = crate::ddsvc::dd_address(p, &pk) {
                    add(&mut out, Watched { address: a, script: s, key: KeySrc::Tag(k.index) });
                }
            }
            None => {
                if let Some(s) = script_for_address(p, &k.address) {
                    add(&mut out, Watched { address: k.address.clone(), script: s, key: KeySrc::Tag(k.index) });
                }
            }
        }
    }
    // Imported wallets (any kind: legacy, P2SH-SegWit, native SegWit) of the account in use.
    for (a, script, _, _) in crate::importsvc::wallets_on(node, p.key) {
        add(&mut out, Watched { address: a.clone(), script, key: KeySrc::Imported(format!("{}/{a}", p.net)) });
    }
    // Wallets linked to our @tags whose key is kept here.
    for l in crate::links::mine(node, p.key).unwrap_or_default() {
        if l["key_here"] != true {
            continue;
        }
        let Some(a) = l["address"].as_str() else { continue };
        if let Some(s) = script_for_address(p, a) {
            add(&mut out, Watched { address: a.to_string(), script: s, key: KeySrc::Imported(format!("{}/{a}", p.net)) });
        }
    }
    // Testing aid: ARCADE_BORROW_WATCH="dgb:D...,doge:D..." watches addresses without a key.
    if let Ok(v) = std::env::var("ARCADE_BORROW_WATCH") {
        for item in v.split(',') {
            if let Some((key, a)) = item.trim().split_once(':') {
                if key == p.key {
                    if let Some(s) = script_for_address(p, a) {
                        add(&mut out, Watched { address: a.to_string(), script: s, key: KeySrc::None });
                    }
                }
            }
        }
    }
    out
}

fn key_of(node: &Node, p: &ChainParams, src: &KeySrc) -> Option<arcade_wallet::SecretKey> {
    match src {
        KeySrc::Tag(i) => node.app.tag_key(p, *i).ok().map(|x| x.1),
        KeySrc::TagKind(i, kd) => node.app.kind_keys(p, &[*kd], *i).ok().and_then(|v| v.first().copied()),
        KeySrc::Imported(name) => {
            // An imported wallet (WIF or words) first; else a linked wallet's WIF.
            let addr = name.rsplit('/').next().unwrap_or("");
            if let Some((_, _, sk, _)) = crate::importsvc::wallets_on(node, p.key).into_iter().find(|w| w.0 == addr) {
                return Some(sk);
            }
            let wif = node.app.imported_key(name).ok().flatten()?;
            let (v, sk, _) = arcade_wallet::keys::from_wif(std::str::from_utf8(&wif).ok()?.trim())?;
            (v == p.wif_version).then_some(sk)
        }
        KeySrc::None => None,
    }
}

// ---------------- lenders ----------------

#[derive(Default)]
struct Health {
    fails: Vec<u64>,
    rtt_ms: u64,
    last_err: String,
}

struct Conn {
    link: Option<Link>,
    next_id: u64,
    subbed: BTreeSet<String>,
}

#[derive(Default)]
pub struct Run {
    pub stop: AtomicBool,
    pub state: Mutex<String>,
    pub scan: Mutex<String>,
    /// The coin scan covered the addresses watched now, at the floor followed now: the coins older than the floor are
    /// read. Until then the wallet's figures on this chain are not known (crate::balknown), never a 0.
    pub scan_done: AtomicBool,
    /// The headers kept were checked against the chain's ASERT rule since the start ([`breaks_asert`]).
    asert_checked: AtomicBool,
}

#[derive(Default)]
struct State {
    runs: Mutex<BTreeMap<String, Arc<Run>>>,
    conns: Mutex<BTreeMap<String, Arc<Mutex<Conn>>>>,
    health: Mutex<BTreeMap<String, Health>>,
    /// chain key -> lender addr -> (tip, when told)
    tips: Mutex<BTreeMap<String, BTreeMap<String, (u64, u64)>>>,
    /// chain key -> scripts watched (for pushed mempool transactions)
    watch: Mutex<BTreeMap<String, HashSet<Vec<u8>>>>,
    /// chain key -> unconfirmed transactions touching this wallet: txid -> (raw, seen)
    pool: Mutex<BTreeMap<String, BTreeMap<Hash256, (Vec<u8>, u64)>>>,
    /// chain key -> transactions of `pool` a lender pushed, not sent from here: txid -> the coins of ours it was seen to
    /// spend with a signature that checks out. What else it says it spends counts for nothing here ([`waiting_spends`]).
    pushed: Mutex<BTreeMap<String, HashMap<Hash256, HashSet<OutPoint>>>>,
    /// lender address dialled -> the node key the link's handshake proved
    proved: Mutex<BTreeMap<String, String>>,
    /// lender -> when we last asked its arcade_coinscan
    scan_at: Mutex<BTreeMap<String, u64>>,
    /// (lender, chain key) -> skip its coin scan until (it doesn't answer it)
    scan_no: Mutex<BTreeMap<(String, String), u64>>,
    /// lender node id -> the nets we last asked it to push, over its mesh link (crvia)
    subbed_via: Mutex<BTreeMap<String, BTreeSet<String>>>,
    /// chain key -> what lenders last named a few blocks under their tips (`agree_now`)
    agreed: Mutex<BTreeMap<String, Agreement>>,
    /// lender host name -> (when looked up, its address), for counting lenders by address
    resolved: Mutex<BTreeMap<String, (u64, Option<std::net::IpAddr>)>>,
    /// chain key -> lender host -> (named the agreed block when last compared, when)
    named: Mutex<BTreeMap<String, BTreeMap<String, (bool, u64)>>>,
    /// (chain key, lender addr) -> when a block of its branch last didn't pass ([`refuse`])
    refused: Mutex<BTreeMap<(String, String), u64>>,
    /// chain key -> the wallet's coins as a lender reads them above the followed tip (the ARCADE chain, behind its headers)
    ahead: Mutex<BTreeMap<String, Ahead>>,
}

static ST: LazyLock<State> = LazyLock::new(State::default);

fn recent_fails(addr: &str) -> usize {
    let cut = arcade_app::now().saturating_sub(600);
    ST.health.lock().unwrap().get(addr).map(|h| h.fails.iter().filter(|t| **t >= cut).count()).unwrap_or(0)
}

/// A lender whose blocks don't pass on a chain with a new difficulty rule may never have taken it: left out for that
/// chain while another lends it (its other chains are as good as before), and the lenders are compared again without it.
fn refuse(p: &ChainParams, addr: &str) {
    if p.asert.is_none() {
        return;
    }
    let known = refused(p.key, addr);
    ST.refused.lock().unwrap().insert((p.key.to_string(), addr.to_string()), arcade_app::now());
    if !known {
        ST.named.lock().unwrap().remove(p.key);
        ST.agreed.lock().unwrap().remove(p.key);
    }
}

fn refused(key: &str, addr: &str) -> bool {
    refused_at(key, addr).is_some()
}

/// When a lender still resting was last refused.
fn refused_at(key: &str, addr: &str) -> Option<u64> {
    ST.refused.lock().unwrap().get(&(key.to_string(), addr.to_string())).copied().filter(|at| arcade_app::now() < at + REFUSED_REST)
}

/// The lenders answers are taken from: `all_lenders` without those that can't be trusted to
/// answer for the chain this arcade follows, hosts that named the agreed block first.
///
/// Left out: a lender whose host named another block than the one most hosts (and this arcade)
/// named when lenders were last compared, until it names that block again; and a lender that
/// stopped far behind the others (`stalled`), until it catches up. Lenders not compared yet are
/// still used, after the agreed ones: one lender alone is a caution (yellow), not a refusal.
pub fn lenders(node: &Node, p: &ChainParams) -> Vec<String> {
    let all = all_lenders(node, p);
    // Every one refused: asked in turn, whatever they named. Each block is checked anyway, and one refused for a
    // passing error has to come up again.
    let in_turn = all.first().is_some_and(|a| refused(p.key, a));
    let hosts: BTreeMap<String, String> = lender_host_list(node, p, &all).into_iter().collect();
    let named = ST.named.lock().unwrap().get(p.key).cloned().unwrap_or_default();
    let said = |a: &str| hosts.get(a).filter(|_| !in_turn).and_then(|h| named_same(&named, a, h));
    let tips = lender_tips(node, p);
    let ours = state(node, p.key).and_then(|st| st["tip"].as_u64()).unwrap_or(0);
    let reference = tips_reference(&tips.values().copied().collect::<Vec<_>>(), ours);
    let mut v: Vec<String> = all.into_iter().filter(|a| said(a) != Some(false) && !tips.get(a).is_some_and(|t| stalled(p.key, *t, reference))).collect();
    // Stable: the agreed first, the order of `all_lenders` kept within each.
    v.sort_by_key(|a| said(a) != Some(true));
    v
}

/// Each lender's tip: the one it told last, else the one its offer carries.
fn lender_tips(node: &Node, p: &ChainParams) -> BTreeMap<String, u64> {
    let told = ST.tips.lock().unwrap().get(p.key).cloned().unwrap_or_default();
    let mut out = BTreeMap::new();
    for (_, addr, kind, h) in node.offers_for(p.key) {
        if kind == "cr" {
            out.insert(addr.clone(), told.get(&addr).map(|x| x.0).unwrap_or(h));
        }
    }
    for (id, h) in node.cr_offerers(p.key) {
        let via = crate::crvia::name(&id);
        out.insert(via.clone(), told.get(&via).map(|x| x.0).unwrap_or(h));
    }
    out
}

/// Keep which hosts named `hash` (the block most hosts named, or this arcade's) at a comparison
/// and which named another; hosts that didn't answer keep what they said before. Relayed lenders are kept each by itself:
/// one that lies says nothing of the others. They are marked as naming another block only where a host reached directly
/// names this one; among themselves nobody's word settles which of them is wrong.
fn note_named(key: &str, ag: &Agreement, hash: Hash256) {
    let mut m = ST.named.lock().unwrap();
    let e = m.entry(key.to_string()).or_default();
    // (Where several answers stand for one host, one that names another block is what is kept.)
    for same in [true, false] {
        for (host, _) in ag.answers.iter().filter(|x| x.0 != RELAYED && (x.1 == hash) == same) {
            e.insert(host.clone(), (same, ag.at));
        }
    }
    let settled = ag.answers.iter().any(|x| x.0 != RELAYED && x.1 == hash);
    for (lender, h) in &ag.relayed {
        if *h == hash || settled {
            e.insert(lender.clone(), (*h == hash, ag.at));
        } else {
            e.remove(lender);
        }
    }
}

/// What a lender on `host` said when lenders were last compared ([`note_named`]): the agreed block, or another.
fn named_same(named: &BTreeMap<String, (bool, u64)>, lender: &str, host: &str) -> Option<bool> {
    named.get(if host == RELAYED { lender } else { host }).map(|x| x.0)
}

/// Arcades lending a chain's Core node: fewest recent failures first, then quickest; a lender
/// with 3 failures in the last 10 minutes is skipped, and one `refused` on this chain (where all
/// of them are, the one refused longest ago comes first). Every other one, also those `lenders`
/// leaves out: lenders are compared from this list, so one that disagreed can be found agreeing again.
///
/// A lender whose mesh link is up is also offered over that link (crvia), after the ones we
/// can dial: the way to one we can't (behind a NAT, linked over UDP only).
fn all_lenders(node: &Node, p: &ChainParams) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for (_, addr, kind, _) in node.offers_for(p.key) {
        if kind == "cr" && !v.contains(&addr) {
            v.push(addr);
        }
    }
    for (id, _) in node.cr_offerers(p.key) {
        let via = crate::crvia::name(&id);
        if crate::crvia::linked(&id) && !v.contains(&via) {
            v.push(via);
        }
    }
    if v.iter().any(|a| !refused(p.key, a)) {
        v.retain(|a| !refused(p.key, a));
    }
    let rtts: HashMap<String, u64> = ST.health.lock().unwrap().iter().map(|(a, x)| (a.clone(), if x.rtt_ms == 0 { 5_000 } else { x.rtt_ms })).collect();
    let rtt = |a: &str| rtts.get(a).copied().unwrap_or(5_000);
    // Lenders failing lately drop out, unless every one of them does: then the asking arcade is the slow side (a loaded
    // laptop whose asks all time out, Kiko 2026-11-25: love's wallet read 0 with no lender left), and the least failed
    // are still asked.
    if v.iter().any(|a| recent_fails(a) < 3) {
        v.retain(|a| recent_fails(a) < 3);
    }
    // A link of our own first: big answers over a mesh link hold up its other traffic.
    v.sort_by_key(|a| (refused_at(p.key, a), recent_fails(a), crate::crvia::peer_of(a).is_some(), rtt(a)));
    v
}

fn fail(addr: &str, err: &str) {
    let mut h = ST.health.lock().unwrap();
    let x = h.entry(addr.to_string()).or_default();
    x.fails.push(arcade_app::now());
    if x.fails.len() > 20 {
        x.fails.remove(0);
    }
    x.last_err = err.chars().take(200).collect();
}

/// Lenders' tips told within this many seconds of the newest are compared with one another.
const TIPS_TOGETHER: u64 = 20;

fn note_tip(key: &str, addr: &str, h: u64) {
    ST.tips.lock().unwrap().entry(key.to_string()).or_default().insert(addr.to_string(), (h, arcade_app::now()));
}

/// Frames a lender pushes on our link: offers (their tips), mempool transactions after a sub.
fn on_push(addr: &str, f: &Frame) {
    if f.kind() != "cr" {
        return;
    }
    match f.head["op"].as_str().unwrap_or("") {
        "offer" => {
            if let Some(nets) = f.head["nets"].as_object() {
                for (net, v) in nets {
                    if let (Some(p), Some(h)) = (by_net(net), v["h"].as_u64()) {
                        note_tip(p.key, addr, h);
                    }
                }
            }
        }
        "tx" => {
            let Some(p) = f.head["net"].as_str().and_then(by_net) else { return };
            let Ok(tx) = Tx::parse_with(&f.blob, &p.format) else { return };
            let ours = {
                let w = ST.watch.lock().unwrap();
                let Some(set) = w.get(p.key) else { return };
                tx.outputs.iter().any(|o| set.contains(&o.script_pubkey))
            };
            // (When first seen stays: a lender pushing it again doesn't keep it from the day's limit.)
            // (A coin of ours spent with a signature that fails: not a transaction anybody will take.)
            let Some(spent) = spends_ours(p, &tx) else { return };
            if (ours || !spent.is_empty()) && !known_mined(p, &tx.txid) {
                let mut pool = ST.pool.lock().unwrap();
                let pool = pool.entry(p.key.to_string()).or_default();
                let mut pushed = ST.pushed.lock().unwrap();
                let pushed = pushed.entry(p.key.to_string()).or_default();
                pushed.retain(|t, _| pool.contains_key(t));
                if pushed.len() < PUSHED_MOST && !pool.contains_key(&tx.txid) {
                    pool.insert(tx.txid, (f.blob.clone(), arcade_app::now()));
                    pushed.insert(tx.txid, spent);
                }
            }
        }
        "gone" => {
            let Some(p) = f.head["net"].as_str().and_then(by_net) else { return };
            let mut pool = ST.pool.lock().unwrap();
            if let (Some(m), Some(ids)) = (pool.get_mut(p.key), f.head["ids"].as_array()) {
                for id in ids.iter().filter_map(|x| x.as_str()).filter_map(|s| Hash256::from_hex(s).ok()) {
                    m.remove(&id);
                }
            }
        }
        _ => {}
    }
}

/// Spent-by-mempool check needs the coin rows; set by the runner (a node handle for on_push).
static NODE: std::sync::OnceLock<std::sync::Weak<Node>> = std::sync::OnceLock::new();

/// The running node, for work that must outlive the call that started it (crate::marketsvc's holdings: a chain whose
/// lenders are slow is left out after a while, its read finishing on its own). None in tests without a runner.
pub(crate) fn node_handle() -> Option<Arc<Node>> {
    NODE.get().and_then(|w| w.upgrade())
}

/// Pushed transactions kept per chain, at most.
const PUSHED_MOST: usize = 2_000;

/// The coins of ours a pushed transaction spends with a signature that checks out; None when one of its signatures on
/// our coins fails.
fn spends_ours(p: &ChainParams, tx: &Tx) -> Option<HashSet<OutPoint>> {
    let mut out = HashSet::new();
    let Some(node) = NODE.get().and_then(|w| w.upgrade()) else { return Some(out) };
    let known: Vec<Option<Utxo>> = tx
        .inputs
        .iter()
        .map(|i| {
            let c = coin(&node, p, &i.prevout)?;
            Some(Utxo { outpoint: i.prevout, value: c["v"].as_u64()?, script: hex::decode(c["s"].as_str()?).ok()? })
        })
        .collect();
    let whole = known.iter().all(Option::is_some);
    let coins: Vec<Utxo> = known.iter().zip(&tx.inputs).map(|(k, i)| k.clone().unwrap_or(Utxo { outpoint: i.prevout, value: 0, script: Vec::new() })).collect();
    for (n, k) in known.iter().enumerate() {
        let Some(k) = k else { continue };
        // A Taproot signature covers every coin spent: it can be checked only when all of them are known here.
        if !whole && k.script.len() == 34 && k.script[..2] == [0x51, 0x20] {
            continue;
        }
        match arcade_wallet::verify::input(p, tx, &coins, n) {
            Ok(()) => {
                out.insert(k.outpoint);
            }
            Err(arcade_wallet::verify::Refused::Bad(_)) => return None,
            Err(_) => {}
        }
    }
    Some(out)
}

/// The coins the transactions waiting on a borrowed chain spend, by transaction: all of one sent from here; of one a
/// lender pushed only our coins it was seen to spend (`State::pushed`).
fn waiting_spends(p: &ChainParams) -> Vec<(Tx, Vec<OutPoint>)> {
    let txs = pool_txs(p);
    let pushed = ST.pushed.lock().unwrap();
    let pushed = pushed.get(p.key);
    txs.into_iter()
        .map(|t| {
            let seen = pushed.and_then(|m| m.get(&t.txid));
            let ops = t.inputs.iter().map(|i| i.prevout).filter(|o| seen.is_none_or(|s| s.contains(o))).collect();
            (t, ops)
        })
        .collect()
}

/// A transaction sent from here (or known to be this arcade's): no longer only what a lender pushed.
fn not_only_pushed(p: &ChainParams, txid: &Hash256) {
    if let Some(m) = ST.pushed.lock().unwrap().get_mut(p.key) {
        m.remove(txid);
    }
}

/// Mempool pushes and offers a lender sends on its mesh link (to the batches we send there).
pub fn on_link_push(peer: &str, f: &Frame) {
    if matches!(f.head["op"].as_str(), Some("offer" | "tx" | "gone")) && ST.subbed_via.lock().unwrap().contains_key(peer) {
        on_push(&crate::crvia::name(peer), f);
    }
}

/// The nets we borrow from a lender (what a sub asks for).
fn nets_from(node: &Node, addr: &str) -> BTreeSet<String> {
    let runs: Vec<String> = ST.runs.lock().unwrap().keys().cloned().collect();
    let via = crate::crvia::peer_of(addr);
    runs.iter()
        .filter_map(|k| by_key(k))
        .filter(|p| match via {
            Some(id) => node.cr_offerers(p.key).iter().any(|o| o.0 == id),
            None => node.offers_for(p.key).iter().any(|o| o.2 == "cr" && o.1 == addr),
        })
        .map(|p| p.net.to_string())
        .collect()
}

/// The identity we borrow under: not our node id (existing arcades keep one link per node id,
/// and ours is already linked to them, as crsource notes), but a stable one derived from it, so
/// a lender's queued coin scan for us is still ours after a reconnect.
fn borrower_key(node: &Node) -> ed25519_dalek::SigningKey {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(node.identity.to_bytes());
    h.update(b"arcade v1.0 borrower");
    let seed: [u8; 32] = h.finalize().into();
    ed25519_dalek::SigningKey::from_bytes(&seed)
}

/// One batch of calls on a lender (over our borrower-identity link to it). Paced under their
/// per-borrower answer limit.
fn call(node: &Node, addr: &str, p: &ChainParams, calls: Value) -> Result<Vec<Value>, String> {
    if calls.as_array().map(|a| a.len()).unwrap_or(0) > crate::coreshare::MAX_CALLS {
        return Err("too many calls in one batch".into());
    }
    if let Some(peer) = crate::crvia::peer_of(addr) {
        return call_via(node, addr, peer, p, calls);
    }
    let conn = ST.conns.lock().unwrap().entry(addr.to_string()).or_insert_with(|| Arc::new(Mutex::new(Conn { link: None, next_id: 1, subbed: BTreeSet::new() }))).clone();
    let mut c = conn.lock().unwrap();
    let t0 = Instant::now();
    let r = (|| {
        if c.link.is_none() {
            let link = Link::dial_asking(addr, crate::meshsvc::NET, &borrower_key(node), None, Duration::from_secs(30))?;
            c.link = Some(link);
            c.subbed.clear();
        }
        // Mempool pushes for every net we borrow from this lender.
        let want = nets_from(node, addr);
        if want != c.subbed {
            let nets: Vec<&String> = want.iter().collect();
            c.link.as_mut().unwrap().send(&Frame::new(json!({"t": "cr", "op": "sub", "nets": nets}))).map_err(e)?;
            c.subbed = want;
        }
        let id = c.next_id;
        c.next_id += 1;
        let a = addr.to_string();
        crate::crsource::ask(c.link.as_mut().unwrap(), addr, p.net, id, &calls, &mut |f| on_push(&a, f))
    })();
    // Who answers there, for as long as it does: an address that failed is no lender's until it answers again.
    match (&r, &c.link) {
        (Ok(_), Some(link)) => {
            ST.proved.lock().unwrap().insert(addr.to_string(), link.peer_id.clone());
        }
        _ => {
            ST.proved.lock().unwrap().remove(addr);
            c.link = None;
        }
    }
    paced(addr, t0, &r);
    r
}

/// One batch on a lender over its mesh link (crvia): a lender we can't dial.
fn call_via(node: &Node, addr: &str, peer: &str, p: &ChainParams, calls: Value) -> Result<Vec<Value>, String> {
    let t0 = Instant::now();
    let r = (|| {
        let want = nets_from(node, addr);
        let fresh = ST.subbed_via.lock().unwrap().get(peer) != Some(&want);
        if fresh {
            let nets: Vec<&String> = want.iter().collect();
            crate::crvia::send(peer, Frame::new(json!({"t": "cr", "op": "sub", "nets": nets})))?;
            ST.subbed_via.lock().unwrap().insert(peer.to_string(), want);
        }
        let mut via = crate::crvia::Via::open(peer)?;
        let id = via.id;
        crate::crsource::ask(&mut via, addr, p.net, id, &calls, &mut |f| on_push(addr, f))
    })();
    paced(addr, t0, &r);
    if r.is_err() {
        ST.subbed_via.lock().unwrap().remove(peer);
    }
    r
}

/// After a batch: its time kept (or its failure), then paced under the lender's per-borrower
/// answer limit.
fn paced(addr: &str, t0: Instant, r: &Result<Vec<Value>, String>) {
    match r {
        Ok(a) => {
            let ms = t0.elapsed().as_millis() as u64;
            {
                let mut h = ST.health.lock().unwrap();
                let x = h.entry(addr.to_string()).or_default();
                x.rtt_ms = if x.rtt_ms == 0 { ms } else { (x.rtt_ms * 3 + ms) / 4 };
            }
            // Pace: answers of n bytes take at least n / PACE seconds.
            let bytes: usize = a.iter().map(|v| v["r"].as_str().map(|s| s.len()).unwrap_or(64)).sum();
            let need = Duration::from_secs_f64(bytes as f64 / PACE_BYTES_PER_S);
            if let Some(rest) = need.checked_sub(t0.elapsed()) {
                std::thread::sleep(rest);
            }
        }
        Err(x) => fail(addr, x),
    }
}

/// Drain frames lenders pushed while we were idle (mempool txs, offers, pings).
fn drain() {
    let conns: Vec<(String, Arc<Mutex<Conn>>)> = ST.conns.lock().unwrap().iter().map(|(a, c)| (a.clone(), c.clone())).collect();
    for (addr, conn) in conns {
        let Ok(mut c) = conn.try_lock() else { continue };
        let Some(link) = c.link.as_mut() else { continue };
        let mut dead = false;
        for _ in 0..200 {
            match link.ready(Duration::from_millis(1)) {
                Ok(true) => match link.recv() {
                    Ok(f) if f.kind() == "ping" => {
                        if link.send(&Frame::pong(&f)).is_err() {
                            dead = true;
                            break;
                        }
                    }
                    Ok(f) => on_push(&addr, &f),
                    Err(_) => {
                        dead = true;
                        break;
                    }
                },
                Ok(false) => break,
                Err(_) => {
                    dead = true;
                    break;
                }
            }
        }
        if dead {
            c.link = None;
        }
    }
}

fn r(v: &Value) -> Result<&Value, String> {
    crate::crsource::result(v, "lender:")
}

/// One batch of calls on one lender (an address [`lenders`] gives), paced as borrowing's own: what crate::monosord asks
/// a monOS arcade's chaind (its ord_* reads).
pub fn call_on(node: &Node, addr: &str, p: &ChainParams, calls: Value) -> Result<Vec<Value>, String> {
    call(node, addr, p, calls)
}

/// One call on the best lender of a chain that answers: its result. What crate::arcgit asks of an arcade lending the
/// ARCADE chain, whose git repositories aren't read here while the chain is only borrowed.
pub fn ask_lender(node: &Node, p: &ChainParams, method: &str, params: Value) -> Result<Value, String> {
    let (_, a) = call_any(node, p, json!([[method, params]]))?;
    r(&a[0]).cloned()
}

/// The same batch on the best lender that answers ([`call_any_that`], any answer).
fn call_any(node: &Node, p: &ChainParams, calls: Value) -> Result<(String, Vec<Value>), String> {
    call_any_that(node, p, calls, |_, _| true)
}

/// The same batch on the best lender that answers (up to three tried). One whose answer to a call isn't what was asked
/// for (`fits`: the call's place, its result) is passed over. An answer with an error in it is held while the
/// next is asked: one lender's "no such transaction" doesn't speak for them all. The one with the fewest errors counts.
fn call_any_that(node: &Node, p: &ChainParams, calls: Value, fits: impl Fn(usize, &Value) -> bool) -> Result<(String, Vec<Value>), String> {
    let ls = lenders(node, p);
    if ls.is_empty() {
        return Err(format!("no arcade on the mesh lends {} right now", p.name));
    }
    let mut last = String::new();
    let mut held: Option<(usize, String, Vec<Value>)> = None;
    for a in ls.iter().take(3) {
        match call(node, a, p, calls.clone()) {
            Ok(v) if v.len() == calls.as_array().map(|x| x.len()).unwrap_or(0) => {
                if v.iter().enumerate().any(|(i, x)| r(x).is_ok_and(|x| !fits(i, x))) {
                    fail(a, "not what was asked for");
                    last = format!("{a}: its answer isn't what was asked for");
                    continue;
                }
                let errors = v.iter().filter(|x| r(x).is_err()).count();
                if errors == 0 {
                    return Ok((a.clone(), v));
                }
                if held.as_ref().is_none_or(|h| errors < h.0) {
                    held = Some((errors, a.clone(), v));
                }
            }
            Ok(_) => {
                fail(a, "short answer");
                last = format!("{a}: short answer");
            }
            Err(x) => last = x,
        }
    }
    held.map(|(_, a, v)| (a, v)).ok_or(last)
}

// ---------------- agreement between lenders ----------------

/// The host part of an address: "host:port", "[v6]:port" or a bare host.
fn host_part(addr: &str) -> &str {
    let h = match addr.rsplit_once(':') {
        Some((h, port)) if port.parse::<u16>().is_ok() && (!h.contains(':') || h.starts_with('[')) => h,
        _ => addr,
    };
    h.trim_start_matches('[').trim_end_matches(']')
}

/// Lenders are counted by IPv4 /24 and IPv6 /48: machines one operator runs side by side in one
/// block of addresses count once (a home or a rented server gets a /64 up to a whole /48).
pub(crate) fn ip_bucket(ip: std::net::IpAddr) -> String {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            format!("{}.{}.{}.0/24", o[0], o[1], o[2])
        }
        std::net::IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}::/48", s[0], s[1], s[2])
        }
    }
}

/// An address's bucket (`ip_bucket`). A name is looked up first (kept RESOLVE_KEEP seconds), so
/// several names for one machine count once. None when it has no address.
pub(crate) fn bucket(addr: &str) -> Option<String> {
    let h = host_part(addr);
    if h.is_empty() {
        return None;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return Some(ip_bucket(ip));
    }
    let name = h.to_ascii_lowercase();
    let now = arcade_app::now();
    if let Some((at, ip)) = ST.resolved.lock().unwrap().get(&name).copied() {
        if now < at + RESOLVE_KEEP {
            return ip.map(ip_bucket);
        }
    }
    use std::net::ToSocketAddrs;
    let ip = (name.as_str(), 0u16).to_socket_addrs().ok().and_then(|mut a| a.next()).map(|a| a.ip());
    ST.resolved.lock().unwrap().insert(name, (now, ip));
    ip.map(ip_bucket)
}

/// The arcade behind each address offered for a chain: the key it proved when dialled; until then, one that offers it
/// (rather one linked directly: through a relay, the address is only what the relay said).
fn dial_ids(node: &Node, p: &ChainParams) -> BTreeMap<String, String> {
    let mut ids: BTreeMap<String, String> = BTreeMap::new();
    for (id, addr, _, _) in node.offers_for(p.key) {
        if !ids.contains_key(&addr) || crate::relaysvc::relay_of(&id).is_none() {
            ids.insert(addr, id);
        }
    }
    let proved = ST.proved.lock().unwrap();
    for (addr, id) in ids.iter_mut() {
        if let Some(k) = proved.get(addr) {
            *id = k.clone();
        }
    }
    ids
}

/// Lenders with the host each counts as: one over its mesh link by the remote address of that
/// link, one dialled directly by the address it is dialled at. An arcade offered both ways
/// counts as one host (where it is reached directly, else the first listed); a lender with no address is left out.
/// Those reached only through relays are all one host ([`RELAYED`]): any relay links whoever asks it to, so they may
/// all be one person's, whatever relays they come through.
fn lender_host_list(node: &Node, p: &ChainParams, ls: &[String]) -> Vec<(String, String)> {
    let ids = dial_ids(node, p);
    let proved = |l: &str| ST.proved.lock().unwrap().contains_key(l);
    let links: Vec<(String, String)> = node.links.lock().unwrap().values().map(|x| (x.node_id.clone(), x.addr.clone())).collect();
    // Where a link ends: for one over UDP, where it sends now.
    let far = |id: &str| links.iter().find(|x| x.0 == id).map(|x| crate::udpsvc::far_end(id).map_or_else(|| x.1.clone(), |a| a.to_string()));
    let mut of_node: BTreeMap<String, String> = BTreeMap::new();
    let mut found: Vec<(String, Option<String>, String)> = Vec::new();
    for l in ls {
        let (id, addr) = match crate::crvia::peer_of(l) {
            Some(id) => match far(id) {
                Some(a) => (Some(id.to_string()), a),
                None => continue,
            },
            None => (ids.get(l).cloned(), l.clone()),
        };
        // (An address that answered when dialled is reached without a relay.)
        let host = match id.as_deref().filter(|_| !proved(l)).and_then(crate::relaysvc::relay_of) {
            Some(_) => RELAYED.to_string(),
            None => match bucket(&addr) {
                Some(host) => host,
                None => continue,
            },
        };
        if let Some(id) = &id {
            let known = of_node.entry(id.clone()).or_insert_with(|| host.clone());
            if known == RELAYED {
                *known = host.clone();
            }
        }
        found.push((l.clone(), id, host));
    }
    found.into_iter().map(|(l, id, host)| (l, id.and_then(|i| of_node.get(&i).cloned()).unwrap_or(host))).collect()
}

/// The host arcade `id` counts as when several are asked the same thing, by the rule lenders are counted by
/// ([`lender_host_list`]): where its link comes from, or where it is dialled, as a [`bucket`]; one linked through a relay
/// is [`RELAYED`]. None when it has no address (or a name nobody can look up).
pub(crate) fn arcade_host(node: &Node, id: &str) -> Option<String> {
    if crate::relaysvc::relay_of(id).is_some() {
        return Some(RELAYED.into());
    }
    let link = node.links.lock().unwrap().values().find(|l| l.node_id == id).map(|l| l.addr.clone()).filter(|a| !a.is_empty());
    let link = link.map(|a| crate::udpsvc::far_end(id).map_or(a, |x| x.to_string()));
    let at = link.or_else(|| node.offers.lock().unwrap().get(id).map(|o| o.addr.clone()))?;
    bucket(&at)
}

/// The host of every lender reached only through a relay.
pub(crate) const RELAYED: &str = "relayed";

/// Relayed lenders asked when blocks are compared.
const RELAYED_ASK: usize = 3;

/// How many hosts a set of them counts as. Relayed ones count (as one) only where nobody is reached directly: beside a
/// direct lender they may be that one's own, so they add nothing to what it says. What they say against it is heard.
pub(crate) fn voices<'a>(hosts: impl Iterator<Item = &'a str>) -> usize {
    let hosts: BTreeSet<&str> = hosts.collect();
    hosts.len() - usize::from(hosts.len() > 1 && hosts.contains(RELAYED))
}

/// The first lender on each host that counts ([`voices`]), in the order given.
fn one_each(list: Vec<(String, String)>) -> Vec<(String, String)> {
    let direct = list.iter().any(|x| x.1 != RELAYED);
    let mut seen = BTreeSet::new();
    list.into_iter().filter(|x| !(direct && x.1 == RELAYED) && seen.insert(x.1.clone())).collect()
}

/// Lenders of a chain on different hosts.
fn lender_hosts(node: &Node, p: &ChainParams) -> usize {
    one_each(lender_host_list(node, p, &all_lenders(node, p))).len()
}

/// The lenders asked when blocks are compared: one on each host reached directly, up to AGREE_ASK hosts, and up to
/// RELAYED_ASK of those reached through relays: (lender, host). How many they count as: [`voices`].
fn one_per_host(node: &Node, p: &ChainParams) -> Vec<(String, String)> {
    to_compare(lender_host_list(node, p, &all_lenders(node, p)))
}

fn to_compare(list: Vec<(String, String)>) -> Vec<(String, String)> {
    let (relayed, direct): (Vec<_>, Vec<_>) = list.into_iter().partition(|x| x.1 == RELAYED);
    let mut v = one_each(direct);
    v.truncate(AGREE_ASK);
    v.extend(relayed.into_iter().take(RELAYED_ASK));
    v
}

/// One on each host that counts ([`one_each`]), of the lenders known to be there: linked now, or answered where they are dialled. An offer is only
/// a claim: one arcade could put up a second that never says anything.
fn answering(node: &Node, p: &ChainParams) -> Vec<(String, String)> {
    let ls: Vec<String> = all_lenders(node, p).into_iter().filter(|l| lender_key(l).is_some()).collect();
    let mut v = one_each(lender_host_list(node, p, &ls));
    v.truncate(AGREE_ASK);
    v
}

/// What lenders named as the block at `height` (asked at `at`): (host, hash) per lender that
/// answered.
#[derive(Debug, Clone)]
struct Agreement {
    height: u32,
    at: u64,
    /// Hosts that answered anything: how far they are, or the block.
    asked: usize,
    answers: Vec<(String, Hash256)>,
    /// The relayed ones among them, each by itself (in `answers` they are one host): (lender, hash).
    relayed: Vec<(String, Hash256)>,
}

/// The block lenders' answers settle on (`Agreement::pick`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pick {
    height: u32,
    hash: Hash256,
    /// Hosts that named it, as [`voices`] counts them.
    hosts: usize,
    /// Some host named another block.
    split: bool,
    /// How many hosts named another, as [`voices`] counts them.
    others: usize,
}

impl Agreement {
    /// The block most hosts name. On a tie: `current` (what this arcade follows) when it is one of
    /// the tied blocks, else the one the first-listed lender named. None when nobody answered.
    fn pick(&self, current: Option<Hash256>) -> Option<Pick> {
        let mut by: Vec<(Hash256, BTreeSet<&str>)> = Vec::new();
        for (host, h) in &self.answers {
            match by.iter_mut().find(|x| x.0 == *h) {
                Some(x) => {
                    x.1.insert(host);
                }
                None => by.push((*h, BTreeSet::from([host.as_str()]))),
            }
        }
        // Beside hosts reached directly, a block only relayed lenders name isn't picked; that they name another shows.
        let direct = self.answers.iter().any(|x| x.0 != RELAYED);
        let count = |hosts: &BTreeSet<&str>| hosts.iter().filter(|h| !direct || **h != RELAYED).count();
        let top = by.iter().map(|x| count(&x.1)).max()?;
        let tied: Vec<Hash256> = by.iter().filter(|x| count(&x.1) == top).map(|x| x.0).collect();
        let hash = current.filter(|c| tied.contains(c)).unwrap_or(tied[0]);
        Some(Pick { height: self.height, hash, hosts: top, split: by.len() > 1, others: voices(by.iter().filter(|x| x.0 != hash).flat_map(|x| x.1.iter().copied())) })
    }
}

/// The height to look for agreement at, from the tips lenders told (host, tip): FLOOR_DEPTH
/// under the highest tip more than half of the hosts say they have, so a few hosts claiming a far
/// higher one don't move it to where the others can't answer.
fn agree_height(tips: &[(String, u32)]) -> Option<u32> {
    let mut best: BTreeMap<&str, u32> = BTreeMap::new();
    let direct = tips.iter().any(|x| x.0 != RELAYED);
    for (host, t) in tips.iter().filter(|x| !direct || x.0 != RELAYED) {
        let e = best.entry(host).or_insert(*t);
        *e = (*e).max(*t);
    }
    let mut v: Vec<u32> = best.into_values().collect();
    v.sort_unstable_by(|a, b| b.cmp(a));
    Some(v.get(v.len() / 2)?.saturating_sub(FLOOR_DEPTH))
}

/// What each of `ls` (one lender per host) names as the blocks at `heights`, AGREE_BATCH hashes a
/// call.
fn named_at(node: &Node, p: &ChainParams, ls: &[(String, String)], heights: &[u32]) -> BTreeMap<u32, Agreement> {
    let now = arcade_app::now();
    let mut out: BTreeMap<u32, Agreement> = heights.iter().map(|h| (*h, Agreement { height: *h, at: now, asked: ls.len(), answers: Vec::new(), relayed: Vec::new() })).collect();
    for (l, host) in ls {
        for chunk in heights.chunks(AGREE_BATCH.min(crate::coreshare::MAX_CALLS)) {
            let calls: Vec<Value> = chunk.iter().map(|h| json!(["getblockhash", [h]])).collect();
            let Ok(a) = call(node, l, p, Value::Array(calls)) else { break };
            for (h, v) in chunk.iter().zip(a.iter()) {
                if let Some(hash) = r(v).ok().and_then(|v| v.as_str().and_then(|s| Hash256::from_hex(s).ok())) {
                    if let Some(x) = out.get_mut(h) {
                        x.answers.push((host.clone(), hash));
                        if host == RELAYED {
                            x.relayed.push((l.clone(), hash));
                        }
                    }
                }
            }
        }
    }
    out
}

/// Hosts that told their tip or named a block. (One that names a block but keeps its tip to itself counts too: else a
/// few of those lower what a majority is.)
fn answered(tips: &[(String, u32)], named: &[(String, Hash256)]) -> usize {
    voices(tips.iter().map(|x| x.0.as_str()).chain(named.iter().map(|x| x.0.as_str())))
}

/// Ask one lender on each host (up to AGREE_ASK hosts) for the block at `height`, or, with None,
/// at the height `agree_height` picks from their tips.
fn agree(node: &Node, p: &ChainParams, height: Option<u32>) -> Result<Agreement, String> {
    let ls = one_per_host(node, p);
    if ls.is_empty() {
        return Err(format!("no arcade on the mesh lends {} right now", p.name));
    }
    let mut told = None;
    let height = match height {
        Some(h) => h,
        None => {
            let mut tips = Vec::new();
            for (l, host) in &ls {
                if let Some(t) = call(node, l, p, json!([["getblockcount", []]])).ok().and_then(|a| r(&a[0]).ok().and_then(|v| v.as_u64())) {
                    note_tip(p.key, l, t);
                    tips.push((host.clone(), t as u32));
                }
            }
            let h = agree_height(&tips).ok_or_else(|| format!("no lender of {} told its tip", p.name))?;
            told = Some(tips);
            h
        }
    };
    let a = named_at(node, p, &ls, &[height]).remove(&height).ok_or_else(|| "no answer".to_string())?;
    Ok(Agreement { asked: told.map_or(voices(ls.iter().map(|x| x.1.as_str())), |t| answered(&t, &a.answers)), ..a })
}

/// What lenders named a few blocks under their tips (`agree`), asked at most once per
/// AGREE_AGAIN seconds per chain; in between the last answer (a failed look counts as one with
/// no answers, so lenders that don't answer aren't asked every round).
fn agree_now(node: &Node, p: &ChainParams) -> Result<Agreement, String> {
    let now = arcade_app::now();
    if let Some(a) = ST.agreed.lock().unwrap().get(p.key).filter(|a| now < a.at + AGREE_AGAIN).cloned() {
        return Ok(a);
    }
    let a = agree(node, p, None);
    let keep = a.clone().unwrap_or(Agreement { height: 0, at: now, asked: 0, answers: Vec::new(), relayed: Vec::new() });
    ST.agreed.lock().unwrap().insert(p.key.to_string(), keep);
    a
}

// ---------------- trust ----------------
//
// Kept under "borrow/<key>/trust", beside the floor's state (a new floor keeps it):
//   trust, note               the level shown (green, yellow, grey, red) and its sentence
//   agreed_at, agreed_hosts   when lenders on AGREE+ hosts last named our block as one, and how
//                             many hosts
//   cheap_from, ok_run        the first block far easier than the reference, and the blocks in
//                             a row since that met it
//   split_seen, split_note    when hosts last named different blocks, and where
//   split_money               when that last left no clear answer for the block kept here (money waits)
//   tips_seen, tips_note      when lenders' tips were last far apart

fn trust_rec(node: &Node, key: &str) -> Value {
    get_json(node, &k(key, "trust")).unwrap_or(json!({}))
}

fn put_trust(node: &Node, key: &str, v: &Value) {
    let _ = node.app.store.write(|w| w.put(arcade_app::META, &k(key, "trust"), v.to_string().as_bytes()));
}

/// A block joined on top: one far easier than the reference marks the chain from there (`cheap`);
/// REF_RECOVER blocks in a row that meet it end the mark. True when the record changed.
fn trust_block(rec: &mut Value, height: u32, cheap: bool) -> bool {
    if cheap {
        if rec["cheap_from"].is_null() {
            rec["cheap_from"] = json!(height);
        }
        rec["ok_run"] = json!(0);
        return true;
    }
    if rec["cheap_from"].is_null() {
        return false;
    }
    let n = rec["ok_run"].as_u64().unwrap_or(0) + 1;
    if n >= REF_RECOVER {
        rec["cheap_from"] = Value::Null;
        rec["ok_run"] = json!(0);
    } else {
        rec["ok_run"] = json!(n);
    }
    true
}

/// Lenders were compared at a block (`pk`, asked at `at`; `ours`: the block this arcade keeps
/// there, if any). Hosts naming different blocks, or one other than ours, mark the chain red
/// (shown only: it keeps following its own blocks). AGREE+ hosts naming ours as one make it green
/// for AGREE_FRESH; at or above a far easier block they end that block's mark (true: the
/// reference should start again from our tip).
fn trust_compared(rec: &mut Value, pk: &Pick, ours: Option<Hash256>, name: &str, at: u64) -> bool {
    if pk.split || ours.is_some_and(|o| o != pk.hash) {
        rec["split_seen"] = json!(at);
        // Money waits too, unless two hosts or more, and more than say otherwise, name one block, which is the one kept
        // here if any is: one lender that says something else turns the light red but can't stop payments.
        if ours.is_some_and(|o| o != pk.hash) || pk.hosts < AGREE || pk.hosts <= pk.others {
            rec["split_money"] = json!(at);
        }
        rec["split_note"] = json!(if pk.split {
            format!("Lenders of {name} name different blocks at height {}.", pk.height)
        } else {
            format!("Lenders of {name} name another block at height {} than the one this arcade follows.", pk.height)
        });
        return false;
    }
    if pk.hosts < AGREE {
        return false;
    }
    rec["agreed_at"] = json!(at);
    rec["agreed_hosts"] = json!(pk.hosts);
    if rec["cheap_from"].as_u64().is_some_and(|c| c <= pk.height as u64) {
        rec["cheap_from"] = Value::Null;
        rec["ok_run"] = json!(0);
        return true;
    }
    false
}

fn note_none(name: &str) -> String {
    format!("No arcade lends {name} right now.")
}

fn note_one() -> String {
    "One lender vouches for these blocks: take care with payments until a second one agrees.".to_string()
}

fn note_unchecked(hosts: usize) -> String {
    format!("Lenders on {hosts} hosts, their blocks not compared lately: take care with payments until they agree.")
}

/// The level now, from the record, the lender hosts reachable (`own_rules`: the chain's blocks
/// are checked by its own headers, the ARCADE chain) and a note when lenders' tips are far apart.
/// Returns the event to log: only when the chain turns red or stops being red.
fn trust_level(rec: &mut Value, hosts: usize, own_rules: bool, tips_note: Option<String>, name: &str, now: u64) -> Option<String> {
    if let Some(t) = tips_note {
        rec["tips_seen"] = json!(now);
        rec["tips_note"] = json!(t);
    }
    let recent = |k: &str| rec[k].as_u64().is_some_and(|t| now < t + RED_HOLD);
    // Hosts that named our block as one when lenders were last compared, if lately enough.
    let agreed = if rec["agreed_at"].as_u64().is_some_and(|t| now < t + AGREE_FRESH) { (rec["agreed_hosts"].as_u64().unwrap_or(0) as usize).min(hosts) } else { 0 };
    let (level, note, shown) = if let Some(h) = rec["cheap_from"].as_u64() {
        ("red", format!("Block {h} came in far easier than {name}'s recent difficulty: payments from block {h} on may not be real."), hosts)
    } else if recent("split_seen") {
        ("red", rec["split_note"].as_str().unwrap_or("Lenders name different blocks.").to_string(), hosts)
    } else if hosts == 0 {
        ("grey", note_none(name), 0)
    } else if recent("tips_seen") {
        // A lender a few blocks behind is usually only catching up: caution, not an alarm.
        ("yellow", format!("Lenders of {name} are at different heights ({}): take care with the newest payments.", rec["tips_note"].as_str().unwrap_or("")), hosts)
    } else if own_rules {
        ("green", "Every block is checked against the chain's own headers.".to_string(), hosts)
    } else if agreed >= AGREE {
        // Green only once lenders on two or more hosts named our block as one, lately.
        ("green", format!("{agreed} lender hosts named the same blocks as this arcade when last compared."), agreed)
    } else if hosts >= AGREE {
        ("yellow", note_unchecked(hosts), hosts)
    } else {
        ("yellow", note_one(), hosts)
    };
    let was_red = rec["trust"] == "red";
    // How many lender hosts vouch (shown in the dot; when green, those that agreed); no event.
    rec["hosts"] = json!(shown);
    rec["trust"] = json!(level);
    rec["note"] = json!(note);
    match (was_red, level == "red") {
        (false, true) => Some(format!("{name}: borrowed blocks marked red: {note}")),
        (true, false) => Some(format!("{name}: borrowed blocks no longer red ({level}): {note}")),
        _ => None,
    }
}

/// Lenders' tips told at about the same time that are further apart than the chain allows
/// (see `tips_apart`; `ours`: this arcade's tip of the borrowed chain).
fn tips_split(key: &str, ours: u64) -> Option<String> {
    let told: Vec<(u64, u64)> = ST.tips.lock().unwrap().get(key).map(|m| m.values().copied().collect()).unwrap_or_default();
    // Only tips told at about the same time can disagree: one told a while ago is behind
    // because the chain went on, not because its lender is on another chain.
    let newest = told.iter().map(|x| x.1).max().unwrap_or(0);
    let tips: Vec<u64> = told.iter().filter(|x| x.1 + TIPS_TOGETHER >= newest).map(|x| x.0).collect();
    tips_apart(key, &tips, ours)
}

/// About how many seconds a block of the chain takes, only to size the tip gaps below:
/// 60 s unless the chain is known to be faster or slower.
pub(crate) fn nominal_block_secs(key: &str) -> u64 {
    match key {
        "btc" | "btctest" => 600,
        "ltc" | "ltctest" | "ltcregtest" | "arc" => 150,
        "dgb" | "dgbtest" => 15,
        _ => 60,
    }
}

/// How many blocks apart lenders' tips told together may be: about two minutes of the chain's
/// blocks (offers cross the mesh at different speeds), never under 3. DigiByte's 15 s blocks
/// put honest lenders 4-6 blocks apart routinely; 3 blocks there was yellow most of the time.
fn tips_slack(key: &str) -> u64 {
    (120 / nominal_block_secs(key)).max(3)
}

/// How far below the reference tip a lender has stopped rather than fallen a little behind:
/// about an hour of the chain's blocks, never under 10. Such a lender knows none of the newest
/// payments, so it cannot speak against them; it is listed as far behind, not compared.
fn stalled_gap(key: &str) -> u64 {
    (3600 / nominal_block_secs(key)).max(10)
}

/// The tip lenders' tips are measured against: ours, which follows the chain's headers, but
/// never above the highest lender's (a tip above every lender is not ours to trust alone).
fn tips_reference(tips: &[u64], ours: u64) -> u64 {
    tips.iter().max().map_or(ours, |&m| if ours == 0 { m } else { ours.min(m) })
}

/// Whether a lender at `tip` has stopped far below the others (see `stalled_gap`).
fn stalled(key: &str, tip: u64, reference: u64) -> bool {
    tip + stalled_gap(key) < reference
}

/// "lenders disagree on the tip: a to b" when the tips of lenders still following the chain
/// are more than `tips_slack` apart. A lender far behind (`stalled`) is left out: it has
/// stopped, it is not on another chain. A lender far ahead stays in.
fn tips_apart(key: &str, tips: &[u64], ours: u64) -> Option<String> {
    let reference = tips_reference(tips, ours);
    let live: Vec<u64> = tips.iter().copied().filter(|&t| !stalled(key, t, reference)).collect();
    match (live.iter().min(), live.iter().max()) {
        (Some(a), Some(b)) if b - a > tips_slack(key) => Some(format!("lenders disagree on the tip: {a} to {b}")),
        _ => None,
    }
}

/// Work out a borrowed chain's level again and keep it; log the event a change to or from red
/// makes.
fn refresh_trust(node: &Node, p: &ChainParams) {
    let mut rec = trust_rec(node, p.key);
    let before = rec.clone();
    let hosts = lender_hosts(node, p);
    let ours = state(node, p.key).and_then(|st| st["tip"].as_u64()).unwrap_or(0);
    if let Some(ev) = trust_level(&mut rec, hosts, crate::arcborrow::is(p), tips_split(p.key, ours), p.name, arcade_app::now()) {
        let _ = node.app.event("borrow", &ev);
    }
    if rec != before {
        put_trust(node, p.key, &rec);
    }
}

/// Whether the reference difficulty limits blocks on this chain. Not where a block may be far
/// easier than the ones before it by the chain's own rules: testnets (minimum-difficulty
/// blocks), DigiByte and Kotia (several algorithms or proof of stake, each with its own
/// difficulty) and Wojakcoin (its window eases more than 4x a block); see `max_easier`.
fn ref_applies(p: &ChainParams) -> bool {
    p.max_easier && !p.min_difficulty_blocks
}

/// A block whose target is more than REF_EASIER times the reference target.
fn too_cheap(p: &ChainParams, bits: u32, ref_bits: u32) -> bool {
    if !ref_applies(p) {
        return false;
    }
    let (Some(t), Some(r)) = (target_from_bits(bits), target_from_bits(ref_bits)) else { return true };
    r.mul_u64(REF_EASIER).is_some_and(|max| t > max)
}

/// The reference after a block: the block's target when that is harder, else the reference
/// eased by 1/REF_EASE.
fn next_ref(ref_bits: u32, bits: u32) -> u32 {
    let (Some(r), Some(t)) = (target_from_bits(ref_bits), target_from_bits(bits)) else { return ref_bits };
    let eased = r.checked_add(r.div_u64(REF_EASE)).unwrap_or(r);
    bits_from_target(t.min(eased))
}

// ---------------- checks ----------------

/// A block as a lender sent it, checked against our own params: hash, merkle root, and proof of
/// work (AuxPoW included) on top of `parent` (our stored header, or one the lender gave when
/// there is none: then only the work is checked, not that it is the best chain). `below` is
/// the chain under it, parent first, as far as we store it: its time (and, where the chain
/// has the rule, its difficulty) is checked against those. Borrowing follows the lender's
/// tip and adds up no work, so a header whose work can't be checked weighs nothing here. `anchor`
/// is the ASERT anchor on the block's own branch, None where it isn't kept here ([`stored_anchor`]):
/// the block's bits are then not compared with the schedule.
fn check_block(p: &ChainParams, raw: &[u8], want: &Hash256, parent: &Header, height: u32, below: &[Header], anchor: Option<Anchor>) -> Result<Block, String> {
    let b = Block::parse_with(raw, &p.format).map_err(e)?;
    if b.id != *want || p.block_id(&b.header) != *want {
        return Err(format!("block {want}: the lender sent another block"));
    }
    arcade_chain::params::check_block_body(p, &b).map_err(|x| format!("block {want}: {x}"))?;
    check_context(p, &b.header, height, below, arcade_app::now()).map_err(|x| format!("block {want}: {x}"))?;
    check_asert(p, &b.header, height, parent, anchor).map_err(|x| format!("block {want}: {x}"))?;
    match check_header(p, &b.header, parent, height).map_err(|x| format!("block {want}: {x}"))? {
        PowCheck::AuxPow => {
            let a = b.auxpow.as_ref().ok_or("AuxPoW flag without data")?;
            arcade_chain::params::check_auxpow_proof(p, &b.header, b.id, a, height).map_err(|x| format!("block {want}: {x}"))?;
        }
        PowCheck::NeedsBlock => {
            check_block_work(p, &b, height).map_err(|x| format!("block {want}: {x}"))?;
        }
        PowCheck::Verified | PowCheck::NotCheckable => {}
    }
    Ok(b)
}

/// Our stored headers under `height`, parent first: up to MEDIAN_TIME_SPAN, stopping at the
/// floor or a break in the links.
fn stored_below(node: &Node, p: &ChainParams, height: u32) -> Vec<Header> {
    let mut v: Vec<Header> = Vec::with_capacity(MEDIAN_TIME_SPAN);
    let mut want_hash: Option<Hash256> = None;
    for h in (height.saturating_sub(MEDIAN_TIME_SPAN as u32)..height).rev() {
        let Some((hash, hdr)) = stored_header(node, p, h) else { break };
        if want_hash.is_some_and(|w| w != hash) {
            break;
        }
        want_hash = Some(hdr.prev);
        v.push(hdr);
    }
    v
}

/// The ASERT anchor on the chain followed here ([`ChainParams::asert`]). None on a chain without the rule, and where
/// borrowing started above the block before the anchor: each lender's branch is then held to its own ([`lent_anchor`]).
fn stored_anchor(node: &Node, p: &ChainParams) -> Option<Anchor> {
    let at = p.asert?.anchor_height();
    let (_, anchor) = stored_header(node, p, at)?;
    let (id, parent) = stored_header(node, p, at - 1)?;
    (anchor.prev == id).then_some(Anchor { bits: anchor.bits, parent_time: parent.time })
}

/// Headers by id as `lender` has them, each the one its id names. (Asked in words: a lender that installed the chain
/// from a snapshot has old headers without their blocks.) One that answers without them is refused.
fn lent_headers(node: &Node, p: &ChainParams, lender: &str, ids: &[Hash256]) -> Result<Vec<Header>, String> {
    let a = call(node, lender, p, Value::Array(ids.iter().map(|id| json!(["getblockheader", [id.to_hex(), true]])).collect()))?;
    let read = |id: &Hash256, v: &Value| -> Option<Header> {
        let hash = |k: &str| Hash256::from_hex(v[k].as_str()?).ok();
        let num = |k: &str| u32::try_from(v[k].as_u64()?).ok();
        let h = Header {
            version: v["version"].as_i64()? as i32,
            prev: hash("previousblockhash")?,
            merkle_root: hash("merkleroot")?,
            time: num("time")?,
            bits: u32::from_str_radix(v["bits"].as_str()?, 16).ok()?,
            nonce: num("nonce")?,
        };
        (p.block_id(&h) == *id).then_some(h)
    };
    ids.iter().enumerate().map(|(i, id)| read(id, r(a.get(i).ok_or("short answer")?)?).ok_or_else(|| format!("bad header {id}"))).collect::<Result<_, _>>().inspect_err(|_| refuse(p, lender))
}

/// The ASERT anchor on the branch `lender` follows, from its own headers. It says nothing of the anchor on another
/// lender's branch: a wrong one only fails the lender that named it.
fn lent_anchor(node: &Node, p: &ChainParams, lender: &str) -> Result<Option<Anchor>, String> {
    let Some(rule) = p.asert else { return Ok(None) };
    let at = rule.anchor_height();
    let a = call(node, lender, p, json!([["getblockhash", [at - 1]], ["getblockhash", [at]]]))?;
    let ids: Vec<Hash256> = a.iter().map(|x| r(x).and_then(|v| Hash256::from_hex(v.as_str().unwrap_or("")).map_err(e))).collect::<Result<_, _>>().inspect_err(|_| refuse(p, lender))?;
    let hdrs = lent_headers(node, p, lender, &ids)?;
    if hdrs.len() != 2 || hdrs[1].prev != ids[0] {
        refuse(p, lender);
        return Err(format!("{lender}: its blocks {} and {at} don't link", at - 1));
    }
    Ok(Some(Anchor { bits: hdrs[1].bits, parent_time: hdrs[0].time }))
}

/// Whether the block `hdr` at `height`, which doesn't join the blocks kept here, keeps the chain's ASERT rule on the
/// branch of the `lender` that gave it. Asked before our blocks, and the anchor among them, go for that branch.
fn branch_keeps_asert(node: &Node, p: &ChainParams, lender: &str, hdr: &Header, height: u32) -> Result<(), String> {
    if p.asert.is_none_or(|r| height < r.from) {
        return Ok(());
    }
    let anchor = lent_anchor(node, p, lender)?;
    let parent = lent_headers(node, p, lender, &[hdr.prev])?[0];
    check_asert(p, hdr, height, &parent, anchor).map_err(|x| {
        refuse(p, lender);
        format!("{lender}: its block {height}: {x}")
    })
}

/// The first block kept here that breaks the chain's ASERT rule, where its anchor is kept too.
fn breaks_asert(node: &Node, p: &ChainParams, tip: u32) -> Option<u32> {
    let anchor = stored_anchor(node, p)?;
    let from = p.asert?.from;
    let mut parent = stored_header(node, p, from - 1)?.1;
    for h in from..=tip {
        let (_, hdr) = stored_header(node, p, h)?;
        if check_asert(p, &hdr, h, &parent, Some(anchor)).is_err() {
            return Some(h);
        }
        parent = hdr;
    }
    None
}

fn header_from_hex(s: &str) -> Result<Header, String> {
    let b = hex::decode(s).map_err(e)?;
    let a: [u8; 80] = b.get(..80).ok_or("short header")?.try_into().unwrap();
    Ok(Header::parse(&a))
}

/// Fetch a block by hash from a lender and check it. Where a header is kept here for its height, it must be the block
/// that header names. Returns (block, height, lender). Where none is kept, the height is the lender's word, and so is
/// that the block is on the chain at all: `stand` says whether it is.
fn fetch_checked(node: &Node, p: &ChainParams, hash: &Hash256) -> Result<(Block, u32, String), String> {
    let got = fetch_lent(node, p, hash)?;
    not_another(node, p, got.1, hash)?;
    Ok(got)
}

/// Refused: a block at a height where the headers followed here name another one.
fn not_another(node: &Node, p: &ChainParams, h: u32, hash: &Hash256) -> Result<(), String> {
    if !crate::arcborrow::is(p) && header_id(node, p, h).is_some_and(|ours| ours != *hash) {
        return Err(format!("block {hash} isn't on the {} chain followed here", p.name));
    }
    Ok(())
}

/// The same with only the block itself checked, its parent header the lender's where none is kept here: for starting
/// again at a block (its place on the chain is what the lenders' agreement says).
fn fetch_lent(node: &Node, p: &ChainParams, hash: &Hash256) -> Result<(Block, u32, String), String> {
    fetch_from(node, p, hash, false)
}

/// [`fetch_lent`]. Only `borrowing` refuses a lender whose block doesn't pass: a block looked up (in the explorer, or a
/// transaction's) may be on a branch the lender has left.
fn fetch_from(node: &Node, p: &ChainParams, hash: &Hash256, borrowing: bool) -> Result<(Block, u32, String), String> {
    if crate::arcborrow::is(p) {
        return crate::arcborrow::fetch(node, p, hash, &|calls| call_any(node, p, calls));
    }
    let hx = hash.to_hex();
    let (addr, a) = call_any(node, p, json!([["getblock", [hx, 0]], ["getblockheader", [hx, true]]]))?;
    let raw = hex::decode(r(&a[0])?.as_str().ok_or("bad block")?).map_err(e)?;
    let height = r(&a[1])?["height"].as_u64().ok_or("bad header")? as u32;
    let b0 = Block::parse_with(&raw, &p.format).map_err(e)?;
    let (parent, below, anchor) = match height.checked_sub(1).and_then(|h| stored_header(node, p, h)) {
        Some((ph, hdr)) if ph == b0.header.prev => (hdr, stored_below(node, p, height), stored_anchor(node, p)),
        _ if height == 0 => (b0.header, vec![], None),
        _ => {
            let pa = call(node, &addr, p, json!([["getblockheader", [b0.header.prev.to_hex(), false]]]))?;
            let hdr = header_from_hex(r(&pa[0])?.as_str().ok_or("bad header")?)?;
            (hdr, vec![hdr], None)
        }
    };
    if height == 0 {
        if *hash != p.genesis_hash() {
            return Err("not this chain's genesis".into());
        }
        return Ok((b0, 0, addr));
    }
    let b = check_block(p, &raw, hash, &parent, height, &below, anchor).inspect_err(|_| if borrowing { refuse(p, &addr) })?;
    Ok((b, height, addr))
}

// ---------------- which blocks count ----------------

/// How a block a lender named stands on the chain followed here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stand {
    /// It is the block at its height on the chain followed here, or one the floor's header goes back to.
    Followed,
    /// Deep under the floor: lenders on AGREE or more hosts name it there, more than name any other.
    Named,
    /// Deep under the floor, and one lender host's word is all there is (the chain shows yellow).
    OneHost,
    /// Not on the chain followed here, or above its tip.
    No,
}

/// Blocks under the floor whose ids are read down from the floor's header, each its child's `prev`; what lies deeper
/// rests on what lenders name.
const WALK: u32 = 2_000;

/// How `id` at `height` stands by the headers kept (`floor`..=`tip`); None when it lies under them.
fn stand_kept(node: &Node, p: &ChainParams, floor: u32, tip: u32, height: u32, id: &Hash256) -> Option<Stand> {
    if height < floor {
        return None;
    }
    let ours = height <= tip && header_id(node, p, height) == Some(*id);
    Some(if ours { Stand::Followed } else { Stand::No })
}

/// How lenders' answers at a height settle `id` there: named by AGREE hosts it stands; one named against it, by anyone
/// asked, and it doesn't. Else it has at most one host's word.
fn stand_named(ag: Option<&Agreement>, id: &Hash256) -> Stand {
    match ag.and_then(|a| a.pick(Some(*id))) {
        Some(pk) if pk.hash == *id && pk.hosts >= AGREE => Stand::Named,
        Some(pk) if pk.hash != *id || pk.split => Stand::No,
        _ => Stand::OneHost,
    }
}

/// What an older coin's row keeps of that: "hosts" when AGREE of them name its block, "split" when one reached directly
/// names another. (Relayed lenders cost nothing to make: what they say against it shows on the chain, not on the coin.)
fn named_backing(ag: Option<&Agreement>, id: &Hash256) -> Option<&'static str> {
    match stand_named(ag, id) {
        Stand::Named => Some("hosts"),
        Stand::No => ag?.answers.iter().any(|x| x.0 != RELAYED && x.1 != *id).then_some("split"),
        _ => None,
    }
}

/// How each (height, id) stands: every place that takes a block on a lender's word for its height asks this. A lender
/// can make a block with work of its own choosing on a parent it makes up (2026-12-24: such a block counted as mined,
/// with as many confirmations as the lender cared to say).
fn stand_all(node: &Node, p: &ChainParams, blocks: &[(u32, Hash256)]) -> Vec<Stand> {
    // The ARCADE chain: `arcborrow` gives and takes only blocks its checked headers name.
    if crate::arcborrow::is(p) {
        return vec![Stand::Followed; blocks.len()];
    }
    let st = state(node, p.key);
    let at = |k: &str| st.as_ref().and_then(|s| s[k].as_u64()).map(|x| x as u32);
    let kept = at("floor").zip(at("tip"));
    let mut out: Vec<Option<Stand>> = blocks.iter().map(|(h, id)| kept.and_then(|(floor, tip)| stand_kept(node, p, floor, tip, *h, id))).collect();
    if let Some((floor, _)) = kept {
        let near = |h: u32| floor.saturating_sub(h) <= WALK;
        if let Some(lo) = blocks.iter().zip(&out).filter(|((h, _), o)| o.is_none() && near(*h)).map(|(b, _)| b.0).min() {
            // (Lenders not answering: nothing is known, and nothing counts.)
            let ids = ids_below(node, p, floor, lo).unwrap_or_default();
            for ((h, id), o) in blocks.iter().zip(out.iter_mut()).filter(|((h, _), o)| o.is_none() && near(*h)) {
                *o = Some(if ids.get((floor - 1 - h) as usize) == Some(id) { Stand::Followed } else { Stand::No });
            }
        }
    }
    let deep: Vec<u32> = blocks.iter().zip(&out).filter(|(_, o)| o.is_none()).map(|(b, _)| b.0).collect::<BTreeSet<_>>().into_iter().collect();
    if !deep.is_empty() {
        let hosts = one_per_host(node, p);
        let named = if hosts.len() >= 2 { named_at(node, p, &hosts, &deep) } else { BTreeMap::new() };
        for ((h, id), o) in blocks.iter().zip(out.iter_mut()).filter(|(_, o)| o.is_none()) {
            *o = Some(stand_named(named.get(h), id));
        }
    }
    out.into_iter().map(|o| o.unwrap_or(Stand::No)).collect()
}

fn stand(node: &Node, p: &ChainParams, height: u32, id: &Hash256) -> Stand {
    stand_all(node, p, &[(height, *id)])[0]
}

/// The ids of the blocks from `floor` - 1 down to `lo`, in that order: headers read from lenders, each the one its
/// child names, down from the floor's own header. Kept once read.
fn ids_below(node: &Node, p: &ChainParams, floor: u32, lo: u32) -> Result<Vec<Hash256>, String> {
    /// By chain: the floor's id, the ids read under it, and the id the next one down must have.
    type Kept = HashMap<String, (Hash256, Vec<Hash256>, Hash256)>;
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    let (top_id, top) = stored_header(node, p, floor).ok_or("the floor's header isn't kept")?;
    let (mut ids, mut want) = match KEPT.lock().unwrap().as_ref().and_then(|k| k.get(p.key)) {
        Some((f, ids, want)) if *f == top_id => (ids.clone(), *want),
        _ => (Vec::new(), top.prev),
    };
    while floor - (ids.len() as u32) > lo {
        let at = floor - ids.len() as u32; // the lowest block known; the ones under it next
        let heights: Vec<u32> = (at.saturating_sub(AGREE_BATCH as u32).max(lo)..at).rev().collect();
        let (lender, a) = call_any(node, p, Value::Array(heights.iter().map(|h| json!(["getblockhash", [h]])).collect()))?;
        let named = a.iter().map(|v| r(v).map(|v| v.clone())).collect::<Result<Vec<_>, _>>()?;
        let a = call(node, &lender, p, Value::Array(named.iter().map(|id| json!(["getblockheader", [id, false]])).collect()))?;
        if a.len() != heights.len() {
            return Err("a lender left headers out".into());
        }
        for (h, v) in heights.iter().zip(&a) {
            let hdr = header_from_hex(r(v)?.as_str().ok_or("bad header")?)?;
            if p.block_id(&hdr) != want {
                fail(&lender, "a header that isn't the one the chain down from the floor names");
                return Err(format!("{} block {h}: {lender} sent another header than the one under the floor", p.name));
            }
            ids.push(want);
            want = hdr.prev;
        }
    }
    KEPT.lock().unwrap().get_or_insert_with(HashMap::new).insert(p.key.to_string(), (top_id, ids.clone(), want));
    Ok(ids)
}

/// The work of a header kept here (its proof was checked when its block came), as far as it was checked: a header
/// whose algorithm isn't implemented here counts the minimum ([`ChainParams::header_work`]).
fn checked_work(p: &ChainParams, h: &Header, height: u32) -> U256 {
    let check = match p.pow.algo(h.version, height) {
        _ if p.format.has_auxpow(h) => PowCheck::AuxPow,
        Some(Some(a)) if a.checkable() => PowCheck::Verified,
        _ => PowCheck::NotCheckable,
    };
    // (Not told the blocks mined again after a pause apart: borrowed, a staked chain counts for no money at all.)
    p.header_work(h.bits, check, height, false)
}

/// Fewest blocks to measure a chain's usual checked work by, and most ([`proven_blocks`]).
const PROVEN_LEAST: usize = 100;
const PROVEN_MOST: u32 = 1_000;

/// arcade_chaindb::proven's count for a borrowed chain: `above`, the checked work of each block from the payment's up,
/// measured against `usual`, that of the blocks under it (each less the minimum any block counts). 0 while too few
/// blocks under it are kept here to know what is usual.
fn proven_blocks(min: U256, usual: &[U256], above: &[U256]) -> u32 {
    let sum = |v: &[U256]| v.iter().fold(U256::ZERO, |a, w| a.checked_add(w.checked_sub(min).unwrap_or(U256::ZERO)).unwrap_or(U256::MAX));
    let base = sum(usual);
    if usual.len() < PROVEN_LEAST || base.is_zero() {
        return 0;
    }
    let n = sum(above).mul_u64(arcade_chaindb::proven::PROVEN_SHARE * usual.len() as u64).unwrap_or(U256::MAX).div(base);
    if n >= U256([above.len() as u64, 0, 0, 0]) { above.len() as u32 } else { n.0[0] as u32 }
}

/// The highest block that counts for money by the chain's colour record: none while lenders name different blocks, and
/// none from a far easier block on.
fn counts_to(rec: &Value, tip: u32, now: u64) -> Option<u32> {
    if rec["split_money"].as_u64().is_some_and(|t| now < t + RED_HOLD) {
        return None;
    }
    match rec["cheap_from"].as_u64() {
        Some(c) => (c as u32).checked_sub(1).map(|top| top.min(tip)),
        None => Some(tip),
    }
}

/// Confirmations for money of the followed chain's block at `height` (0 above the tip): the blocks from it to the tip
/// that count (`counts_to`); on a chain whose headers' bits aren't tied to its difficulty, the checked work in them.
fn counted(node: &Node, p: &ChainParams, height: u32) -> u32 {
    let Some(st) = state(node, p.key) else { return 0 };
    let (Some(floor), Some(tip)) = (st["floor"].as_u64(), st["tip"].as_u64()) else { return 0 };
    let (floor, tip) = (floor as u32, tip as u32);
    let Some(top) = counts_to(&trust_rec(node, p.key), tip, arcade_app::now()).filter(|t| *t >= height) else { return 0 };
    if !p.confirms_by_proven_work() {
        return top - height + 1;
    }
    // Up to the floor: where borrowing started, the chain as lenders named it.
    if height <= floor {
        return floor.min(top) - height + 1;
    }
    let works = |from: u32, to: u32| -> Vec<U256> { (from..=to).filter_map(|h| stored_header(node, p, h).map(|x| checked_work(p, &x.1, h))).collect() };
    let usual = works(height.saturating_sub(PROVEN_MOST).max(floor + 1), height - 1);
    proven_blocks(p.min_work(), &usual, &works(height, top))
}

/// Why nothing would confirm on a borrowed chain now, if so: asked before a swap puts anything on it.
pub fn confirms(node: &Node, p: &ChainParams) -> Result<(), String> {
    if crate::arcborrow::is(p) {
        return Ok(());
    }
    let Some(tip) = tip(node, p.key) else { return Err(format!("{} isn't followed here yet: try again in a minute", p.name)) };
    let rec = trust_rec(node, p.key);
    if counts_to(&rec, tip, arcade_app::now()) != Some(tip) {
        let why = rec["note"].as_str().filter(|_| rec["trust"] == "red").unwrap_or("its lenders don't agree on its blocks");
        return Err(format!("payments on {} can't be confirmed here now: {why}", p.name));
    }
    if p.confirms_by_proven_work() {
        let floor = state(node, p.key).and_then(|s| s["floor"].as_u64()).unwrap_or(0) as u32;
        if ((tip - floor.min(tip)) as usize) < PROVEN_LEAST {
            return Err(format!("this arcade has read {} of the {PROVEN_LEAST} {} blocks it needs to tell a real confirmation: try again later", tip - floor.min(tip), p.name));
        }
        if counted(node, p, tip.saturating_sub(24).max(floor + 1)) == 0 {
            return Err(format!("{}'s newest blocks here carry no work this arcade can check: a payment on it can't be confirmed", p.name));
        }
    }
    Ok(())
}

/// Blocks more that a payment waits for when another lender host is there but doesn't say what its block at that height is.
const ALONE_EXTRA: u32 = 3;

/// Whether the block at `height` counts with the lenders there are now: with one lender host its word stands (the chain
/// shows yellow); with more, one of the others must name the same block, or stay silent while ALONE_EXTRA more blocks come.
fn backed(ag: Option<&Agreement>, hosts: usize, id: &Hash256, n: u32) -> bool {
    match stand_named(ag, id) {
        Stand::Named => true,
        Stand::OneHost => hosts < AGREE || n > ALONE_EXTRA,
        _ => false,
    }
}

/// The id of the block at `height` on a borrowed chain, as the headers followed here say (None below their floor).
pub fn header_id(node: &Node, p: &ChainParams, height: u32) -> Option<Hash256> {
    stored_header(node, p, height).map(|x| x.0)
}

/// Blocks of a borrowed chain by height, each the one the headers followed here name (its id and merkle root
/// checked), fetched from lenders 40 at a time; below the headers' floor, each block is checked against its parent's
/// header and its own work instead ([`fetch_checked`]). What crate::ddmint reads oracle prices from: a lender can
/// leave a block out, but it can't hand over a price that wasn't mined.
pub fn checked_blocks(node: &Node, p: &ChainParams, heights: &[u32]) -> Result<Vec<(u32, Block)>, String> {
    let mut out = Vec::new();
    let mut named = Vec::new();
    let mut below = Vec::new();
    for &h in heights {
        match header_id(node, p, h) {
            Some(id) => named.push((h, id)),
            None => below.push(h),
        }
    }
    if !below.is_empty() {
        out.extend(below_floor(node, p, &below)?);
    }
    for part in named.chunks(40) {
        let calls: Vec<Value> = part.iter().map(|(_, id)| json!(["getblock", [id.to_hex(), 0]])).collect();
        let (lender, a) = call_any(node, p, Value::Array(calls))?;
        for ((h, id), v) in part.iter().zip(&a) {
            let raw = hex::decode(r(v)?.as_str().ok_or("bad block")?).map_err(e)?;
            let b = parse_block(p, &raw)?;
            if b.id != *id || b.computed_merkle_root() != b.header.merkle_root {
                fail(&lender, "a block that isn't the one the headers name");
                return Err(format!("{lender} sent another block for {} block {h}", p.name));
            }
            out.push((*h, b));
        }
    }
    Ok(out)
}

/// Blocks under the borrow floor (the first header followed here): every block from the lowest asked up to the
/// floor is fetched (ids 200 at a time, blocks 40 at a time) and checked down from the floor's header, each block's
/// id the `prev` its child names, so the floor's checked header vouches for all of them. Kept once checked.
fn below_floor(node: &Node, p: &ChainParams, heights: &[u32]) -> Result<Vec<(u32, Block)>, String> {
    static KEPT: Mutex<Option<HashMap<(String, u32), Block>>> = Mutex::new(None);
    let floor = state(node, p.key).and_then(|s| s["floor"].as_u64()).ok_or_else(|| format!("{} isn't followed here yet", p.name))? as u32;
    let (_, top) = stored_header(node, p, floor).ok_or("the floor's header isn't kept")?;
    let lo = *heights.iter().min().unwrap();
    if heights.iter().any(|h| *h >= floor) {
        return Err(format!("no header kept for some {} blocks above the floor {floor}", p.name));
    }
    // Down from the floor through the blocks checked before, then the rest from lenders.
    let mut got: HashMap<u32, Block> = HashMap::new();
    let (mut want, mut h) = (top.prev, floor);
    {
        let k = KEPT.lock().unwrap();
        while h > lo {
            match k.as_ref().and_then(|k| k.get(&(p.key.to_string(), h - 1))) {
                Some(b) if b.id == want => {
                    want = b.header.prev;
                    got.insert(h - 1, b.clone());
                    h -= 1;
                }
                _ => break,
            }
        }
    }
    if h > lo {
        let need: Vec<u32> = (lo..h).collect();
        let mut ids = Vec::new();
        for part in need.chunks(200) {
            let (_, a) = call_any(node, p, Value::Array(part.iter().map(|h| json!(["getblockhash", [h]])).collect()))?;
            for v in &a {
                ids.push(Hash256::from_hex(r(v)?.as_str().ok_or("bad hash")?).map_err(e)?);
            }
        }
        let mut blocks = Vec::new();
        for part in ids.chunks(40) {
            let (_, a) = call_any(node, p, Value::Array(part.iter().map(|id| json!(["getblock", [id.to_hex(), 0]])).collect()))?;
            for v in &a {
                blocks.push(parse_block(p, &hex::decode(r(v)?.as_str().ok_or("bad block")?).map_err(e)?)?);
            }
        }
        if blocks.len() != need.len() {
            return Err("a lender left blocks out".into());
        }
        // Each block is the one its child names, and holds the transactions its header commits to.
        let mut fresh = Vec::new();
        for (bh, b) in need.iter().zip(blocks).rev() {
            if b.id != want || b.computed_merkle_root() != b.header.merkle_root {
                return Err(format!("{} block {bh} from a lender isn't the one the chain down from the floor names", p.name));
            }
            want = b.header.prev;
            fresh.push((*bh, b));
        }
        let mut k = KEPT.lock().unwrap();
        let k = k.get_or_insert_with(HashMap::new);
        if k.len() > 5_000 {
            k.clear();
        }
        for (bh, b) in fresh {
            k.insert((p.key.to_string(), bh), b.clone());
            got.insert(bh, b);
        }
    }
    Ok(heights.iter().filter_map(|h| got.get(h).map(|b| (*h, b.clone()))).collect())
}

/// One call on lenders of a chain until `most` have answered, one per network bucket (`bucket`: machines side by side
/// count once), so their answers can be compared; at most 8 asked (older arcades don't know every call): (lender, its
/// answer) for each asked.
pub fn ask_each(node: &Node, p: &ChainParams, method: &str, params: Value, most: usize) -> Vec<(String, Result<Value, String>)> {
    let mut seen = HashSet::new();
    let mut out: Vec<(String, Result<Value, String>)> = Vec::new();
    for a in lenders(node, p) {
        if out.iter().filter(|x| x.1.is_ok()).count() >= most || out.len() >= 8 {
            break;
        }
        if !seen.insert(bucket(&a).unwrap_or_else(|| a.clone())) {
            continue;
        }
        let got = call(node, &a, p, json!([[method, params.clone()]])).and_then(|v| v.first().ok_or_else(|| "no answer".to_string()).and_then(|x| r(x).cloned()));
        out.push((a, got));
    }
    out
}

/// A genesis-list beacon (crate::arcgenesis) for an arcade that doesn't keep the beacon chain: the first block whose
/// header time is at or after `t`, once `depth` blocks are on it, as lenders of the chain say and checked here, so no
/// operator has to keep Bitcoin to take part. Every header read is the block it is named as, meets its own target (a
/// chain whose proof of work is its block id: Bitcoin), and at no easier a target than `easiest` (so a lender can't
/// make up a cheap one); the headers from it to `depth` link; and lenders in two network buckets name the same block
/// at its height (a trust colour's green: two sources agree). A few dozen calls, made once per beacon.
pub fn beacon_from_lenders(node: &Node, p: &ChainParams, t: u64, depth: u32, easiest: &arcade_chain::pow::U256) -> Result<Hash256, String> {
    let ls = lenders(node, p);
    let lender = ls.first().ok_or_else(|| format!("no arcade on the mesh lends {} right now", p.name))?.clone();
    let header_at = |h: u32| -> Result<(Hash256, Header), String> {
        let id = hash_at(node, p, Some(&lender), h)?;
        let a = call(node, &lender, p, json!([["getblockheader", [id.to_hex(), false]]]))?;
        let raw = hex::decode(r(a.first().ok_or("no answer")?)?.as_str().ok_or("bad header")?).map_err(e)?;
        let h80: [u8; 80] = raw.get(..80).ok_or("short header")?.try_into().unwrap();
        let hd = Header::parse(&h80);
        let worked = arcade_chain::pow::meets_target(&hd.hash(), hd.bits) && target_from_bits(hd.bits).is_some_and(|tg| tg <= *easiest);
        if hd.hash() != id || !worked {
            return Err(format!("{}: a header at {h} isn't {} with its proof of work", lender, p.name));
        }
        Ok((id, hd))
    };
    let a = call(node, &lender, p, json!([["getblockcount", []]]))?;
    let tip = r(a.first().ok_or("no answer")?)?.as_u64().ok_or("bad block count")? as u32;
    if (header_at(tip)?.1.time as u64) < t {
        return Err("not mined yet".into());
    }
    // Search a window behind the tip wide enough for the time since `t` (two minutes a block at the fastest, and some).
    let back = (arcade_app::now().saturating_sub(t) / 120 + 200).min(tip as u64) as u32;
    let (mut lo, mut hi) = (tip - back, tip);
    if header_at(lo)?.1.time as u64 >= t {
        return Err("the beacon's moment is too far back to look up".into());
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if header_at(mid)?.1.time as u64 >= t { hi = mid } else { lo = mid + 1 }
    }
    while lo > 0 && header_at(lo - 1)?.1.time as u64 >= t {
        lo -= 1;
    }
    if tip < lo + depth {
        return Err(format!("waiting for {depth} blocks on the beacon"));
    }
    let (id, _) = header_at(lo)?;
    let mut prev = id;
    for h in lo + 1..=lo + depth {
        let (next, hd) = header_at(h)?;
        if hd.prev != prev {
            return Err(format!("{lender}: the headers after the beacon don't link"));
        }
        prev = next;
    }
    let named: Vec<Hash256> = ask_each(node, p, "getblockhash", json!([lo]), 2).into_iter().filter_map(|(_, x)| x.ok()?.as_str().and_then(|h| Hash256::from_hex(h).ok())).collect();
    if named.len() < 2 || named.iter().any(|h| *h != id) {
        return Err(format!("two lenders in different networks don't name the same {} block at {lo} yet", p.name));
    }
    Ok(id)
}

/// A block as a lender sent it, read without checking it.
fn parse_block(p: &ChainParams, raw: &[u8]) -> Result<Block, String> {
    if crate::arcborrow::is(p) {
        return crate::arcborrow::parse(raw);
    }
    Block::parse_with(raw, &p.format).map_err(e)
}

/// The id of the block at a height: from a lender (`lender`, or the best one that answers).
/// On the ARCADE chain no lender is asked: it is what the headers this arcade follows say.
fn hash_at(node: &Node, p: &ChainParams, lender: Option<&str>, height: u32) -> Result<Hash256, String> {
    if crate::arcborrow::is(p) {
        return crate::arcborrow::id_at(node, p, height as u64).ok_or_else(|| format!("no header checked for block {height} yet"));
    }
    let calls = json!([["getblockhash", [height]]]);
    let a = match lender {
        Some(l) => call(node, l, p, calls)?,
        None => call_any(node, p, calls)?.1,
    };
    Hash256::from_hex(r(&a[0])?.as_str().ok_or("bad hash")?).map_err(e)
}

// ---------------- storage ----------------

fn k(key: &str, part: &str) -> Vec<u8> {
    format!("borrow/{key}/{part}").into_bytes()
}

fn k_h(key: &str, h: u32) -> Vec<u8> {
    let mut v = k(key, "h/");
    v.extend_from_slice(&h.to_be_bytes());
    v
}

fn k_u(key: &str, h: u32) -> Vec<u8> {
    let mut v = k(key, "u/");
    v.extend_from_slice(&h.to_be_bytes());
    v
}

fn k_c(key: &str, op: &OutPoint) -> Vec<u8> {
    let mut v = k(key, "c/");
    v.extend_from_slice(&op.txid.0);
    v.extend_from_slice(&op.vout.to_be_bytes());
    v
}

fn get_json(node: &Node, key: &[u8]) -> Option<Value> {
    node.app.store.read(|r| r.get(arcade_app::META, key)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok())
}

fn state(node: &Node, key: &str) -> Option<Value> {
    get_json(node, &k(key, "st"))
}

fn stored_header(node: &Node, p: &ChainParams, h: u32) -> Option<(Hash256, Header)> {
    let v = node.app.store.read(|r| r.get(arcade_app::META, &k_h(p.key, h))).ok().flatten()?;
    if v.len() < 112 {
        return None;
    }
    Some((Hash256(v[..32].try_into().unwrap()), Header::parse(v[32..112].try_into().unwrap())))
}

/// The height of a borrowed coin's block (None when it isn't one of ours, or isn't mined yet).
pub fn coin_height(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<u32> {
    coin_seen(node, p, op).and_then(|c| c["h"].as_u64()).map(|h| h as u32)
}

fn coin(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<Value> {
    get_json(node, &k_c(p.key, op))
}

/// A borrowed coin not spent yet: (script, value).
pub fn unspent_coin(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<(Vec<u8>, u64)> {
    let c = coin_seen(node, p, op).filter(|c| c["sp"].is_null())?;
    Some((hex::decode(c["s"].as_str()?).ok()?, c["v"].as_u64()?))
}

/// What spent a borrowed coin of this wallet: the txid in the block that did, "ahead" when lenders only say it is gone.
pub fn spent_by(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<String> {
    coin_seen(node, p, op)?["sp"].as_str().map(str::to_string)
}

/// What stands behind the block of a coin here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backing {
    /// Read from a block followed here, tied to the headers followed here, or named by lenders on AGREE or more hosts.
    Settled,
    /// One lender host's word: read from a coin scan, in a block too deep under those headers to be tied to them, that no
    /// second host named. (One kept before this was written down: so too.)
    OneWord,
    /// Lenders name different blocks there, or the one they name doesn't have this coin.
    Disputed,
}

/// What stands behind the coin `op` here (None: no such coin): the wallet's own coin as kept, else one read from a
/// lender's address index.
pub fn backing(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<Backing> {
    match coin(node, p, op) {
        Some(c) => Some(backing_of(&c)),
        None => checked_here(node, p, op).map(|c| if c.4 { Backing::OneWord } else { Backing::Settled }),
    }
}

/// [`backing`] as lists of coins say it: "one_word" (one arcade alone says its block is on the chain), "disputed", or null.
pub(crate) fn backing_name(node: &Node, p: &ChainParams, op: &OutPoint) -> Value {
    json!(match backing(node, p, op) {
        Some(Backing::OneWord) => Some("one_word"),
        Some(Backing::Disputed) => Some("disputed"),
        Some(Backing::Settled) | None => None,
    })
}

/// Whether lenders name different blocks for the coin `op`: it isn't spent, listed for a site or signed for on its own
/// until enough of them agree (a person may still pick it).
pub fn disputed(node: &Node, p: &ChainParams, op: &OutPoint) -> bool {
    backing(node, p, op) == Some(Backing::Disputed)
}

/// The caution of a send for how its coins are backed: yellow where one arcade's word is all there is, red for a coin
/// lenders disagree about (picked by hand). A coin that isn't there makes the send fail; it costs nothing.
fn backing_word(node: &Node, p: &ChainParams, spent: &[OutPoint]) -> Option<Value> {
    use crate::shares::{caution, Trust};
    let has = |b: Backing| spent.iter().any(|op| backing(node, p, op) == Some(b));
    if has(Backing::Disputed) {
        return Some(caution(Trust::Red, "The arcades this chain is borrowed from disagree about a coin this spends. If it isn't there, the send isn't taken and nothing is lost."));
    }
    has(Backing::OneWord).then(|| caution(Trust::Yellow, "Only one arcade vouches for an old coin this spends. If it isn't there, the send isn't taken and nothing is lost."))
}

/// [`spendable`] without the coins lenders disagree about (but for those to `keep`), and how many were left out.
fn undisputed(node: &Node, p: &ChainParams, script: &[u8], keep: impl Fn(&OutPoint) -> bool) -> (Vec<Utxo>, usize) {
    let mut coins = spendable(node, p, script);
    let all = coins.len();
    coins.retain(|u| keep(&u.outpoint) || !disputed(node, p, &u.outpoint));
    let left_out = all - coins.len();
    (coins, left_out)
}

fn backing_of(row: &Value) -> Backing {
    match row["w"].as_str() {
        Some("split") => Backing::Disputed,
        None if row["src"] == "scan" => Backing::OneWord,
        _ => Backing::Settled,
    }
}

/// Whether a transaction waits in the borrowed pool here.
pub fn pooled(p: &ChainParams, txid: &Hash256) -> bool {
    ST.pool.lock().unwrap().get(p.key).is_some_and(|m| m.contains_key(txid))
}

/// Whether a block has this transaction, as the coins read for this wallet show it: one of its
/// outputs is a coin row, or a coin it spends is marked spent by it.
pub fn mined(node: &Node, p: &ChainParams, tx: &Tx) -> bool {
    let id = tx.txid.to_hex();
    (0..tx.outputs.len()).any(|v| coin(node, p, &OutPoint { txid: tx.txid, vout: v as u32 }).is_some())
        || tx.inputs.iter().any(|i| coin(node, p, &i.prevout).is_some_and(|c| c["sp"].as_str() == Some(id.as_str())))
}

/// A transaction sent from here that a lender already holds: waiting here again (after a restart). Seen when first
/// put back, so a day later it goes (as any the blocks never take).
pub fn keep_waiting(p: &ChainParams, tx: &Tx) {
    if known_mined(p, &tx.txid) {
        return;
    }
    ST.pool.lock().unwrap().entry(p.key.to_string()).or_default().entry(tx.txid).or_insert_with(|| (tx.raw.clone(), arcade_app::now()));
    not_only_pushed(p, &tx.txid);
}

/// Whether lenders answered a send that the transaction is in a block already (Core: "transaction already in block
/// chain", newer ones "transaction outputs already in utxo set"). Not "already known" or "already in mempool": that
/// one still waits.
pub fn says_mined(answers: &Value) -> bool {
    let a = answers.to_string().to_ascii_lowercase();
    a.contains("already in block chain") || a.contains("already in the block chain") || a.contains("already in utxo set")
}

/// Whether a block has it, checked the way `depth` checks (the block a lender names, against our headers), asked at
/// most once each ASK_MINED_EVERY per transaction. (A borrowed chain's coin rows are this wallet's only, so `mined`
/// can't see a block take a transaction for another wallet, such as a browser's sent through here, or one whose
/// outputs were all spent since: put back after a restart, it waited for ever, and tx.coins listed its spent change
/// as unconfirmed. 22 Dec 2026, 52 DOGE.)
pub fn checked_mined(node: &Node, p: &ChainParams, txid: &Hash256) -> bool {
    if known_mined(p, txid) {
        return true;
    }
    {
        let now = arcade_app::now();
        let mut asked = ASKED_MINED.lock().unwrap();
        if asked.len() >= 10_000 {
            asked.clear();
        }
        let k = (p.key.to_string(), *txid);
        if asked.get(&k).is_some_and(|t| now.saturating_sub(*t) < ASK_MINED_EVERY) {
            return false;
        }
        asked.insert(k, now);
    }
    // (One lender's word is enough for an old block here: all that hangs on it is that the transaction waits no longer.)
    if mined_at(node, p, txid).is_some() {
        note_mined(p, txid);
        return true;
    }
    false
}

/// How long a transaction waits in the pool here before a lender is asked whether a block has it.
pub const WAITED_BEFORE_ASKING: u64 = 600;
/// A transaction's block is asked for at most this often.
const ASK_MINED_EVERY: u64 = 600;
/// (chain key, txid) -> when a lender was last asked for its block (`checked_mined`).
static ASKED_MINED: LazyLock<Mutex<HashMap<(String, Hash256), u64>>> = LazyLock::new(Default::default);

/// How long a transaction has waited in the pool here (from when first seen).
pub fn pooled_for(p: &ChainParams, txid: &Hash256) -> Option<u64> {
    ST.pool.lock().unwrap().get(p.key).and_then(|m| m.get(txid)).map(|v| arcade_app::now().saturating_sub(v.1))
}

/// Mined (`checked_mined`): out of the pool here, and never waiting again this run.
pub fn note_mined(p: &ChainParams, txid: &Hash256) {
    if let Some(m) = ST.pool.lock().unwrap().get_mut(p.key) {
        m.remove(txid);
    }
    let mut s = SAID_MINED.lock().unwrap();
    let set = s.entry(p.key.to_string()).or_default();
    if set.len() >= 10_000 {
        set.clear();
    }
    set.insert(*txid);
}

/// Whether a lender said this transaction is in a block (`note_mined`).
pub fn known_mined(p: &ChainParams, txid: &Hash256) -> bool {
    SAID_MINED.lock().unwrap().get(p.key).is_some_and(|s| s.contains(txid))
}

/// chain key -> transactions lenders said are in a block (this run).
static SAID_MINED: Mutex<BTreeMap<String, HashSet<Hash256>>> = Mutex::new(BTreeMap::new());

/// The transactions waiting on a borrowed chain (sent from here, held until a lender's block has them).
pub fn pool_txs(p: &ChainParams) -> Vec<Tx> {
    let pool: Vec<Vec<u8>> = ST.pool.lock().unwrap().get(p.key).map(|m| m.values().map(|v| v.0.clone()).collect()).unwrap_or_default();
    pool.iter().filter_map(|raw| Tx::parse_with(raw, &p.format).ok()).collect()
}

/// The block height of every coin followed on a borrowed chain that a block holds (crate::msigsvc shows it).
pub fn coin_block_heights(node: &Node, key: &str) -> HashMap<OutPoint, u32> {
    coin_rows(node, key).into_iter().filter_map(|(op, c)| Some((op, c["h"].as_u64().filter(|&h| h > 0)? as u32))).collect()
}

/// Every coin row of a chain: (outpoint, row).
fn coin_rows(node: &Node, key: &str) -> Vec<(OutPoint, Value)> {
    let pre = k(key, "c/");
    node.app
        .store
        .read(|r| r.scan_prefix(arcade_app::META, &pre))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(kk, v)| {
            let b = &kk[pre.len()..];
            if b.len() != 36 {
                return None;
            }
            let op = OutPoint { txid: Hash256(b[..32].try_into().unwrap()), vout: u32::from_be_bytes(b[32..].try_into().unwrap()) };
            Some((op, serde_json::from_slice(&v).ok()?))
        })
        .collect()
}

/// Delete everything kept for a borrowed chain.
fn clear(node: &Node, key: &str) {
    let pre = format!("borrow/{key}/").into_bytes();
    loop {
        let rows = node.app.store.read(|r| r.scan_prefix_limit(arcade_app::META, &pre, 5000)).unwrap_or_default();
        if rows.is_empty() {
            break;
        }
        let _ = node.app.store.write(|w| {
            for (kk, _) in &rows {
                w.del(arcade_app::META, kk)?;
            }
            Ok(())
        });
    }
    ST.pool.lock().unwrap().remove(key);
    ST.tips.lock().unwrap().remove(key);
    if crate::arcsvc::defines(key) {
        crate::arcborrow::clear();
    }
}

/// How a block joins the borrowed chain (`connect`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Add {
    /// On top of our tip: the reference difficulty eases at most a little.
    Next,
    /// A new floor: the reference starts at its bits.
    Floor,
}

/// Store one checked block on top of our tip: its header, and the wallet's coins it adds and
/// spends; all in one commit.
fn connect(node: &Node, p: &ChainParams, height: u32, b: &Block, watch: &HashSet<Vec<u8>>, add: Add) -> Result<(), String> {
    let key = p.key;
    let mut undo: Vec<Value> = Vec::new();
    // The wallet's coins this block adds, then the spends, against the store and those: a transaction that spends a
    // coin made in the same block marks it spent (the ARCADE chain orders a block's transactions by its seed, so a
    // spender may even come before the coin's own transaction). Before, such a coin stayed unspent here and a later
    // send picked it again ("an input names a coin that doesn't exist or is spent").
    let mut rows: Vec<(OutPoint, Value)> = Vec::new();
    for tx in &b.txs {
        for (vout, o) in tx.outputs.iter().enumerate() {
            if watch.contains(&o.script_pubkey) {
                let op = OutPoint { txid: tx.txid, vout: vout as u32 };
                if coin(node, p, &op).is_some() {
                    continue;
                }
                // As the wallet names it (SegWit outputs too: dgb1...).
                let a = arcade_ledger::address::wallet_address_of(&o.script_pubkey, p);
                let row = json!({"v": o.value, "s": hex::encode(&o.script_pubkey), "a": a, "h": height, "cb": tx.is_coinbase(), "sp": null, "sh": null, "src": "block"});
                undo.push(json!({"add": [tx.txid.to_hex(), vout]}));
                rows.push((op, row));
            }
        }
    }
    for tx in &b.txs {
        if tx.is_coinbase() {
            continue;
        }
        for (vin, i) in tx.inputs.iter().enumerate() {
            let spend = |c: &mut Value| {
                c["sp"] = json!(tx.txid.to_hex());
                c["sh"] = json!(height);
                c["vin"] = json!(vin);
            };
            if let Some((_, c)) = rows.iter_mut().find(|(op, _)| *op == i.prevout) {
                // Made and spent in this block: the "add" undo takes it away whole on a reorg.
                if c["sp"].is_null() {
                    spend(c);
                }
            } else if let Some(mut c) = coin(node, p, &i.prevout) {
                if c["sp"].is_null() {
                    spend(&mut c);
                    undo.push(json!({"spend": [i.prevout.txid.to_hex(), i.prevout.vout]}));
                    rows.push((i.prevout, c));
                }
            }
        }
    }
    let puts: Vec<(Vec<u8>, Vec<u8>)> = rows.into_iter().map(|(op, c)| (k_c(key, &op), c.to_string().into_bytes())).collect();
    let mut hv = b.id.0.to_vec();
    hv.extend_from_slice(&b.header.encode());
    let mut st = state(node, key).unwrap_or(json!({}));
    let ref_bits = match add {
        Add::Floor => {
            st = json!({"floor": height, "floor_hash": b.id.to_hex(), "started": arcade_app::now()});
            b.header.bits
        }
        Add::Next => st["ref_bits"].as_u64().map(|x| next_ref(x as u32, b.header.bits)).unwrap_or(b.header.bits),
    };
    st["ref_bits"] = json!(ref_bits);
    st["tip"] = json!(height);
    st["tip_hash"] = json!(b.id.to_hex());
    st["tip_time"] = json!(b.header.time);
    st["at"] = json!(arcade_app::now());
    node.app
        .store
        .write(|w| {
            w.put(arcade_app::META, &k_h(key, height), &hv)?;
            w.put(arcade_app::META, &k_u(key, height), json!(undo).to_string().as_bytes())?;
            // Undo rows are only needed for a reorg's depth.
            if height > MAX_REORG + 10 {
                w.del(arcade_app::META, &k_u(key, height - MAX_REORG - 10))?;
            }
            for (kk, v) in &puts {
                w.put(arcade_app::META, kk, v)?;
            }
            w.put(arcade_app::META, &k(key, "st"), st.to_string().as_bytes())?;
            Ok(())
        })
        .map_err(e)?;
    // Confirmed: no longer waiting.
    if let Some(m) = ST.pool.lock().unwrap().get_mut(key) {
        for tx in &b.txs {
            m.remove(&tx.txid);
        }
    }
    Ok(())
}

/// Take our tip block back (a reorg): its coins go, the coins it spent are unspent again.
fn disconnect(node: &Node, p: &ChainParams) -> Result<bool, String> {
    let key = p.key;
    let Some(st) = state(node, key) else { return Ok(false) };
    let (tip, floor) = (st["tip"].as_u64().unwrap_or(0) as u32, st["floor"].as_u64().unwrap_or(0) as u32);
    if tip <= floor {
        return Ok(false);
    }
    let undo = get_json(node, &k_u(key, tip)).ok_or("no undo data")?;
    let (ph, phdr) = stored_header(node, p, tip - 1).ok_or("no parent header")?;
    let mut st = st;
    st["tip"] = json!(tip - 1);
    st["tip_hash"] = json!(ph.to_hex());
    st["tip_time"] = json!(phdr.time);
    node.app
        .store
        .write(|w| {
            for u in undo.as_array().into_iter().flatten() {
                let (Some(t), Some(v)) = (u.get("add").or(u.get("spend")).and_then(|x| x[0].as_str()), u.get("add").or(u.get("spend")).and_then(|x| x[1].as_u64())) else { continue };
                let Ok(txid) = Hash256::from_hex(t) else { continue };
                let ck = k_c(key, &OutPoint { txid, vout: v as u32 });
                if u.get("add").is_some() {
                    w.del(arcade_app::META, &ck)?;
                } else if let Some(mut c) = w.get(arcade_app::META, &ck)?.and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
                    c["sp"] = Value::Null;
                    c["sh"] = Value::Null;
                    w.put(arcade_app::META, &ck, c.to_string().as_bytes())?;
                }
            }
            w.del(arcade_app::META, &k_h(key, tip))?;
            w.del(arcade_app::META, &k_u(key, tip))?;
            w.put(arcade_app::META, &k(key, "st"), st.to_string().as_bytes())?;
            Ok(())
        })
        .map_err(e)?;
    Ok(true)
}

// ---------------- following a borrowed chain ----------------

/// An installed chain ready to take over from its borrowed copy: caught up to within 10 blocks
/// of the best height known ([`ready_top`]), and its address rows built.
pub fn installed_ready(node: &Node, p: &ChainParams) -> bool {
    let run = node.extra.lock().unwrap().get(p.key).cloned();
    let Some(run) = run else { return false };
    let c = p.chain_no;
    let tip = node.chain.tip(c).ok().flatten().map(|t| t.height).unwrap_or(0);
    let best = node.chain.best_header(c).ok().flatten().and_then(|h| node.chain.header(c, &h).ok().flatten()).map(|r| r.height).unwrap_or(0);
    let told = run.peer_tip.load(Ordering::Relaxed);
    let lent = node.offers_for(p.key).iter().map(|o| o.3 as u32).max().unwrap_or(0);
    let top = ready_top(best, told, lent, node.headers_old(c, OWN_COPY_DAYS));
    let addresses_ready = !node.chain.addresses_on(c).unwrap_or(true) || !node.chain.addresses_pending(c).unwrap_or(true);
    tip > 0 && tip + 10 >= top && addresses_ready
}

/// Days old an installed chain's best header may be with its own copy still standing whatever others say of the
/// chain's height: an arcade that was off for a week, or a test chain that rested, catches up by headers it checks. A
/// first install's headers are years old, and its chain is borrowed meanwhile.
const OWN_COPY_DAYS: u64 = 14;

/// The height an installed chain must be near to count as caught up: its best header (checked by
/// proof of work); what P2P peers say in their version message and what arcades offer only while that
/// header is more than [`OWN_COPY_DAYS`] old, or missing. A word costs nothing and `peer_tip` keeps the highest one
/// until a restart: one peer claiming a height 6,000 blocks past the real tip (seen on Bitcoin 2026-11-23)
/// kept the chain "installing" for good, and one arcade's offer would have the chain borrowed, its own
/// checked copy set aside for a lender's.
fn ready_top(best: u32, told: u32, lent: u32, old: bool) -> u32 {
    arcade_chaindb::sync::top_of(best, told.max(lent), old)
}

/// How far the home chain is behind the best height known ([`ready_top`]: headers; arcades on the
/// mesh and lenders while those are old), and whether its address rows are built.
pub(crate) fn home_lag(node: &Node) -> (u32, bool) {
    let p = node.params;
    let c = p.chain_no;
    let tip = node.chain.tip(c).ok().flatten().map(|t| t.height).unwrap_or(0);
    let best = node.chain.best_header(c).ok().flatten().and_then(|h| node.chain.header(c, &h).ok().flatten()).map(|r| r.height).unwrap_or(0);
    let mesh = node.mesh_tips.lock().unwrap().values().map(|t| t.height as u32).max().unwrap_or(0);
    let bk = node.bk_peers.lock().unwrap().values().map(|h| *h as u32).max().unwrap_or(0);
    let lent = node.offers_for(p.key).iter().map(|o| o.3 as u32).max().unwrap_or(0);
    let top = ready_top(best, mesh.max(bk), lent, node.headers_old(c, OWN_COPY_DAYS));
    let addresses_ready = !node.chain.addresses_on(c).unwrap_or(true) || !node.chain.addresses_pending(c).unwrap_or(true);
    (top.saturating_sub(tip), addresses_ready)
}

/// How far an installed ARCADE chain's own copy is behind its lenders before a borrowed copy stands in for it. Not at
/// every new block: a borrowed copy follows the headers from block 0, so a copy a block or two behind for a moment
/// gets its blocks itself.
/// 3 blocks (about 10 minutes of ARCADE blocks; 30 was about 1.7 hours of stale balances, ledger and tx status):
/// the same line [`crate::arcsvc`] counts a copy behind by its peers' told heights. Borrowing then stays on until
/// the own copy has caught up, so a block or two of lag doesn't flap it.
const ARC_START_BEHIND: u64 = 3;

/// Whether an installed ARCADE chain is borrowed: started once its own copy is [`ARC_START_BEHIND`] blocks behind,
/// kept on until the own copy has caught up with the borrowed one (`own`).
fn arc_borrows(own: bool, running: bool, behind: u64) -> bool {
    !own && (running || behind >= ARC_START_BEHIND)
}

/// Whether the home chain is borrowed: always while it isn't installed here; installed, while its own copy is far
/// behind (starts at 100+ blocks, stops within 10 once its address rows are built).
pub(crate) fn home_borrows(installed: bool, running: bool, lag: u32, addr_ready: bool) -> bool {
    if !installed {
        return true;
    }
    if running { !(lag <= 10 && addr_ready) } else { lag > 100 }
}

/// Start, keep and stop borrowing per chain (called every 20 s and on every switch).
/// Any chain is borrowed while it is being synced or taken in from copies, the home chain
/// included (Martin: balances, the test coin and the @handle claim work at once on a fresh
/// install); its own copy takes over once it has caught up.
pub fn manage(node: &Node) {
    let c = cfg(node);
    let installed: BTreeSet<String> = node.extra.lock().unwrap().keys().cloned().collect();
    for p in crate::chains::all() {
        let home = p.chain_no == node.params.chain_no;
        let running = ST.runs.lock().unwrap().get(p.key).cloned();
        // The ARCADE chain installed here: its own copy takes over once it has caught up
        // and its store holds what the borrowed copy does. Left behind by newer rules (crate::arcbehind), a borrowed copy
        // couldn't read the network's blocks either: its own stays the one shown, counting nothing.
        let own = crate::arcsvc::left_behind().is_some()
            || crate::arcsvc::lends().is_some_and(|l| l.chain_no == p.chain_no)
                && node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height as u64 + 3).unwrap_or(0) >= state(node, p.key).and_then(|s| s["tip"].as_u64()).unwrap_or(0);
        let on = if crate::arcsvc::runs(p) {
            // Installed, still catching up: borrowed meanwhile once it is ARC_START_BEHIND blocks behind its lenders
            // (Martin 2026-11-18: an arcade syncing ARCADE spends and claims at once), until its own copy catches up.
            let top = lender_tips(node, p).values().max().copied().unwrap_or(0);
            let behind = top.saturating_sub(crate::arcsvc::height().unwrap_or(0));
            chain_on(&c, p.key) && arc_borrows(own, running.is_some(), behind)
        } else if home {
            // Home: not installed here (crate::homeinst), always borrowed. Installed: start when 100+ blocks behind,
            // stop once within 10 with addresses built.
            let (lag, addr_ready) = home_lag(node);
            chain_on(&c, p.key) && home_borrows(crate::homeinst::installed(), running.is_some(), lag, addr_ready)
        } else {
            chain_on(&c, p.key) && !(installed.contains(p.key) && installed_ready(node, p))
        };
        match (on, running) {
            (true, None) => {
                // Only once an arcade lends it (or we borrowed it before).
                if state(node, p.key).is_none() && lenders(node, p).is_empty() {
                    continue;
                }
                let run = Arc::new(Run::default());
                *run.state.lock().unwrap() = "Borrowed · starting".into();
                ST.runs.lock().unwrap().insert(p.key.to_string(), run.clone());
                let n = node.self_arc();
                std::thread::Builder::new().name(format!("borrow {}", p.key)).spawn(move || follow(n, p, run)).unwrap();
                let _ = node.app.event("borrow", &format!("borrowing {} from the arcade mesh", p.name));
            }
            (false, Some(run)) => {
                run.stop.store(true, Ordering::Relaxed);
                ST.runs.lock().unwrap().remove(p.key);
                let why = if own || installed.contains(p.key) || home { "its own copy has caught up" } else { "switched off" };
                let _ = node.app.event("borrow", &format!("stopped borrowing {} ({why}); its borrowed data is removed", p.name));
                let n = node.self_arc();
                let key = p.key;
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(2));
                    clear(&n, key);
                });
            }
            (false, None) if !home && state(node, p.key).is_some() => clear(node, p.key),
            _ => {}
        }
    }
}

/// The borrowing thread: started at boot, it keeps borrowed chains in step.
pub fn start(node: Arc<Node>) {
    let _ = NODE.set(Arc::downgrade(&node));
    // Lenders close a link that is silent for 45 s (the original's DEAD_AFTER): answer their
    // pings every few seconds, whatever the chains' loops are busy with.
    std::thread::Builder::new()
        .name("borrow pings".into())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_secs(5));
            drain();
        })
        .unwrap();
    std::thread::Builder::new()
        .name("borrow".into())
        .spawn(move || {
            // Give the mesh a moment to deliver offers.
            std::thread::sleep(Duration::from_secs(20));
            loop {
                manage(&node);
                std::thread::sleep(Duration::from_secs(20));
            }
        })
        .unwrap();
}

/// Tests: a transaction a lender pushes for a chain whose watched script is `script`.
#[cfg(test)]
pub(crate) fn push_for_test(p: &ChainParams, script: &[u8], raw: &[u8]) {
    ST.watch.lock().unwrap().entry(p.key.to_string()).or_default().insert(script.to_vec());
    let mut f = Frame::new(json!({"t": "cr", "op": "tx", "net": p.net}));
    f.blob = raw.to_vec();
    on_push("test", &f);
}

/// Tests: a confirmed coin of `script`, as a block read here leaves it.
#[cfg(test)]
pub(crate) fn put_coin_for_test(node: &Node, p: &ChainParams, op: &OutPoint, value: u64, script: &[u8]) {
    let row = json!({"v": value, "s": hex::encode(script), "a": "", "h": 1, "cb": false, "sp": null});
    node.app.store.write(|w| w.put(arcade_app::META, &k_c(p.key, op), row.to_string().as_bytes())).unwrap();
}

/// Tests: a coin of [`put_coin_for_test`] spent in a block by `by`.
#[cfg(test)]
pub(crate) fn spend_coin_for_test(node: &Node, p: &ChainParams, op: &OutPoint, by: &Hash256) {
    let mut row = coin(node, p, op).unwrap();
    row["sp"] = json!(by.to_hex());
    node.app.store.write(|w| w.put(arcade_app::META, &k_c(p.key, op), row.to_string().as_bytes())).unwrap();
}

#[cfg(test)]
pub(crate) fn forget_waiting_for_test(p: &ChainParams, txid: &Hash256) {
    if let Some(m) = ST.pool.lock().unwrap().get_mut(p.key) {
        m.remove(txid);
    }
}

/// Tests: a coin of this wallet's as kept here (its row).
#[cfg(test)]
pub(crate) fn put_row_for_test(node: &Node, key: &str, op: &OutPoint, row: &Value) {
    node.app.store.write(|w| w.put(arcade_app::META, &k_c(key, op), row.to_string().as_bytes())).unwrap();
}

#[cfg(test)]
pub(crate) fn mark_for_test(key: &str, borrowed: bool) {
    if borrowed {
        ST.runs.lock().unwrap().insert(key.to_string(), Arc::new(Run::default()));
    } else {
        ST.runs.lock().unwrap().remove(key);
    }
}

pub fn is_borrowed(key: &str) -> bool {
    ST.runs.lock().unwrap().contains_key(key)
}

/// The chains borrowed here now (their keys).
pub fn borrowed_keys() -> Vec<String> {
    ST.runs.lock().unwrap().keys().cloned().collect()
}

/// What a coin scan was made for: the scripts watched, in order.
fn watched_digest(w: &[Watched]) -> String {
    hex::encode(arcade_chain::hash::sha256d(&w.iter().flat_map(|x| x.script.clone()).collect::<Vec<u8>>()).0)
}

/// Whether the state's coin scan covers the scripts watched now (`digest`) at its floor now.
fn scan_covers(st: &Value, digest: &str) -> bool {
    st["scan"]["set"] == json!(digest) && st["scan"]["floor"] == st["floor"]
}

fn follow(node: Arc<Node>, p: &'static ChainParams, run: Arc<Run>) {
    let set = |s: String| *run.state.lock().unwrap() = s;
    // Chains start together: spread their first coin scans out a little.
    let mut next_scan = arcade_app::now() + (p.chain_no as u64 % 8) * 10;
    let mut next_ahead = 0;
    while !run.stop.load(Ordering::Relaxed) {
        let w = watched(&node, p);
        let mut scripts: HashSet<Vec<u8>> = w.iter().map(|x| x.script.clone()).collect();
        // Multisig vaults' addresses are followed too (crate::msigsvc), apart from the wallet's own balance.
        scripts.extend(crate::msigsvc::scripts_on(&node, p));
        ST.watch.lock().unwrap().insert(p.key.to_string(), scripts.clone());
        drain();
        if lenders(&node, p).is_empty() {
            refresh_trust(&node, p);
            set(format!("Borrowed · waiting for an arcade that lends {}", p.name));
            std::thread::sleep(Duration::from_secs(20));
            continue;
        }
        let mut more = false;
        match step(&node, p, &scripts, &run) {
            Ok(m) => more = m,
            Err(x) => {
                set(format!("Borrowed · lender trouble: {x}"));
                std::thread::sleep(Duration::from_secs(10));
            }
        }
        refresh_trust(&node, p);
        // Behind the checked headers (the ARCADE chain): the wallet's coins above the tip from a lender meanwhile.
        if crate::arcborrow::is(p) && arcade_app::now() >= next_ahead {
            if behind_by(&node, p).is_some() {
                next_ahead = arcade_app::now() + AHEAD_AGAIN;
                match scan_ahead(&node, p, &w) {
                    Ok(n) if !n.is_empty() => *run.scan.lock().unwrap() = n,
                    Ok(_) => {}
                    Err(x) => *run.scan.lock().unwrap() = format!("coins above the followed tip: {x}"),
                }
            } else {
                ST.ahead.lock().unwrap().remove(p.key);
            }
        }
        // Coins older than the floor: the lender's coin scan, once per watched set and floor.
        let digest = watched_digest(&w);
        if !more && arcade_app::now() >= next_scan {
            if let Some(st) = state(&node, p.key) {
                if !scan_covers(&st, &digest) {
                    let note = match coinscan(&node, p, &w) {
                        Ok(Scan::Done(n)) => {
                            let mut st = state(&node, p.key).unwrap_or(st);
                            st["scan"] = json!({"set": digest, "floor": st["floor"], "at": arcade_app::now(), "found": n});
                            let _ = node.app.store.write(|wr| wr.put(arcade_app::META, &k(p.key, "st"), st.to_string().as_bytes()));
                            format!("coin scan: done, {n} older coin{} found and checked", if n == 1 { "" } else { "s" })
                        }
                        Ok(Scan::Wait(secs, why)) => {
                            next_scan = arcade_app::now() + secs;
                            format!("coin scan: {why}; asking again in {} min", secs.div_ceil(60))
                        }
                        Err(x) => {
                            next_scan = arcade_app::now() + SCAN_RETRY;
                            format!("coin scan: {x}")
                        }
                    };
                    *run.scan.lock().unwrap() = note;
                }
            }
        }
        run.scan_done.store(state(&node, p.key).is_some_and(|st| scan_covers(&st, &digest)), Ordering::Relaxed);
        // Forget unconfirmed transactions nobody confirmed for a day.
        if let Some(m) = ST.pool.lock().unwrap().get_mut(p.key) {
            let cut = arcade_app::now().saturating_sub(86_400);
            m.retain(|_, v| v.1 >= cut);
        }
        if !more {
            for _ in 0..10 {
                if run.stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

/// A lender other than `but` that has a block above `tip`, by its own answer now, and how far it is.
fn ahead_of(node: &Node, p: &ChainParams, but: &str, tip: u32) -> Option<(String, u32)> {
    let told = lender_tips(node, p);
    let higher = |a: &String| a != but && told.get(a).is_some_and(|t| *t > tip as u64);
    lenders(node, p).into_iter().filter(higher).take(AGREE_ASK).find_map(|a| {
        let said = call(node, &a, p, json!([["getblockcount", []]])).ok()?;
        let their = u32::try_from(r(said.first()?).ok()?.as_u64()?).ok()?;
        note_tip(p.key, &a, their as u64);
        (their > tip).then_some((a, their))
    })
}

/// One round: their tip, then up to a few new blocks. Ok(true) when there is more to do now.
fn step(node: &Node, p: &'static ChainParams, watch: &HashSet<Vec<u8>>, run: &Run) -> Result<bool, String> {
    let mut asked = None;
    let did = step_with(node, p, watch, run, &mut asked);
    // On a chain with a new difficulty rule the next round asks another one: of the refused the one just asked goes
    // last, and one asked for its higher tip that then gives nothing goes behind the others with one.
    if let (Err(why), Some((addr, instead)), true) = (&did, &asked, p.asert.is_some()) {
        if refused(p.key, addr) {
            refuse(p, addr);
        } else if *instead {
            fail(addr, why);
        }
    }
    did
}

/// [`step`]; `asked`: the lender the round asked, and whether in place of the first one, which had nothing above our tip.
fn step_with(node: &Node, p: &'static ChainParams, watch: &HashSet<Vec<u8>>, run: &Run, asked: &mut Option<(String, bool)>) -> Result<bool, String> {
    let key = p.key;
    let set = |s: String| *run.state.lock().unwrap() = s;
    // Ask every lender's tip now and then (for the mismatch note); the best one each round.
    let (addr, a) = call_any(node, p, json!([["getblockcount", []]]))?;
    let their = r(&a[0])?.as_u64().ok_or("bad block count")? as u32;
    note_tip(key, &addr, their as u64);
    let st = state(node, key);
    let tip = st.as_ref().and_then(|s| s["tip"].as_u64()).map(|x| x as u32);
    // A chain with a new difficulty rule: a lender whose node never took it stops below the rule's first block. Another
    // one that says it is higher is asked then; its blocks are checked as any.
    let higher = tip.filter(|t| p.asert.is_some() && their <= *t).and_then(|t| ahead_of(node, p, &addr, t));
    let instead = higher.is_some();
    let (addr, their) = higher.unwrap_or((addr, their));
    *asked = Some((addr.clone(), instead));
    // The ARCADE chain: its headers first, checked by its own rules. From here on `their` is
    // the height of the branch those headers give, whatever the lender says.
    let arc = crate::arcborrow::is(p);
    let their = if arc {
        if tip.is_none() {
            // With the height reached: the status was polled between rounds and never showed how far it had got
            // (Kiko 2026-11-29: the Pi 3's jump to the release checkpoint wasn't visible).
            set(match crate::arcborrow::header_height().filter(|h| *h > 0) {
                Some(h) => format!("Borrowed · checking the chain's headers: block {h} of {their}"),
                None => "Borrowed · checking the chain's headers".into(),
            });
        }
        let (top, more) = crate::arcborrow::sync(node, p, their as u64, &|calls| call(node, &addr, p, calls)).inspect_err(|x| fail(&addr, x))?;
        if more {
            set(format!("Borrowed · headers checked to block {top}"));
            return Ok(true);
        }
        top as u32
    } else {
        their
    };
    // Start again at a block: its header and the wallet's coins from there on; `pk`, how the
    // lenders named it, goes into the chain's level.
    let floor_at = |why: &str, height: u32, hash: Hash256, pk: Option<(Pick, u64)>| -> Result<bool, String> {
        set(format!("Borrowed · starting at block {height} ({why})"));
        // The lender asked for it goes to the back when it can't give it: else the same one is asked every round.
        let first = lenders(node, p).into_iter().next();
        let blame = |x: &String| {
            if let Some(a) = first.as_ref().filter(|a| !arc && !refused(key, a)) {
                fail(a, x);
            }
        };
        let (b, h, from) = fetch_from(node, p, &hash, true).inspect_err(blame)?;
        if h != height {
            return Err("the lender's block heights disagree".into());
        }
        branch_keeps_asert(node, p, &from, &b.header, h)?;
        // How hard the chain was where it was followed until now.
        let was = state(node, key).and_then(|s| s["ref_bits"].as_u64()).map(|x| x as u32);
        clear_chain_rows(node, key);
        connect(node, p, h, &b, watch, Add::Floor)?;
        if let Some((pk, at)) = pk {
            let mut rec = trust_rec(node, key);
            rec["cheap_from"] = Value::Null;
            rec["ok_run"] = json!(0);
            trust_compared(&mut rec, &pk, Some(pk.hash), p.name, at);
            // One host's word for a start far easier than the chain was: red until it is as hard again, or hosts agree.
            if let Some(was) = was.filter(|w| pk.hosts < AGREE && too_cheap(p, b.header.bits, *w)) {
                trust_block(&mut rec, h, true);
                if let Some(mut s) = state(node, key) {
                    s["ref_bits"] = json!(was);
                    node.app.store.write(|w| w.put(arcade_app::META, &k(key, "st"), s.to_string().as_bytes())).map_err(e)?;
                }
            }
            put_trust(node, key, &rec);
        }
        let _ = node.app.event("borrow", &format!("{}: borrowing from block {h} on (older coins come from the lender's coin scan)", p.name));
        Ok(true)
    };
    // A new floor now (first start). On the ARCADE chain where its checked headers are; elsewhere
    // the block most lender hosts name (one host's word when it is the only one: the chain shows
    // yellow; hosts naming different blocks: red). Lenders are asked at most every AGREE_AGAIN.
    let start_floor = |why: &str| -> Result<bool, String> {
        if arc {
            return floor_at(why, their, hash_at(node, p, None, their)?, None);
        }
        let ag = agree_now(node, p)?;
        let pk = ag.pick(None).ok_or_else(|| format!("no lender of {} named its block {}", p.name, ag.height))?;
        note_named(key, &ag, pk.hash);
        floor_at(why, pk.height, pk.hash, Some((pk, ag.at)))
    };
    let Some(tip) = tip else { return start_floor("first start") };
    // Blocks followed by a release that didn't know the chain's new difficulty rule yet: checked once.
    if p.asert.is_some() && !run.asert_checked.load(Ordering::Relaxed) {
        if let Some(h) = breaks_asert(node, p, tip) {
            // Taken back as in a reorg, the anchor kept; a new floor only where that doesn't reach.
            while tip_of(node, key) >= h && disconnect(node, p) == Ok(true) {}
            if tip_of(node, key) < h {
                let _ = node.app.event("borrow", &format!("{}: blocks from {h} on break the chain's difficulty rule: taken back", p.name));
                return Ok(true);
            }
            return start_floor(&format!("block {h} followed until now breaks the chain's difficulty rule"));
        }
        run.asert_checked.store(true, Ordering::Relaxed);
    }
    // With lenders on several hosts, or far behind: the block lender hosts name a few blocks under
    // their tips (asked at most every AGREE_AGAIN, the last answer in between). Where we have that
    // block, it goes into the chain's level only: a different one shows red, and the chain keeps
    // following its own blocks. Far behind it, borrowing starts again there; one lender claiming a
    // tip the others don't have moves nothing (it reads on from our tip).
    let looked = if !arc && (one_per_host(node, p).len() >= 2 || their.saturating_sub(tip) > MAX_GAP) { agree_now(node, p).ok() } else { None };
    let mut compared = false;
    if let Some(ag) = looked {
        let ours = stored_header(node, p, ag.height).map(|x| x.0);
        if let Some(pk) = ag.pick(ours) {
            compared = true;
            note_named(key, &ag, pk.hash);
            if ours.is_some() {
                let mut rec = trust_rec(node, key);
                let before = rec.clone();
                if trust_compared(&mut rec, &pk, ours, p.name, ag.at) {
                    // Lenders agree above a far easier block: the reference starts again here.
                    if let (Some(mut s), Some((_, hdr))) = (state(node, key), stored_header(node, p, tip)) {
                        s["ref_bits"] = json!(hdr.bits);
                        node.app.store.write(|w| w.put(arcade_app::META, &k(key, "st"), s.to_string().as_bytes())).map_err(e)?;
                    }
                }
                if rec != before {
                    put_trust(node, key, &rec);
                }
            } else if pk.height > tip + MAX_GAP && pk.hosts * 2 > ag.asked && pk.hosts > pk.others {
                // (Named by fewer: it reads on from our tip.)
                return floor_at(&format!("{} blocks behind", pk.height - tip), pk.height, pk.hash, Some((pk, ag.at)));
            }
        }
    }
    if arc {
        // The headers moved to another branch: the blocks kept that aren't on it go.
        let (mut at, mut undone) = (tip, 0);
        while stored_header(node, p, at).map(|x| x.0) != crate::arcborrow::id_at(node, p, at as u64) {
            if undone >= MAX_REORG || !disconnect(node, p)? {
                return start_floor("the chain changed branch below where borrowing started");
            }
            undone += 1;
            at -= 1;
        }
        if undone > 0 {
            let _ = node.app.event("borrow", &format!("{}: change of branch, {undone} block{} taken back", p.name, if undone == 1 { "" } else { "s" }));
            return Ok(true);
        }
    }
    if their <= tip {
        set(format!("Borrowed · at block {tip}"));
        return Ok(false);
    }
    // Far behind with nothing to compare (the ARCADE chain, or lenders that named no block):
    // start again where lenders say the chain is.
    if their - tip > MAX_GAP && !compared {
        return start_floor(&format!("{} blocks behind", their - tip));
    }
    let n = (their - tip).min(match p.key { "btc" | "btctest" | "ltc" => 3, _ => 20 });
    let hashes: Vec<Hash256> = if arc {
        (tip + 1..=tip + n).map(|h| hash_at(node, p, None, h)).collect::<Result<_, _>>()?
    } else {
        let calls: Vec<Value> = (tip + 1..=tip + n).map(|h| json!(["getblockhash", [h]])).collect();
        let a = call(node, &addr, p, json!(calls))?;
        a.iter().map(|x| r(x).and_then(|v| Hash256::from_hex(v.as_str().unwrap_or("")).map_err(e))).collect::<Result<_, _>>()?
    };
    let calls: Vec<Value> = hashes.iter().map(|h| json!(["getblock", [h.to_hex(), 0]])).collect();
    let blocks = call(node, &addr, p, json!(calls))?;
    if p.asert.is_some() && blocks.len() != hashes.len() {
        return Err(format!("{addr}: short answer"));
    }
    // Borrowed from above the ASERT anchor: this lender's blocks are held to the anchor it has.
    let lent = match p.asert {
        Some(rule) if tip >= rule.anchor_height() && stored_anchor(node, p).is_none() => lent_anchor(node, p, &addr)?,
        _ => None,
    };
    let mut h = tip;
    for (hash, x) in hashes.iter().zip(blocks.iter()) {
        // A lender that lacks a block of the branch the headers give: try the others first.
        let raw = hex::decode(r(x).inspect_err(|why| if arc { fail(&addr, why) })?.as_str().ok_or("bad block")?).map_err(e)?;
        let (ph, phdr) = stored_header(node, p, h).ok_or("our tip header is missing")?;
        let b0 = parse_block(p, &raw)?;
        if b0.header.prev != ph {
            // Another branch: taken when its blocks, checked, hold more work than ours; then our blocks that aren't on
            // it go, and it is read from there.
            let Some(at) = fork_of(node, p, &addr, h)? else {
                branch_keeps_asert(node, p, &addr, &b0.header, h + 1)?;
                // Asked last from now on: else the same lender leads back here every round, and nothing new comes in.
                if !arc {
                    fail(&addr, "another branch that leaves ours below the floor, or far back");
                }
                return start_floor("a reorg below the floor, or a deep one");
            };
            if at == h {
                let why = format!("{addr} has our block {h}, but its next one isn't on top of it");
                fail(&addr, &why);
                return Err(why);
            }
            if !arc && !heavier(node, p, &addr, at, h, their)? {
                fail(&addr, "another branch, with no more work than ours");
                set(format!("Borrowed · at block {h}: {addr} is on a branch with less work"));
                return Ok(false);
            }
            let mut undone = 0;
            while tip_of(node, key) > at && disconnect(node, p)? {
                undone += 1;
            }
            if undone > 0 { let _ = node.app.event("borrow", &format!("{}: reorg, {undone} block{} taken back", p.name, if undone == 1 { "" } else { "s" })); }
            return Ok(true);
        }
        let b = if arc {
            crate::arcborrow::check(node, p, &raw, hash, h + 1).inspect_err(|why| fail(&addr, why))?
        } else {
            let b = check_block(p, &raw, hash, &phdr, h + 1, &stored_below(node, p, h + 1), stored_anchor(node, p).or(lent)).inspect_err(|_| refuse(p, &addr))?;
            // Far easier than the chain has been: taken (borrowing goes on), and the chain shows
            // red from this block until the reference recovers or lenders agree above it.
            let ref_bits = state(node, key).and_then(|s| s["ref_bits"].as_u64()).map(|x| x as u32).unwrap_or(phdr.bits);
            let mut rec = trust_rec(node, key);
            if trust_block(&mut rec, h + 1, too_cheap(p, b.header.bits, ref_bits)) {
                put_trust(node, key, &rec);
            }
            b
        };
        connect(node, p, h + 1, &b, watch, Add::Next)?;
        h += 1;
        // Tests: a slow follower, to stay behind its headers (tests/regtest/aborrowbehind.py).
        if let Some(ms) = std::env::var("ARCADE_BORROW_TEST_SLOW_BLOCK_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }
    set(format!("Borrowed · block {h} of {their}"));
    Ok(h < their)
}

/// The highest block, from `tip` down, that `lender` has as we do. None: not within MAX_REORG blocks, or under the floor.
fn fork_of(node: &Node, p: &ChainParams, lender: &str, tip: u32) -> Result<Option<u32>, String> {
    for at in (tip.saturating_sub(MAX_REORG)..=tip).rev() {
        let Some((ours, _)) = stored_header(node, p, at) else { return Ok(None) };
        if hash_at(node, p, Some(lender), at)? == ours {
            return Ok(Some(at));
        }
    }
    Ok(None)
}

/// Whether the branch `lender` has from `at` + 1 to `their` holds more checked work than ours from there to `tip`: its
/// blocks are read and checked, each on the one before, until it does.
fn heavier(node: &Node, p: &ChainParams, lender: &str, at: u32, tip: u32, their: u32) -> Result<bool, String> {
    let add = |a: U256, b: U256| a.checked_add(b).unwrap_or(U256::MAX);
    let ours = (at + 1..=tip).filter_map(|h| stored_header(node, p, h).map(|x| checked_work(p, &x.1, h))).fold(U256::ZERO, add);
    let mut below = stored_below(node, p, at + 1);
    // The branch's own ASERT anchor: ours where the branches part at it or above, else the branch's block.
    let anchor_at = p.asert.map(|r| r.anchor_height());
    let mut anchor = match stored_anchor(node, p) {
        _ if anchor_at.is_none_or(|a| at < a) => None,
        None => lent_anchor(node, p, lender)?,
        ours => ours,
    };
    let mut work = U256::ZERO;
    for h in at + 1..=their.min(at + MAX_REORG + MAX_GAP) {
        let id = hash_at(node, p, Some(lender), h)?;
        let a = call(node, lender, p, json!([["getblock", [id.to_hex(), 0]]]))?;
        let raw = hex::decode(r(a.first().ok_or("no answer")?)?.as_str().ok_or("bad block")?).map_err(e)?;
        let parent = *below.first().ok_or("the header where the branches part isn't kept")?;
        let b = check_block(p, &raw, &id, &parent, h, &below, anchor).inspect_err(|_| refuse(p, lender))?;
        if anchor_at == Some(h) {
            anchor = Some(Anchor { bits: b.header.bits, parent_time: parent.time });
        }
        work = add(work, checked_work(p, &b.header, h));
        if work > ours {
            return Ok(true);
        }
        below.insert(0, b.header);
        below.truncate(MEDIAN_TIME_SPAN);
    }
    Ok(false)
}

/// Headers, coins and undo rows (a new floor starts clean but keeps checked scan coins that
/// are still unspent; the scan runs again for the new floor anyway).
fn clear_chain_rows(node: &Node, key: &str) {
    for part in ["h/", "u/", "c/"] {
        let pre = k(key, part);
        loop {
            let rows = node.app.store.read(|r| r.scan_prefix_limit(arcade_app::META, &pre, 5000)).unwrap_or_default();
            if rows.is_empty() {
                break;
            }
            let _ = node.app.store.write(|w| {
                for (kk, _) in &rows {
                    w.del(arcade_app::META, kk)?;
                }
                Ok(())
            });
        }
    }
}

// ---------------- coins above the followed tip (the ARCADE chain behind its headers) ----------------

/// A borrowed ARCADE copy follows its blocks well behind the headers it has checked after a
/// restart or a long time off (Kiko 2026-12-03: 1,186 blocks; her coins at 9978 and 10299 read 0
/// while the followed tip was at 9524). Meanwhile the wallet's coins come from a lender: its coin
/// scan names them, each one above the tip is checked against its block (whose id the checked
/// headers give), and gettxout says which coins, these and the ones followed, are still unspent.
/// Kept in memory only: the blocks followed replace it as they come.
#[derive(Default, Clone)]
struct Ahead {
    /// When it was read.
    at: u64,
    /// Coins above `tip` (rows as the store keeps them, "src": "ahead").
    add: HashMap<OutPoint, Value>,
    /// Coins followed here that the lender says are spent since.
    gone: HashSet<OutPoint>,
}

/// More blocks than this between the followed tip and the headers: behind.
const BEHIND: u32 = 3;
/// A reading of the coins above the tip is asked again after this many seconds.
const AHEAD_AGAIN: u64 = 120;
/// A reading older than this no longer counts (the balance reads "not known" until the next one).
const AHEAD_STALE: u64 = 900;

/// (followed tip, header height) when the borrowed ARCADE copy is behind its headers.
fn behind_by(node: &Node, p: &ChainParams) -> Option<(u32, u32)> {
    if !crate::arcborrow::is(p) || !is_borrowed(p.key) {
        return None;
    }
    let tip = tip_of(node, p.key);
    let top = crate::arcborrow::header_height()? as u32;
    (top > tip + BEHIND).then_some((tip, top))
}

/// The reading of the coins above the tip, while it counts.
fn ahead_now(node: &Node, p: &ChainParams) -> Option<Ahead> {
    let mut all = ST.ahead.lock().unwrap();
    if behind_by(node, p).is_none() {
        all.remove(p.key);
        return None;
    }
    all.get(p.key).filter(|a| arcade_app::now().saturating_sub(a.at) <= AHEAD_STALE).cloned()
}

/// Whether the wallet's figures on a borrowed ARCADE copy are behind its headers:
/// {"tip": followed block, "headers": header height, "lent": the coins above the tip are a lender's checked reading,
///  "lent_at": when it was read}. None when it is not behind (or not the borrowed ARCADE chain).
pub fn behind(node: &Node, p: &ChainParams) -> Option<Value> {
    let (tip, top) = behind_by(node, p)?;
    let a = ahead_now(node, p);
    Some(json!({"tip": tip, "headers": top, "lent": a.is_some(), "lent_at": a.map(|a| a.at)}))
}

/// coin_rows as the wallet sees it: with the coins above the tip a lender read, less the ones it says are spent.
fn seen_rows(node: &Node, key: &str) -> Vec<(OutPoint, Value)> {
    let mut rows = coin_rows(node, key);
    let Some(p) = by_key(key) else { return rows };
    let Some(a) = ahead_now(node, p) else { return rows };
    let tip = tip_of(node, key) as u64;
    for (op, c) in rows.iter_mut() {
        if a.gone.contains(op) && c["sp"].is_null() {
            c["sp"] = json!("ahead");
        }
    }
    let have: HashSet<OutPoint> = rows.iter().map(|(op, _)| *op).collect();
    rows.extend(a.add.iter().filter(|(op, c)| !have.contains(op) && c["h"].as_u64().unwrap_or(0) > tip).map(|(op, c)| (*op, c.clone())));
    rows
}

/// coin() as the wallet sees it (seen_rows).
fn coin_seen(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<Value> {
    let a = ahead_now(node, p);
    match coin(node, p, op) {
        Some(mut c) => {
            if a.is_some_and(|a| a.gone.contains(op)) && c["sp"].is_null() {
                c["sp"] = json!("ahead");
            }
            Some(c)
        }
        None => a.and_then(|a| a.add.get(op).cloned()).filter(|c| c["h"].as_u64().unwrap_or(0) > tip_of(node, p.key) as u64),
    }
}

/// One reading of the wallet's coins above the followed tip, from a lender (see Ahead). A note for the status.
fn scan_ahead(node: &Node, p: &'static ChainParams, w: &[Watched]) -> Result<String, String> {
    let Some((tip, top)) = behind_by(node, p) else {
        ST.ahead.lock().unwrap().remove(p.key);
        return Ok(String::new());
    };
    let addrs: Vec<&Watched> = w.iter().filter(|x| !x.address.is_empty()).collect();
    let mut a = Ahead { at: arcade_app::now(), ..Default::default() };
    if addrs.is_empty() {
        ST.ahead.lock().unwrap().insert(p.key.to_string(), a);
        return Ok(String::new());
    }
    let (lender, ans) = scan_ask(node, p, &addrs)?;
    let found = match ans {
        ScanAnswer::Waiting(n) => return Ok(format!("coins above block {tip}: queued at {lender}, asking again in {} min", n.max(60).div_ceil(60))),
        ScanAnswer::Coins(f) => f,
    };
    // Above the tip, within the checked headers: each one against its block.
    let todo: Vec<Found> = found.into_iter().filter(|c| c.height > tip && c.height <= top && coin(node, p, &c.op).is_none()).take(SCAN_MAX_COINS).collect();
    let mut blocks: HashMap<u32, Block> = HashMap::new();
    let mut cand: Vec<(OutPoint, Value)> = Vec::new();
    for c in &todo {
        let Some(wt) = addrs.iter().find(|x| x.address == c.address) else { continue };
        if !blocks.contains_key(&c.height) {
            if blocks.len() >= 50 {
                blocks.clear();
            }
            let (b, h, _) = fetch_checked(node, p, &hash_at(node, p, None, c.height)?)?;
            if h != c.height {
                continue;
            }
            blocks.insert(c.height, b);
        }
        let b = &blocks[&c.height];
        let Some(tx) = b.txs.iter().find(|t| t.txid == c.op.txid) else { continue };
        let Some(out) = tx.outputs.get(c.op.vout as usize) else { continue };
        if out.script_pubkey != wt.script || out.value != c.value {
            let _ = node.app.event("borrow", &format!("{}: a coin the lender named does not match its block {}", p.name, c.height));
            continue;
        }
        cand.push((c.op, json!({"v": out.value, "s": hex::encode(&out.script_pubkey), "a": wt.address, "h": c.height, "cb": tx.is_coinbase(), "sp": null, "sh": null, "src": "ahead"})));
    }
    // Unspent now, these and the wallet's coins followed here (the mempool left out): one batch.
    let scripts: HashSet<String> = addrs.iter().map(|x| hex::encode(&x.script)).collect();
    let followed: Vec<OutPoint> = coin_rows(node, p.key).into_iter().filter(|(_, c)| c["sp"].is_null() && c["s"].as_str().is_some_and(|s| scripts.contains(s))).map(|(op, _)| op).take(SCAN_MAX_COINS).collect();
    let ask: Vec<OutPoint> = cand.iter().map(|(op, _)| *op).chain(followed.iter().copied()).collect();
    if !ask.is_empty() {
        let calls: Vec<Value> = ask.iter().map(|op| json!(["gettxout", [op.txid.to_hex(), op.vout, false]])).collect();
        let outs = call(node, &lender, p, json!(calls))?;
        if outs.len() != ask.len() {
            return Err(format!("coins above block {tip}: {lender} answered {} of {} gettxout calls", outs.len(), ask.len()));
        }
        let unspent: Vec<bool> = outs.iter().map(|o| r(o).map(|v| !v.is_null())).collect::<Result<_, _>>()?;
        for ((op, row), live) in cand.into_iter().zip(&unspent) {
            if *live {
                a.add.insert(op, row);
            }
        }
        for (op, live) in followed.iter().zip(&unspent[ask.len() - followed.len()..]) {
            if !live {
                a.gone.insert(*op);
            }
        }
    }
    let note = format!("coins above block {tip} (headers at {top}): {} read from {lender}, {} followed coin{} spent since", a.add.len(), a.gone.len(), if a.gone.len() == 1 { "" } else { "s" });
    ST.ahead.lock().unwrap().insert(p.key.to_string(), a);
    Ok(note)
}

// ---------------- older coins: the lender's coin scan ----------------

/// How a coin scan round went.
enum Scan {
    /// Every watched address answered: this many older coins checked and kept.
    Done(usize),
    /// Asked; the lender scans in the background: ask again after this many seconds.
    Wait(u64, String),
}

/// Addresses in one arcade_coinscan ask, and asks in one batch (arcade/coinscan.py).
const SCAN_ADDRESSES: usize = 100;
const SCAN_PARTS: usize = 5;
/// A lender asked about addresses still waiting: no sooner than this again (theirs ASK_AGAIN).
const SCAN_AGAIN: u64 = 300;
/// A lender whose Core reads no coin set: asked again after six hours (theirs NONE_AGAIN).
const SCAN_NONE_AGAIN: u64 = 6 * 3600;

/// Ask a lender's arcade_coinscan for the watched addresses' coins below the floor, check each
/// one against its block (read from the lender and checked as every borrowed block is: the coin
/// must be that output, paying that script, of that value) and keep those gettxout says are
/// still unspent. A lender cannot make a coin up; that none was left out is its word.
fn coinscan(node: &Node, p: &'static ChainParams, w: &[Watched]) -> Result<Scan, String> {
    let addrs: Vec<&Watched> = w.iter().filter(|x| !x.address.is_empty()).collect();
    if addrs.is_empty() {
        return Ok(Scan::Done(0));
    }
    let (lender, ans) = scan_ask(node, p, &addrs)?;
    let found = match ans {
        ScanAnswer::Waiting(n) => return Ok(Scan::Wait(n.max(SCAN_AGAIN), format!("queued at {lender}"))),
        ScanAnswer::Coins(f) => f,
    };
    let floor = state(node, p.key).and_then(|s| s["floor"].as_u64()).unwrap_or(0) as u32;
    // From the floor on, the blocks we read ourselves are what counts.
    // One already here is looked at again while its block isn't settled and a second host could settle it; new ones first.
    let hosts = if crate::arcborrow::is(p) { Vec::new() } else { one_per_host(node, p) };
    let unsettled = |c: &Value| c["sp"].is_null() && backing_of(c) != Backing::Settled;
    let mut todo: Vec<Found> = found.into_iter().filter(|c| c.height > 0 && c.height < floor && coin(node, p, &c.op).is_none_or(|k| hosts.len() >= 2 && unsettled(&k))).collect();
    todo.sort_by_key(|c| coin(node, p, &c.op).is_some());
    todo.truncate(SCAN_MAX_COINS);
    if todo.is_empty() {
        return Ok(Scan::Done(0));
    }
    // With lenders on several hosts, an older coin's block is the one most of them name there:
    // one lender per host is asked for every height at once (AGREE_BATCH hashes a call).
    let named: BTreeMap<u32, Agreement> = if hosts.len() >= 2 {
        let heights: Vec<u32> = todo.iter().map(|c| c.height).collect::<BTreeSet<_>>().into_iter().collect();
        named_at(node, p, &hosts, &heights)
    } else {
        BTreeMap::new()
    };
    // The block that stands at its height doesn't have it: one kept here at that height is disputed, a new one isn't
    // kept. (Another height than the one kept here is only the scanning lender's word, and says nothing of it.)
    let dispute = |f: &Found| -> Result<(), String> {
        let op = &f.op;
        let Some(mut row) = coin(node, p, op).filter(|c| unsettled(c) && c["h"].as_u64() == Some(f.height as u64)) else { return Ok(()) };
        row["w"] = json!("split");
        node.app.store.write(|wr| wr.put(arcade_app::META, &k_c(p.key, op), row.to_string().as_bytes())).map_err(e)
    };
    let mut checked: Vec<(&Found, Value)> = Vec::new();
    let mut blocks: HashMap<u32, Block> = HashMap::new();
    // What the block at a height rests on, where that is more than one host's word: "headers" (tied to those followed
    // here), "hosts" (named by AGREE of them); "split": they name different ones.
    let mut backed_by: BTreeMap<u32, &str> = BTreeMap::new();
    for c in &todo {
        let Some(wt) = addrs.iter().find(|x| x.address == c.address) else { continue };
        if !blocks.contains_key(&c.height) {
            if blocks.len() >= 50 {
                blocks.clear();
            }
            let ag = named.get(&c.height);
            let bh = match ag.and_then(|a| a.pick(None).map(|pk| (pk, a.at, a))) {
                Some((pk, at, a)) => {
                    note_named(p.key, a, pk.hash);
                    if pk.split {
                        let mut rec = trust_rec(node, p.key);
                        trust_compared(&mut rec, &pk, None, p.name, at);
                        put_trust(node, p.key, &rec);
                    }
                    pk.hash
                }
                None => hash_at(node, p, Some(&lender), c.height)?,
            };
            let (b, h, _) = fetch_checked(node, p, &bh)?;
            // Near the floor, the block must be the one its header goes back to.
            if h != c.height || (floor - h <= WALK && stand(node, p, h, &bh) == Stand::No) {
                dispute(c)?;
                continue;
            }
            if floor - h <= WALK && stand(node, p, h, &bh) == Stand::Followed {
                backed_by.insert(h, "headers");
            } else {
                if let Some(w) = named_backing(ag, &bh) {
                    backed_by.insert(h, w);
                }
            }
            blocks.insert(c.height, b);
        }
        let b = &blocks[&c.height];
        let Some(tx) = b.txs.iter().find(|t| t.txid == c.op.txid) else {
            dispute(c)?;
            continue;
        };
        let Some(out) = tx.outputs.get(c.op.vout as usize) else { continue };
        if out.script_pubkey != wt.script || out.value != c.value {
            let _ = node.app.event("borrow", &format!("{}: a coin the lender named does not match its block {}", p.name, c.height));
            continue;
        }
        checked.push((c, json!({"v": out.value, "s": hex::encode(&out.script_pubkey), "a": wt.address, "h": c.height, "cb": tx.is_coinbase(), "sp": null, "sh": null, "src": "scan", "w": backed_by.get(&c.height)})));
    }
    if checked.is_empty() {
        return Ok(Scan::Done(0));
    }
    // Unspent now, the mempool left out (trusted): one batch.
    let calls: Vec<Value> = checked.iter().map(|(c, _)| json!(["gettxout", [c.op.txid.to_hex(), c.op.vout, false]])).collect();
    let outs = call(node, &lender, p, json!(calls))?;
    let mut kept = 0;
    for ((c, row), o) in checked.iter().zip(outs.iter()) {
        if r(o).map(|v| v.is_null()).unwrap_or(true) {
            continue;
        }
        // One already here may have been spent, or settled, meanwhile.
        let had = coin(node, p, &c.op);
        if had.as_ref().is_some_and(|h| !unsettled(h)) {
            continue;
        }
        node.app.store.write(|wr| wr.put(arcade_app::META, &k_c(p.key, &c.op), row.to_string().as_bytes())).map_err(e)?;
        kept += had.is_none() as usize;
    }
    Ok(Scan::Done(kept))
}

#[derive(Debug)]
struct Found {
    op: OutPoint,
    height: u32,
    value: u64,
    address: String,
}

#[derive(Debug)]
enum ScanAnswer {
    Waiting(u64),
    Coins(Vec<Found>),
}

/// The arcade_coinscan call (at most SCAN_PARTS asks of SCAN_ADDRESSES addresses in one batch),
/// on a lender that answers it. One that says it doesn't (an older arcade: "a shared Core does
/// not answer", or one whose Core reads no coin set) is skipped for six hours; each lender is
/// asked at most once a minute (theirs: once per 60 s per borrower, across all nets).
fn scan_ask(node: &Node, p: &'static ChainParams, w: &[&Watched]) -> Result<(String, ScanAnswer), String> {
    let addrs: Vec<&str> = w.iter().map(|x| x.address.as_str()).collect();
    let parts: Vec<Value> = addrs.chunks(SCAN_ADDRESSES).take(SCAN_PARTS).map(|c| json!(["arcade_coinscan", [{"addresses": c}]])).collect();
    let now = arcade_app::now();
    let mut last = format!("no lender of {} answers arcade_coinscan", p.name);
    for l in lenders(node, p) {
        if ST.scan_no.lock().unwrap().get(&(l.clone(), p.key.to_string())).is_some_and(|t| *t > now) {
            last = format!("no lender of {} answers arcade_coinscan (asked again later)", p.name);
            continue;
        }
        {
            let mut at = ST.scan_at.lock().unwrap();
            if at.get(&l).is_some_and(|t| now < t + 65) {
                last = format!("waiting a minute between coin scan asks at {l}");
                continue;
            }
            at.insert(l.clone(), now);
        }
        let a = match call(node, &l, p, json!(parts)) {
            Ok(a) => a,
            Err(x) => {
                last = x;
                continue;
            }
        };
        let mut found = Vec::new();
        let mut wait = None;
        let mut refused = None;
        for x in &a {
            match r(x) {
                Ok(v) => match parse_scan(v, &addrs)? {
                    ScanAnswer::Waiting(n) => wait = Some(wait.unwrap_or(0).max(n)),
                    ScanAnswer::Coins(f) => found.extend(f),
                },
                Err(x) => refused = Some(x),
            }
        }
        if let Some(x) = refused {
            if !x.contains("too often") {
                ST.scan_no.lock().unwrap().insert((l.clone(), p.key.to_string()), now + SCAN_NONE_AGAIN);
            }
            last = format!("{l}: {x}");
            continue;
        }
        return Ok((l, match wait {
            Some(n) => ScanAnswer::Waiting(n),
            None => ScanAnswer::Coins(found),
        }));
    }
    Err(last)
}

/// Read an arcade_coinscan answer (arcade/coinscan.py Lender.ask, seen live):
///   {"coins": {address: [[txid, vout, sats, height], ...]}, "height": {address: scan height},
///    "waiting": [addresses not read yet], "next": seconds until its next scan may start}
/// An address under "coins" is answered (its list may be empty); one under "waiting" is not yet.
fn parse_scan(v: &Value, addrs: &[&str]) -> Result<ScanAnswer, String> {
    parse_scan_of(v, addrs, false)
}

/// parse_scan; `keep_zero`: also zero-value coins (a DigiDollar coin is a zero-value Taproot output, its dollars in the
/// transaction's DD record). Left out otherwise: a zero-value coin is no use to a coin send, and spending a DigiDollar
/// in a plain send would lose its dollars.
fn parse_scan_of(v: &Value, addrs: &[&str], keep_zero: bool) -> Result<ScanAnswer, String> {
    let coins = v["coins"].as_object().ok_or_else(|| format!("unexpected coin scan answer {}", v.to_string().chars().take(200).collect::<String>()))?;
    let waiting = v["waiting"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str().is_some_and(|s| addrs.contains(&s))));
    if waiting {
        return Ok(ScanAnswer::Waiting(v["next"].as_u64().unwrap_or(SCAN_AGAIN)));
    }
    let mut out = Vec::new();
    for (a, list) in coins {
        if !addrs.contains(&a.as_str()) {
            continue;
        }
        for c in list.as_array().into_iter().flatten() {
            let (Some(t), Some(vout), Some(sats), Some(h)) = (c[0].as_str().and_then(|s| Hash256::from_hex(s).ok()), c[1].as_u64(), c[2].as_u64(), c[3].as_u64()) else { continue };
            if sats > 0 || keep_zero {
                out.push(Found { op: OutPoint { txid: t, vout: vout as u32 }, height: h as u32, value: sats, address: a.clone() });
            }
        }
    }
    Ok(ScanAnswer::Coins(out))
}

// ---------------- balances and coins ----------------

fn tip_of(node: &Node, key: &str) -> u32 {
    state(node, key).and_then(|s| s["tip"].as_u64()).unwrap_or(0) as u32
}

/// The heights of the coins followed on borrowed chain `key` (0: not in a block yet), and its
/// tip as last heard (coin control's list).
pub fn coin_heights(node: &Node, key: &str) -> (std::collections::HashMap<OutPoint, u32>, u32) {
    let h = seen_rows(node, key).into_iter().map(|(op, c)| (op, c["h"].as_u64().unwrap_or(0) as u32)).collect();
    (h, tip_of(node, key))
}

fn pool_spent(key: &str) -> HashSet<OutPoint> {
    by_key(key).map(|p| waiting_spends(p).into_iter().flat_map(|x| x.1).collect()).unwrap_or_default()
}

/// Confirmed balance of a script on a borrowed chain (None when the chain isn't borrowed).
pub fn balance(node: &Node, p: &ChainParams, script: &[u8]) -> Option<u64> {
    if !is_borrowed(p.key) {
        return None;
    }
    // Behind its headers with no lender's reading of the coins above the tip yet, or the coins older than the floor not
    // read yet (no coin scan, no lender answering): not known (never a 0 it can't stand by; crate::balknown says why).
    if coins_unknown(node, p).is_some() {
        return None;
    }
    let hs = hex::encode(script);
    Some(seen_rows(node, p.key).iter().filter(|(_, c)| c["sp"].is_null() && c["s"] == hs.as_str()).map(|(_, c)| c["v"].as_u64().unwrap_or(0)).sum())
}

/// Why the wallet's coins on a borrowed chain aren't known now: (a short code, the words), None when they are (as far
/// as the followed tip). Not known: nothing read yet, no lender answering, the coin scan of the coins older than the
/// floor not done for the addresses watched now, or (the ARCADE chain) behind its headers with no lender's reading.
pub fn coins_unknown(node: &Node, p: &ChainParams) -> Option<(&'static str, String)> {
    let run = ST.runs.lock().unwrap().get(p.key).cloned()?;
    // Every lender failing lately (or none at all): what the last one said. (Asked only when something isn't known.)
    let failing = || {
        let ls = lenders(node, p);
        if ls.is_empty() {
            Some(format!("no arcade lends {} now", p.name))
        } else if ls.iter().all(|l| recent_fails(l) > 0) {
            let last = ls.iter().find_map(|l| ST.health.lock().unwrap().get(l).map(|h| h.last_err.clone()).filter(|e| !e.is_empty()));
            Some(format!("no lender answered{}", last.map(|e| format!(" ({e})")).unwrap_or_default()))
        } else {
            None
        }
    };
    let Some(st) = state(node, p.key) else {
        return Some(match failing() {
            Some(f) => ("lender", f),
            None => ("starting", "no block has been read from a lender yet".to_string()),
        });
    };
    if let Some(b) = behind(node, p).filter(|b| b["lent"] != true) {
        return Some(("behind", format!("its copy is at block {} of {} and no lender has read your coins above it yet", b["tip"], b["headers"])));
    }
    if !run.scan_done.load(Ordering::Relaxed) {
        let note = run.scan.lock().unwrap().clone();
        let floor = st["floor"].as_u64().map(|f| f.to_string()).unwrap_or_else(|| "?".into());
        let said = if note.is_empty() { String::new() } else { format!(" ({note})") };
        return Some(match failing() {
            Some(f) => ("lender", format!("your coins older than block {floor} come from a lender's coin scan, and {f}{said}")),
            None => ("scan", format!("your coins older than block {floor} come from a lender's coin scan, not done yet{said}")),
        });
    }
    None
}

/// The best height lenders told of a borrowed chain lately (None: none told).
pub fn told_top(key: &str) -> Option<u32> {
    let cut = arcade_app::now().saturating_sub(3600);
    ST.tips.lock().unwrap().get(key).and_then(|m| m.values().filter(|(_, at)| *at >= cut).map(|(h, _)| *h as u32).max())
}

/// Whether every lender of a borrowed chain failed lately (or none lends it).
pub fn lenders_failing(node: &Node, p: &ChainParams) -> bool {
    let ls = lenders(node, p);
    ls.is_empty() || ls.iter().all(|l| recent_fails(l) > 0)
}

/// Tests: say whether the coin scan is done for a borrowed chain.
#[cfg(test)]
pub(crate) fn scan_done_for_test(key: &str, done: bool) {
    if let Some(r) = ST.runs.lock().unwrap().get(key) {
        r.scan_done.store(done, Ordering::Relaxed);
    }
}

/// Tests: the borrow state of a chain (its floor and tip), as `connect` keeps it.
#[cfg(test)]
pub(crate) fn put_state_for_test(node: &Node, key: &str, st: &Value) {
    node.app.store.write(|w| w.put(arcade_app::META, &k(key, "st"), st.to_string().as_bytes())).unwrap();
}

/// Coins a script can spend now on a borrowed chain: confirmed, mature, not spent by a waiting
/// transaction; plus outputs of waiting transactions (not replaceable) that pay it.
pub fn spendable(node: &Node, p: &ChainParams, script: &[u8]) -> Vec<Utxo> {
    let hs = hex::encode(script);
    let tip = tip_of(node, p.key);
    let spent = pool_spent(p.key);
    let mut out: Vec<Utxo> = seen_rows(node, p.key)
        .into_iter()
        .filter(|(op, c)| c["sp"].is_null() && c["s"] == hs.as_str() && !spent.contains(op))
        .filter(|(_, c)| !(c["cb"] == true && c["h"].as_u64().unwrap_or(0) as u32 + p.coinbase_maturity > tip))
        .map(|(op, c)| Utxo { outpoint: op, value: c["v"].as_u64().unwrap_or(0), script: script.to_vec() })
        .collect();
    let pool: Vec<Vec<u8>> = ST.pool.lock().unwrap().get(p.key).map(|m| m.values().map(|v| v.0.clone()).collect()).unwrap_or_default();
    for raw in pool {
        let Ok(t) = Tx::parse_with(&raw, &p.format) else { continue };
        if t.inputs.iter().any(|i| i.sequence < 0xffff_fffe) {
            continue;
        }
        for (vout, o) in t.outputs.iter().enumerate() {
            let op = OutPoint { txid: t.txid, vout: vout as u32 };
            if o.script_pubkey == script && !spent.contains(&op) {
                out.push(Utxo { outpoint: op, value: o.value, script: script.to_vec() });
            }
        }
    }
    out
}

/// Does the borrowed copy of a chain know a transaction: it waits at a lender, or one of the
/// coins read for this arcade's addresses came from it?
pub fn knows_tx(node: &Node, p: &ChainParams, txid: &Hash256) -> bool {
    if ST.pool.lock().unwrap().get(p.key).is_some_and(|m| m.contains_key(txid)) {
        return true;
    }
    seen_rows(node, p.key).iter().any(|(op, _)| op.txid == *txid)
}

/// borrow.coins: the wallet's coins on a borrowed chain.
pub fn coins(node: &Node, key: &str) -> R {
    let p = by_key(key).ok_or_else(|| format!("unknown chain {key}"))?;
    if !is_borrowed(p.key) {
        return Err(format!("{} is not borrowed", p.name));
    }
    let spent = pool_spent(p.key);
    // A multisig vault's coins are its own (crate::msigsvc), not the wallet's.
    let vaults: HashSet<String> = crate::msigsvc::scripts_on(node, p).iter().map(hex::encode).collect();
    let rows: Vec<Value> = seen_rows(node, p.key)
        .into_iter()
        .filter(|(_, c)| !c["s"].as_str().is_some_and(|s| vaults.contains(s)))
        .map(|(op, c)| json!({"txid": op.txid.to_hex(), "vout": op.vout, "value": c["v"],
                               // Rows kept before SegWit outputs had a name: name them from the script.
                               "address": if c["a"].is_null() { json!(c["s"].as_str().and_then(|s| hex::decode(s).ok()).and_then(|s| arcade_ledger::address::wallet_address_of(&s, p))) } else { c["a"].clone() },
                               "height": c["h"], "coinbase": c["cb"],
                               "spent_by": c["sp"], "spent_at": c["sh"], "from": c["src"], "spending": spent.contains(&op),
                               // How the block it is in is backed: "one_word" (one arcade alone), "disputed", or null.
                               "backing": match backing_of(&c) { Backing::Settled => None, Backing::OneWord => Some("one_word"), Backing::Disputed => Some("disputed") }}))
        .collect();
    let unconfirmed: Vec<Value> = ST.pool.lock().unwrap().get(p.key).map(|m| m.iter().map(|(id, v)| json!({"txid": id.to_hex(), "seen": v.1, "size": v.0.len()})).collect()).unwrap_or_default();
    let w = watched(node, p);
    let bal: u64 = rows.iter().filter(|c| c["spent_by"].is_null()).map(|c| c["value"].as_u64().unwrap_or(0)).sum();
    let t = trust_rec(node, p.key);
    let late = behind(node, p);
    // Not known now (crate::balknown: no lender answering, the coin scan not done, behind): null with the why.
    let known = crate::balknown::of_wallet(node, p);
    let mut v = json!({"chain": p.key, "balance": known.figure(Some(bal)), "behind": late, "coins": rows, "unconfirmed": unconfirmed, "trust": t["trust"], "trust_note": t["note"], "trust_hosts": t["hosts"],
              "addresses": w.iter().map(|x| x.address.clone()).collect::<Vec<_>>(), "unit": crate::explorer::unit(p)});
    known.put(&mut v, true);
    Ok(v)
}

// ---------------- sending ----------------

/// The fee rate a send on borrowed chain `p` pays: the lenders' estimate, within the chain's rules.
pub fn fee_rate(node: &Node, p: &ChainParams) -> u64 {
    let fp = crate::coinsend::fee_policy(p);
    let fallback = fp.fallback_per_kb.max(fp.floor_per_kb);
    match call_any(node, p, json!([["estimatesmartfee", [6]]])) {
        Ok((_, a)) => r(&a[0]).ok().and_then(|v| v["feerate"].as_f64()).filter(|f| *f > 0.0).map(|f| (f * 1e8) as u64).map(|s| s.clamp(fp.floor_per_kb, crate::coinsend::ceiling_per_kb(p))).unwrap_or(fallback),
        Err(_) => fallback,
    }
}

/// borrow.send: pay `amount` (satoshis) to `to` on a borrowed chain from one of this wallet's
/// addresses, signed here; with send=false only built and shown. Broadcast to every lender of
/// the chain (sendrawtransaction) and to its P2P peers we know. `kind` and `all_kinds` as
/// wallet.send has them (crate::coinsend::own_spend), for the wallet's own addresses.
#[allow(clippy::too_many_arguments)]
pub fn send(node: &Node, key: &str, to: &str, amount: u64, from: Option<&str>, kind: Option<&str>, all_kinds: bool, broadcast: bool) -> R {
    send_picked(node, key, to, amount, from, kind, all_kinds, broadcast, &[])
}

/// As [`send`], spending exactly the coins `picked` when any are (coin control, crate::coinctl).
#[allow(clippy::too_many_arguments)]
pub fn send_picked(node: &Node, key: &str, to: &str, amount: u64, from: Option<&str>, kind: Option<&str>, all_kinds: bool, broadcast: bool, picked: &[OutPoint]) -> R {
    let p = by_key(key).ok_or_else(|| format!("unknown chain {key}"))?;
    if !is_borrowed(p.key) {
        return Err(format!("{} is not borrowed here (installed chains send from the Wallet tab)", p.name));
    }
    let to_script = crate::coinsend::pay_script(p, to)?;
    // The same payment tried before and maybe out: this one shares its coins, so only one can go through.
    let tries = crate::payagain::before(node, p, &to_script, amount)?;
    // This wallet's own addresses, any kind (picked by `from`, else the slot with the most).
    // (Coins lenders disagree about are left out, unless picked by hand or spent by such a try.)
    let left_out = std::cell::Cell::new(0);
    let usable = |sc: &[u8]| {
        if !picked.is_empty() {
            return spendable(node, p, sc);
        }
        let (coins, n) = undisputed(node, p, sc, |o| tries.spend(o));
        left_out.set(left_out.get() + n);
        coins
    };
    let own = crate::coinsend::own_spend(node, p, from, kind, all_kinds, |sc| Ok(usable(sc)))?;
    let (keys, change, coins, kd, kinds) = match own {
        Some(o) => (o.keys, o.change, o.coins, Some(o.kind), o.kinds),
        None => {
            // An imported or linked wallet picked by its address: its own coins, change back to it.
            // Key-hash coins (P2PKH, P2WPKH native or in P2SH) of a compressed key can be signed for here.
            let f = from.unwrap_or_default();
            let pick = watched(node, p).into_iter().find(|x| x.address == f).ok_or("that address is not this wallet's, or is a kind that can't be spent here yet")?;
            let sk = key_of(node, p, &pick.key).ok_or("no key for that address here")?;
            let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk);
            if !["legacy", "p2sh-p2wpkh", "p2wpkh"].iter().any(|k| crate::importsvc::script_for(k, &pk) == pick.script) {
                return Err("that address is a kind that can't be spent here yet".into());
            }
            (vec![sk], (pick.address.clone(), pick.script.clone()), usable(&pick.script), None, Vec::new())
        }
    };
    // Coins carrying an inscription stay out (crate::ordsafe), as on a chain kept here.
    let coins = crate::ordsafe::keep_free(node, p, coins);
    let fp = crate::coinsend::fee_policy(p);
    let cc = arcade_wallet::tx::CoinControl { picked: picked.to_vec(), frozen: crate::coinctl::frozen(node, p) };
    let build = |cc: &arcade_wallet::tx::CoinControl| arcade_wallet::tx::build_send_controlled(p, &[(to_script.as_slice(), amount)], &keys, &coins, cc, &change.1, fee_rate(node, p), fp.dust, arcade_app::now() as u32).map_err(|e| match left_out.get() {
        0 => e,
        n => format!("{e} ({n} of this wallet's coins left out: the arcades {} is borrowed from disagree about them for now)", p.name),
    });
    let tx = if tries.is_empty() {
        build(&cc)?
    } else {
        crate::payagain::build(&tries, &coins, &cc, build)?
    };
    let ins: u64 = tx.inputs.iter().filter_map(|i| coins.iter().find(|c| c.outpoint == i.prevout).map(|c| c.value)).sum();
    let fee = ins.saturating_sub(tx.outputs.iter().map(|o| o.value).sum());
    crate::coinsend::as_quoted(p, to, fee)?;
    let vsize = (tx.encode_legacy().len() * 3 + tx.raw.len()).div_ceil(4);
    let spends: Vec<OutPoint> = tx.inputs.iter().map(|i| i.prevout).collect();
    let mut out = json!({"txid": tx.txid.to_hex(), "from": change.0, "to": to, "amount": amount, "fee": fee, "size": tx.raw.len(), "vsize": vsize, "sent": false,
                         "kind": kd.map(arcade_wallet::keys::AddrKind::id), "kind_label": kd.map(arcade_wallet::keys::AddrKind::label),
                         "kinds_spent": crate::coinsend::kinds_spent(&tx, &coins, &kinds),
                         "caution": crate::shares::worse_caution(crate::ordsafe::caution(node, p, &spends), backing_word(node, p, &spends))});
    if !broadcast {
        return Ok(out);
    }
    // Written down first: this arcade may stop before the answers are in.
    crate::payagain::note(node, p, &tx, &to_script, amount);
    match broadcast_tx(node, p, &tx) {
        Ok(answers) => out["lenders"] = answers,
        // In a block already (the same bytes went out before), and that block shows it: sent.
        Err((_, answers)) if went_in(node, p, &tx.txid, &answers) => out["lenders"] = answers,
        Err((why, answers)) => {
            crate::payagain::answered(node, p, &to_script, amount, &answers);
            out["lenders"] = answers;
            return Err(why);
        }
    }
    crate::payagain::settled(node, p, &to_script, amount);
    let _ = node.app.event("borrow", &format!("sent {amount} on {} to {to} ({})", p.name, tx.txid.to_hex()));
    out["sent"] = json!(true);
    Ok(out)
}

/// Send a signed transaction on a borrowed chain: to every lender in turn (sendrawtransaction) and the
/// coin's P2P peers we know; kept as waiting here once a lender takes it. Ok(lender answers),
/// or Err(why, lender answers) when no lender took it: `why` says when it may be out all the same
/// (crate::receipts::maybe_out).
pub fn broadcast_tx(node: &Node, p: &'static ChainParams, tx: &Tx) -> Result<Value, (String, Value)> {
    broadcast(node, p, tx, false)
}

/// [`broadcast_tx`] for a long chain of transactions (crate::doginals): it returns once one lender takes it, and the
/// other lenders hear it from [`later`], in order. Only the inscriber asks this way: an inscription is a round trip
/// per lender per transaction (a 21-piece one sat over 10 minutes on its commit), while every other send keeps the
/// answer of every lender (and doesn't depend on a background queue).
pub fn broadcast_tx_first(node: &Node, p: &'static ChainParams, tx: &Tx) -> Result<Value, (String, Value)> {
    broadcast(node, p, tx, true)
}

/// Whether a lender's error says its node has the transaction waiting: as good as taken. (In a block is not waiting:
/// the callers look at that answer themselves.)
fn holds_waiting(e: &str) -> bool {
    crate::receipts::already_held(e) && !says_mined(&json!(e))
}

/// Whether a send answered with "in a block already" is: the block says so, not the lender alone.
fn went_in(node: &Node, p: &ChainParams, txid: &Hash256, answers: &Value) -> bool {
    says_mined(answers) && checked_mined(node, p, txid)
}

/// What a send no lender took says; `unsure`: somebody was handed it and didn't say no (an answer that never came, the
/// coin's own peers), so it may turn up all the same.
fn none_took(answers: &Value, txid: &Hash256, unsure: bool) -> String {
    let maybe = if unsure { format!(". It {} all the same ({}): look in this wallet's activity before you send it again", crate::receipts::MAYBE_OUT, txid.to_hex()) } else { String::new() };
    format!("no lender took the transaction: {answers}{maybe}")
}

fn broadcast(node: &Node, p: &'static ChainParams, tx: &Tx, first: bool) -> Result<Value, (String, Value)> {
    // Signed here (a send of this arcade's own): its receipt before any network step (crate::receipts).
    crate::receipts::signed(node, p.key, &tx.txid);
    let hx = hex::encode(&tx.raw);
    let mut answers = Vec::new();
    let mut ok = false;
    // Somebody was handed it and didn't say no.
    let mut unsure = false;
    // Each lender once: dialed, or over its mesh link when its address fails lately or it
    // has none (a dial that times out would hold the send up for half a minute each).
    let mut all: Vec<String> = Vec::new();
    let addrs: BTreeMap<String, String> = node.offers.lock().unwrap().iter().map(|(id, o)| (id.clone(), o.addr.clone())).collect();
    for (id, _) in node.cr_offerers(p.key) {
        let addr = addrs.get(&id).cloned().unwrap_or_default();
        let dialable = !addr.is_empty() && !addr.ends_with(":0");
        let way = if crate::crvia::linked(&id) && (!dialable || recent_fails(&addr) > 0) {
            crate::crvia::name(&id)
        } else if dialable {
            addr
        } else {
            continue;
        };
        if !all.contains(&way) {
            all.push(way);
        }
    }
    // `first`: once a lender takes it, the rest hear it from a thread: each lender is a round trip (over a slow mesh
    // link half a minute or more), and a long inscription's chain waited for every lender for every transaction.
    let mut rest_from = all.len();
    for (n, a) in all.iter().enumerate() {
        if ok && first {
            rest_from = n;
            break;
        }
        match call(node, a, p, json!([["sendrawtransaction", [hx]]])) {
            Ok(v) => match r(&v[0]) {
                Ok(t) => {
                    let taken = t.as_str() == Some(tx.txid.to_hex().as_str());
                    ok |= taken;
                    unsure |= !taken;
                    crate::receipts::outcome(&tx.txid.to_hex(), a, true, "");
                    answers.push(json!({"lender": a, "ok": true}));
                }
                Err(x) => {
                    // Already in that node's pool or chain: it holds it.
                    let held = crate::receipts::already_held(&x.to_string());
                    ok |= holds_waiting(&x.to_string());
                    // (Said to be in a block: not refused, whether or not that block shows it.)
                    unsure |= held;
                    crate::receipts::outcome(&tx.txid.to_hex(), a, held, &x.to_string());
                    answers.push(json!({"lender": a, "error": x, "code": crate::receipts::refusal_code(&x.to_string())}));
                }
            },
            Err(x) => {
                crate::receipts::outcome(&tx.txid.to_hex(), a, false, &format!("unreachable: {x}"));
                answers.push(json!({"lender": a, "error": x, "code": "unreachable"}));
                unsure = true;
            }
        }
    }
    if ok && rest_from < all.len() {
        later(node, p, all[rest_from..].to_vec(), hx.clone(), tx.txid.to_hex());
    }
    // The coin's own P2P peers, when other arcades told us some.
    let peers: Vec<String> = node.coin_peers.lock().unwrap().get(p.net).map(|s| s.iter().take(3).cloned().collect()).unwrap_or_default();
    unsure |= !peers.is_empty();
    if !peers.is_empty() {
        let raw = tx.raw.clone();
        std::thread::spawn(move || {
            for a in peers {
                if let Ok(mut peer) = arcade_chain::p2p::Peer::connect(p, &a, Duration::from_secs(10)) {
                    let _ = peer.send_tx(&raw);
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        });
    }
    if !ok {
        let all = json!(answers);
        return Err((none_took(&all, &tx.txid, unsure), all));
    }
    ST.pool.lock().unwrap().entry(p.key.to_string()).or_default().insert(tx.txid, (tx.raw.clone(), arcade_app::now()));
    not_only_pushed(p, &tx.txid);
    crate::ownwait::note(node, p, tx);
    Ok(json!(answers))
}

/// The other lenders of a send one lender already took ([`broadcast_tx_first`]): each lender has a thread of its own
/// that sends them in the order they were sent here, so a lender never hears a transaction before the one it spends
/// (a chain of reveals sent one thread each raced, and a lender missing the parent refuses the child: 2026-11-29, 15
/// of 21 pieces never reached a block), and an unreachable lender (a 30-second dial each) holds up only its own
/// queue. Each queue holds at most [`LATER_MAX`]: past that a send is dropped for that lender (one lender already
/// holds it, and the inscriber sends what isn't in a block again).
const LATER_MAX: usize = 256;

fn later(node: &Node, p: &'static ChainParams, lenders: Vec<String>, hx: String, txid: String) {
    type Job = (std::sync::Arc<Node>, &'static ChainParams, String, String);
    static Q: std::sync::OnceLock<Mutex<HashMap<String, std::sync::mpsc::SyncSender<Job>>>> = std::sync::OnceLock::new();
    let mut qs = Q.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    for a in lenders {
        let q = qs.entry(a.clone()).or_insert_with(|| {
            let (tx, rx) = std::sync::mpsc::sync_channel::<Job>(LATER_MAX);
            let lender = a.clone();
            let _ = std::thread::Builder::new().name("lender sends".into()).spawn(move || {
                for (n, p, hx, txid) in rx {
                    match call(&n, &lender, p, json!([["sendrawtransaction", [hx]]])) {
                        Ok(v) => match r(&v[0]) {
                            Ok(_) => crate::receipts::outcome(&txid, &lender, true, ""),
                            Err(x) => crate::receipts::outcome(&txid, &lender, crate::receipts::already_held(&x.to_string()), &x.to_string()),
                        },
                        Err(x) => crate::receipts::outcome(&txid, &lender, false, &format!("unreachable: {x}")),
                    }
                }
            });
            tx
        });
        match q.try_send((node.self_arc(), p, hx.clone(), txid.clone())) {
            Ok(()) => {}
            Err(std::sync::mpsc::TrySendError::Full(_)) => crate::receipts::outcome(&txid, &a, false, "not sent: this lender's queue is full"),
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                // Its thread is gone (it couldn't start): a new one next time.
                qs.remove(&a);
                crate::receipts::outcome(&txid, &a, false, "not sent: this lender's queue is closed");
            }
        }
    }
}

/// The transaction in a lender's answer, if it is `txid`.
fn tx_named(p: &ChainParams, got: &Value, txid: &arcade_chain::Hash256) -> Result<Tx, String> {
    let raw = hex::decode(got.as_str().ok_or("not hex")?).map_err(|e| e.to_string())?;
    let tx = Tx::parse_with(&raw, &p.format).map_err(|e| e.to_string())?;
    if tx.txid != *txid {
        return Err("the lender's transaction has another txid".into());
    }
    Ok(tx)
}

/// Transactions of a borrowed chain, from a lender's Core in as few asks as the batch limit allows (each checked
/// against its txid).
pub fn raw_txs(node: &Node, p: &ChainParams, txids: &[arcade_chain::Hash256]) -> Result<HashMap<arcade_chain::Hash256, Tx>, String> {
    let mut out = HashMap::new();
    for part in txids.chunks(crate::coreshare::MAX_CALLS) {
        let calls: Vec<Value> = part.iter().map(|t| json!(["getrawtransaction", [t.to_hex(), 0]])).collect();
        let (_, a) = call_any_that(node, p, Value::Array(calls), |i, x| tx_named(p, x, &part[i]).is_ok())?;
        for (want, got) in part.iter().zip(a.iter()) {
            out.insert(*want, tx_named(p, r(got)?, want)?);
        }
    }
    Ok(out)
}

/// A transaction of a borrowed chain, from a lender's Core (checked against its txid).
pub fn raw_tx(node: &Node, p: &ChainParams, txid: &arcade_chain::Hash256) -> Result<Tx, String> {
    let (_, a) = call_any_that(node, p, json!([["getrawtransaction", [txid.to_hex(), 0]]]), |_, x| tx_named(p, x, txid).is_ok())?;
    tx_named(p, r(&a[0])?, txid)
}

// ---------------- status ----------------

/// A borrowed chain as chains.status shows it (None when it isn't borrowed).
pub fn status(node: &Node, key: &str) -> Option<Value> {
    let p = by_key(key)?;
    let run = ST.runs.lock().unwrap().get(p.key).cloned()?;
    let st = state(node, p.key).unwrap_or(json!({}));
    let tip = st["tip"].as_u64().unwrap_or(0);
    let mut lenders_v: Vec<Value> = Vec::new();
    // The name each entry of lenders_v goes by in `lenders` (its address, or its mesh link's).
    let mut names: Vec<String> = Vec::new();
    let offers = node.offers_for(p.key);
    let told = ST.tips.lock().unwrap().get(p.key).cloned().unwrap_or_default();
    let mut seen = BTreeSet::new();
    let mut fresh: Vec<(u64, u64)> = Vec::new();
    // Lenders over their mesh links, when those are up (crvia).
    for (id, h) in node.cr_offerers(p.key) {
        let via = crate::crvia::name(&id);
        if crate::crvia::linked(&id) && seen.insert(via.clone()) {
            let t = told.get(&via).map(|x| x.0).unwrap_or(h);
            let (rtt, last) = ST.health.lock().unwrap().get(&via).map(|x| (Some(x.rtt_ms), Some(x.last_err.clone()).filter(|s| !s.is_empty()))).unwrap_or((None, None));
            names.push(via.clone());
            lenders_v.push(json!({"node": &id[..id.len().min(16)], "addr": format!("mesh link to {}", &id[..id.len().min(16)]), "via": true, "tip": t, "rtt_ms": rtt, "fails": recent_fails(&via), "last_error": last}));
        }
    }
    for (id, addr, kind, h) in offers {
        if kind != "cr" || !seen.insert(addr.clone()) {
            continue;
        }
        let t = told.get(&addr).map(|x| x.0).unwrap_or(h);
        if let Some((tip, at)) = told.get(&addr) {
            fresh.push((*tip, *at));
        }
        let fails = recent_fails(&addr);
        let (rtt, last) = ST.health.lock().unwrap().get(&addr).map(|x| (Some(x.rtt_ms), Some(x.last_err.clone()).filter(|s| !s.is_empty()))).unwrap_or((None, None));
        names.push(addr.clone());
        lenders_v.push(json!({"node": &id[..id.len().min(16)], "addr": addr, "tip": t, "rtt_ms": rtt, "fails": fails, "last_error": last}));
    }
    // Only tips told at about the same time can disagree: one told a while ago is behind
    // because the chain went on, not because its lender is on another chain.
    let newest = fresh.iter().map(|x| x.1).max().unwrap_or(0);
    let tips: Vec<u64> = fresh.iter().filter(|x| x.1 + TIPS_TOGETHER >= newest).map(|x| x.0).collect();
    let mismatch = tips_apart(p.key, &tips, tip);
    // Lenders that stopped far below the others: shown as such, left out of the comparison.
    let all: Vec<u64> = lenders_v.iter().filter_map(|l| l["tip"].as_u64()).collect();
    let reference = tips_reference(&all, tip);
    let used: BTreeSet<String> = lenders(node, p).into_iter().collect();
    let named = ST.named.lock().unwrap().get(p.key).cloned().unwrap_or_default();
    let hosts: BTreeMap<String, String> = lender_host_list(node, p, &names).into_iter().collect();
    for (l, a) in lenders_v.iter_mut().zip(&names) {
        if l["tip"].as_u64().is_some_and(|t| stalled(p.key, t, reference)) {
            l["behind"] = json!(true);
        }
        if hosts.get(a).and_then(|h| named_same(&named, a, h)) == Some(false) || refused(p.key, a) {
            l["disagreed"] = json!(true);
        }
        l["used"] = json!(used.contains(a));
    }
    // Before the chain's first look at its lenders (still starting) there is no record yet: count
    // the lender hosts now, so the dot shows from the start.
    let t = match trust_rec(node, p.key) {
        t if !t["trust"].is_null() => t,
        _ => {
            let hosts = lender_hosts(node, p);
            // Never green before lenders are compared (the ARCADE chain is checked by its headers).
            let (level, note) = match hosts {
                0 => ("grey", note_none(p.name)),
                _ if crate::arcborrow::is(p) => ("green", "Every block is checked against the chain's own headers.".to_string()),
                1 => ("yellow", note_one()),
                n => ("yellow", note_unchecked(n)),
            };
            json!({"trust": level, "note": note, "hosts": hosts})
        }
    };
    let w = watched(node, p);
    let known = crate::balknown::of_wallet(node, p);
    let bal: u64 = w.iter().filter_map(|x| balance(node, p, &x.script)).sum();
    // What a send can spend now (as ledger.write_chains counts it): confirmed, mature, not spent by a waiting
    // transaction; waiting change not counted (ARCADE #25: the two figures differed with no word why).
    let tip_now = tip_of(node, p.key);
    let spent_set = pool_spent(p.key);
    let spent_now = &spent_set;
    let spendable_now: u64 = w
        .iter()
        .flat_map(|x| {
            let hs = hex::encode(&x.script);
            seen_rows(node, p.key)
                .into_iter()
                .filter(move |(op, c)| c["sp"].is_null() && c["s"] == hs.as_str() && !spent_now.contains(op))
                .filter(|(_, c)| !(c["cb"] == true && c["h"].as_u64().unwrap_or(0) as u32 + p.coinbase_maturity > tip_now))
                .map(|(_, c)| c["v"].as_u64().unwrap_or(0))
                .collect::<Vec<_>>()
        })
        .sum();
    let coins_n = seen_rows(node, p.key).iter().filter(|(_, c)| c["sp"].is_null()).count();
    let top = tips.iter().max().copied().unwrap_or(tip).max(tip);
    let scan = run.scan.lock().unwrap().clone();
    let arc = crate::arcborrow::is(p);
    let stages = vec![
        json!({"name": "Source", "detail": format!("borrowed from {} lender{} over the arcade mesh ({})", lenders_v.len(), if lenders_v.len() == 1 { "" } else { "s" }, if arc { "arcades that have it installed" } else { "their Core node" }), "pct": 100.0, "info": true}),
        json!({"name": "Headers", "detail": if arc { format!("every header checked from block 0 by the chain's rules; blocks from block {} on, each checked against them, not stored", st["floor"]) } else { format!("from block {} (the floor), each block checked as it arrives, not stored", st["floor"]) }, "pct": if top == 0 { 0.0 } else { (tip as f64 * 100.0 / top as f64).min(100.0) }, "at": tip, "of": top}),
        json!({"name": "Your coins", "detail": if scan.is_empty() { "older coins: coin scan waiting".to_string() } else { scan.clone() }, "pct": if st["scan"].is_object() { 100.0 } else { 0.0 }, "info": true}),
    ];
    Some(json!({"key": p.key, "name": p.name, "installed": false, "borrowed": true, "home": false, "mode": "borrowed", "indexes": [],
                "state": run.state.lock().unwrap().clone(), "overall": if top == 0 { 0.0 } else { (tip as f64 * 100.0 / top as f64).min(100.0) },
                "stages": stages, "tip": tip, "floor": st["floor"], "trust": t["trust"], "trust_note": t["note"], "trust_hosts": t["hosts"], "lenders": lenders_v, "mismatch": mismatch, "scan": scan,
                // Not known now: null with the why (crate::balknown), never a 0.
                "balance": known.figure(Some(bal)), "spendable": known.figure(Some(spendable_now)),
                "known": known.known(), "unknown_code": known.unknown.as_ref().map(|u| u.0), "unknown_why": known.unknown.as_ref().map(|u| u.1.clone()),
                "as_of": known.as_of, "behind_by": known.fields().get("behind_by").cloned(),
                "balance_counts": "confirmed coins not yet spent in a block; waiting (mempool) transactions are not counted",
                "spendable_counts": "confirmed, mature coins less those waiting transactions spend; waiting change not counted",
                "source": if crate::arcsvc::defined().is_some_and(|d| d.chain_no == p.chain_no) && crate::arcsvc::runs(p) { "borrowed (installed copy catching up)" } else { "borrowed" },
                "coins": coins_n, "addresses": w.len(), "unit": crate::explorer::unit(p), "decimals": 8}))
}

/// borrow.status: the switches and every borrowed chain.
pub fn status_all(node: &Node) -> Value {
    let c = cfg(node);
    let installed: BTreeSet<String> = node.extra.lock().unwrap().keys().cloned().collect();
    // Every chain alike, the home chain included (Martin 2026-11-20): it has its Borrow switch too (manage() already
    // honors it; borrowing it off on an arcade that hasn't installed it leaves that arcade without its home chain).
    let chains: Vec<Value> = crate::chains::all()
        .map(|p| {
            let home = p.chain_no == node.params.chain_no;
            let mut v = status(node, p.key).unwrap_or_else(|| json!({"key": p.key, "name": p.name, "borrowed": false}));
            v["on"] = json!(chain_on(&c, p.key));
            v["installed"] = json!(installed.contains(p.key) || crate::arcsvc::runs(p) || (home && crate::homeinst::installed()));
            v["home"] = json!(home);
            v["alone"] = json!(trusted_alone(node, p.key));
            v["lendable"] = json!(!node.cr_offerers(p.key).is_empty());
            v
        })
        .collect();
    json!({"on": c["on"] != false, "off": c["off"], "chains": chains})
}

// ---------------- explorer ----------------

/// Explorer views of a borrowed chain, fetched from a lender on demand and checked.
pub fn explorer(node: &Node, cmd: &str, req: &Value, p: &'static ChainParams) -> Option<R> {
    let s = |k: &str| req[k].as_str().map(String::from);
    Some(match cmd {
        "explorer.summary" => x_summary(node, p),
        "explorer.blocks" => {
            let tip = tip_of(node, p.key);
            let before = req["before"].as_u64().map(|b| b as u32).unwrap_or(tip + 1);
            Ok(json!(x_rows(node, p, before, req["n"].as_u64().unwrap_or(20).clamp(1, 100) as u32)))
        }
        "explorer.block" => s("id").ok_or("give a height or block hash".to_string()).and_then(|id| x_block(node, p, &id)),
        "explorer.tx" => s("txid").ok_or("give a txid".to_string()).and_then(|id| x_tx(node, p, &id)),
        "explorer.address" => s("address").ok_or("give an address".to_string()).and_then(|a| x_addr(node, p, &a)),
        "explorer.mempool" => x_mempool(node, p),
        "explorer.search" => return None,
        _ => Err(format!("{} is borrowed (not installed): blocks, transactions and your own addresses are looked up from lenders; install it in Chains & Coins for the rest", p.name)),
    })
}

/// The borrowed copy's tip (height, hash when its header is held): what an answer from it was counted against.
pub fn tip_pin(node: &Node, p: &ChainParams) -> (u32, Option<String>) {
    let t = tip_of(node, p.key);
    (t, stored_header(node, p, t).map(|x| x.0.to_hex()))
}

fn x_rows(node: &Node, p: &ChainParams, before: u32, n: u32) -> Vec<Value> {
    let floor = state(node, p.key).and_then(|s| s["floor"].as_u64()).unwrap_or(0) as u32;
    (floor..before).rev().take(n as usize).filter_map(|h| stored_header(node, p, h).map(|(hash, hd)| json!({"height": h, "hash": hash.to_hex(), "time": hd.time, "txs": null, "inscriptions": null}))).collect()
}

fn x_summary(node: &Node, p: &'static ChainParams) -> R {
    let st = state(node, p.key).unwrap_or(json!({}));
    let tip = st["tip"].as_u64().unwrap_or(0) as u32;
    let pool = call_any(node, p, json!([["getmempoolinfo", []]])).ok().and_then(|(_, a)| r(&a[0]).ok().cloned()).unwrap_or(Value::Null);
    Ok(json!({"chain": p.key, "name": p.name, "unit": crate::explorer::unit(p), "indexes": [], "tip": tip, "tip_time": st["tip_time"],
              "mempool": {"count": pool["size"], "bytes": pool["bytes"]}, "blocks": x_rows(node, p, tip + 1, 8),
              "links": node.links.lock().unwrap().len(), "borrowed": true, "floor": st["floor"]}))
}

fn x_block(node: &Node, p: &'static ChainParams, id: &str) -> R {
    let hash = if id.len() == 64 {
        Hash256::from_hex(id).map_err(e)?
    } else {
        let h: u32 = id.trim().replace(',', "").parse().map_err(|_| format!("{id} is not a height or block hash"))?;
        match stored_header(node, p, h) {
            Some((x, _)) => x,
            None => hash_at(node, p, None, h)?,
        }
    };
    // (A block that isn't on the chain followed here is shown too, as such.)
    let (b, height, addr) = fetch_lent(node, p, &hash)?;
    let tip = tip_of(node, p.key);
    let next = call(node, &addr, p, json!([["getblockhash", [height + 1]]])).ok().and_then(|a| r(&a[0]).ok().and_then(|v| v.as_str().map(String::from)));
    let txs: Vec<Value> = b.txs.iter().take(500).map(|tx| json!({"txid": tx.txid.to_hex(), "coinbase": tx.is_coinbase(), "inputs": tx.inputs.len(), "outputs": tx.outputs.len(),
        "out": tx.outputs.iter().map(|o| o.value).sum::<u64>(), "size": tx.raw.len(), "inscription": false})).collect();
    let stands = stand(node, p, height, &hash);
    let best = stands != Stand::No;
    Ok(json!({"height": height, "hash": hash.to_hex(), "prev": b.header.prev.to_hex(), "next": next, "time": b.header.time, "bits": format!("{:08x}", b.header.bits),
              "nonce": b.header.nonce, "version": b.header.version, "merkle_root": b.header.merkle_root.to_hex(), "best": best,
              "confirmations": if best { tip.max(height).saturating_sub(height) + 1 } else { 0 }, "tx_count": b.txs.len(), "size": b.encode().len(),
              "txs": txs, "inscriptions": null, "unit": crate::explorer::unit(p), "borrowed_from": addr,
              "checked": if crate::arcborrow::is(p) { "checked against the headers this arcade followed from block 0" } else if stands == Stand::Followed { "hash, merkle root and work checked; matches our headers" } else if !best { "hash, merkle root and work checked; not on the chain this arcade follows" } else { "hash, merkle root and work checked (older than our headers: in the best chain on the lender's word)" }}))
}

/// A transaction by txid from a lender: its txid recomputed, its block checked when confirmed.
fn x_tx(node: &Node, p: &'static ChainParams, id: &str) -> R {
    let txid = Hash256::from_hex(id.trim()).map_err(|_| format!("{id} is not a txid"))?;
    let (addr, a) = call_any(node, p, json!([["getrawtransaction", [txid.to_hex(), 1]]]))?;
    let v = r(&a[0]).map_err(|x| format!("no transaction {id} on {} ({x})", p.name))?.clone();
    let raw = hex::decode(v["hex"].as_str().ok_or("the lender sent no raw transaction")?).map_err(e)?;
    let t = Tx::parse_with(&raw, &p.format).map_err(e)?;
    if t.txid != txid {
        return Err("the lender sent another transaction".into());
    }
    let mut height = None;
    if let Some(bh) = v["blockhash"].as_str().and_then(|s| Hash256::from_hex(s).ok()) {
        let (b, h, _) = fetch_lent(node, p, &bh)?;
        if !b.txs.iter().any(|x| x.txid == txid) {
            return Err("the lender's block does not hold that transaction".into());
        }
        // In a block that isn't on the chain followed here (or not yet): it waits.
        height = (stand(node, p, h, &bh) != Stand::No).then_some(h);
    }
    // Inputs: previous transactions (txids checked), outputs: gettxout for spent or not.
    let mut calls: Vec<Value> = Vec::new();
    if !t.is_coinbase() {
        for i in t.inputs.iter().take(100) {
            calls.push(json!(["getrawtransaction", [i.prevout.txid.to_hex(), 0]]));
        }
    }
    let n_in = calls.len();
    for k in 0..t.outputs.len().min(100) {
        calls.push(json!(["gettxout", [txid.to_hex(), k]]));
    }
    let ans = if calls.is_empty() { vec![] } else { call(node, &addr, p, json!(calls))? };
    let mut total_in = 0u64;
    let inputs: Vec<Value> = t.inputs.iter().enumerate().map(|(k, i)| {
        if t.is_coinbase() {
            return json!({"coinbase": true});
        }
        let prev = ans.get(k).filter(|_| k < n_in).and_then(|x| r(x).ok()).and_then(|x| x.as_str()).and_then(|s| hex::decode(s).ok()).and_then(|b| Tx::parse_with(&b, &p.format).ok()).filter(|pt| pt.txid == i.prevout.txid);
        let o = prev.as_ref().and_then(|pt| pt.outputs.get(i.prevout.vout as usize));
        total_in += o.map(|o| o.value).unwrap_or(0);
        let a = o.and_then(|o| arcade_ledger::address::wallet_address_of(&o.script_pubkey, p));
        json!({"txid": i.prevout.txid.to_hex(), "vout": i.prevout.vout, "value": o.map(|o| o.value), "address": a, "tag": null})
    }).collect();
    let outputs: Vec<Value> = t.outputs.iter().enumerate().map(|(k, o)| {
        let a = arcade_ledger::address::wallet_address_of(&o.script_pubkey, p);
        let unspent = ans.get(n_in + k).and_then(|x| r(x).ok()).map(|x| !x.is_null());
        let ours = coin(node, p, &OutPoint { txid, vout: k as u32 });
        let spent_by = ours.as_ref().and_then(|c| c["sp"].as_str().map(|s| json!({"txid": s, "vin": c["vin"]})))
            .or_else(|| (unspent == Some(false) && o.script_pubkey.first() != Some(&0x6a)).then(|| json!({"txid": null, "note": "spent (the lender says)"})));
        json!({"vout": k, "value": o.value, "address": a, "tag": null, "op_return": o.script_pubkey.first() == Some(&0x6a), "spent_by": spent_by, "inscriptions": []})
    }).collect();
    let out: u64 = t.outputs.iter().map(|o| o.value).sum();
    let tip = tip_of(node, p.key);
    Ok(json!({"txid": txid.to_hex(), "height": height, "confirmations": height.map(|h| tip.max(h).saturating_sub(h) + 1).unwrap_or(0),
              "coinbase": t.is_coinbase(), "size": t.raw.len(), "rbf": t.inputs.iter().any(|i| i.sequence < 0xffff_fffe),
              "fee": if t.is_coinbase() || inputs.iter().any(|i| i["value"].is_null()) { None } else { Some(total_in.saturating_sub(out)) }, "in": total_in, "out": out,
              "inputs": inputs, "outputs": outputs, "genesis": null, "unit": crate::explorer::unit(p), "borrowed_from": addr}))
}

fn x_addr(node: &Node, p: &'static ChainParams, a: &str) -> R {
    let a = a.trim();
    let script = script_for_address(p, a).ok_or_else(|| format!("{a} is not a {} address", p.name))?;
    let mut v = json!({"address": a, "tag": null, "unit": crate::explorer::unit(p)});
    if !watched(node, p).iter().any(|w| w.script == script) {
        // Any other address: its unspent coins from a lender's address index, each checked.
        return match lender_coins(node, p, &[a.to_string()]) {
            Ok(coins) => {
                let mut hist: Vec<Value> = coins.iter().map(|c| json!({"height": c.height, "txid": c.op.txid.to_hex(), "received": c.value, "sent": 0})).collect();
                hist.sort_by_key(|h| std::cmp::Reverse(h["height"].as_u64().unwrap_or(0)));
                v["balance"] = json!(coins.iter().map(|c| c.value).sum::<u64>());
                v["tx_count"] = json!(hist.len());
                v["history"] = json!(hist.into_iter().take(50).collect::<Vec<_>>());
                v["note"] = json!(format!("{} is borrowed here: this address's unspent coins from a lender's address index, each checked against its block (spent coins are not listed).", p.name));
                Ok(v)
            }
            Err(why) => {
                // No balance key: an arcade keeping the Addresses index is asked (crate::explorer), else it shows as not
                // known with this why, never a 0.
                v["note"] = json!(format!("{} is borrowed here and no lender's address index answered for this address ({why}).", p.name));
                v["unknown_code"] = json!("lender");
                v["unknown_why"] = json!(format!("{} is borrowed here and no lender's address index answered for this address ({why})", p.name));
                Ok(v)
            }
        };
    }
    // This wallet's own address, its coins not known now (no lender answering, the coin scan not done): no balance or
    // count (an arcade keeping the index may give them), the history read so far, and why.
    let known = crate::balknown::of_wallet(node, p);
    let hs = hex::encode(&script);
    let rows: Vec<(OutPoint, Value)> = seen_rows(node, p.key).into_iter().filter(|(_, c)| c["s"] == hs.as_str()).collect();
    let mut hist: Vec<Value> = Vec::new();
    for (op, c) in &rows {
        hist.push(json!({"height": c["h"], "txid": op.txid.to_hex(), "received": c["v"], "sent": 0}));
        if let Some(sp) = c["sp"].as_str() {
            hist.push(json!({"height": c["sh"], "txid": sp, "received": 0, "sent": c["v"]}));
        }
    }
    hist.sort_by_key(|h| std::cmp::Reverse(h["height"].as_u64().unwrap_or(0)));
    if known.known() {
        v["balance"] = json!(rows.iter().filter(|(_, c)| c["sp"].is_null()).map(|(_, c)| c["v"].as_u64().unwrap_or(0)).sum::<u64>());
        v["tx_count"] = json!(hist.len());
    } else if let Some((code, why)) = &known.unknown {
        v["unknown_code"] = json!(code);
        v["unknown_why"] = json!(why);
    }
    v["history"] = json!(hist.into_iter().take(50).collect::<Vec<_>>());
    v["note"] = json!(format!("Borrowed: coins from block {} on as they arrive, older ones from a lender's coin scan (each checked).", state(node, p.key).map(|s| s["floor"].clone()).unwrap_or(Value::Null)));
    Ok(v)
}

/// The whole mempool, from a lender's Core (getrawmempool, verbose): newest first, up to
/// 500, with ours (pushed to us in full) first.
fn x_mempool(node: &Node, p: &'static ChainParams) -> R {
    let pool: Vec<(Hash256, Vec<u8>, u64)> = ST.pool.lock().unwrap().get(p.key).map(|m| m.iter().map(|(k, v)| (*k, v.0.clone(), v.1)).collect()).unwrap_or_default();
    let mut txs: Vec<Value> = pool.iter().filter_map(|(_, raw, seen)| Tx::parse_with(raw, &p.format).ok().map(|t| json!({"txid": t.txid.to_hex(), "seen": seen, "size": t.raw.len(),
        "out": t.outputs.iter().map(|o| o.value).sum::<u64>(), "rbf": t.inputs.iter().any(|i| i.sequence < 0xffff_fffe), "kind": "payment", "mine": true}))).collect();
    let ans = call_any(node, p, json!([["getmempoolinfo", []], ["getrawmempool", [true]]])).ok();
    let info = ans.as_ref().and_then(|(_, a)| r(&a[0]).ok().cloned()).unwrap_or(Value::Null);
    let mut whole: Vec<Value> = ans.as_ref().and_then(|(_, a)| r(&a[1]).ok().cloned()).and_then(|v| v.as_object().cloned()).map(|m| {
        m.into_iter().map(|(txid, e)| {
            let fee = e["fees"]["base"].as_f64().or_else(|| e["fee"].as_f64()).map(|f| (f * 1e8).round() as u64);
            json!({"txid": txid, "seen": e["time"], "size": e["vsize"].as_u64().or_else(|| e["size"].as_u64()), "fee": fee, "out": null, "kind": "payment"})
        }).collect()
    }).unwrap_or_default();
    whole.retain(|w| !txs.iter().any(|t| t["txid"] == w["txid"]));
    whole.sort_by_key(|w| std::cmp::Reverse(w["seen"].as_u64().unwrap_or(0)));
    let total = info["size"].as_u64().unwrap_or((txs.len() + whole.len()) as u64);
    txs.extend(whole.into_iter().take(500));
    Ok(json!({"count": total, "txs": txs, "pending_tags": [], "unit": crate::explorer::unit(p), "lender_pool": info,
              "note": "Borrowed: the lender's whole mempool (newest 500 shown)."}))
}

/// The borrow state line of a chain being borrowed ("Borrowed · at block …").
pub fn state_text(key: &str) -> Option<String> {
    ST.runs.lock().unwrap().get(key).map(|r| r.state.lock().unwrap().clone())
}

// ---------------- Core RPC for programs on this computer ----------------
//
// A program written for a coin node (a publisher, a bank) asks V1.0 at POST /chain/<key>. On an
// installed chain crate::rpc::call_on answers from the chain kept here; on a borrowed one these
// answers come from the lenders, checked where they can be. Nothing is watched for the program:
// an address's coins come from a lender's address index (arcade_coinscan, which arcades with the
// chain installed answer for any address at once), each coin checked against its block (that
// output, that script, that value) and its unspent status asked of the lender (gettxout, its
// mempool included), as borrowing does for this wallet's own older coins.

/// Coins already checked against their blocks: (chain, coin) -> (value, script, height).
static CHECKED: LazyLock<Mutex<HashMap<(String, OutPoint), CheckedCoin>>> = LazyLock::new(Default::default);
/// (value, script, height, the id of the block it was found in, whether one lender host's word is all that block has)
type CheckedCoin = (u64, Vec<u8>, u32, Hash256, bool);
const CHECKED_MAX: usize = 20_000;
/// New coins one listunspent answer checks at most (each block height fetched and checked once).
const RPC_MAX_COINS: usize = 500;

fn rpc_err(code: i64, m: impl Into<String>) -> (i64, String) {
    (code, m.into())
}

/// Core's JSON-RPC on a borrowed chain (http.rs core_rpc, for this computer only).
pub fn core_call(node: &Node, p: &'static ChainParams, method: &str, params: &[Value]) -> crate::rpc::RpcResult {
    let param = |i: usize| params.get(i).cloned().unwrap_or(Value::Null);
    let txid_param = |v: &Value| v.as_str().and_then(|s| Hash256::from_hex(s).ok()).ok_or_else(|| rpc_err(-8, "txid must be 64 hex characters"));
    // Answered here, with nothing from a lender.
    match method {
        "validateaddress" => {
            let a = param(0).as_str().unwrap_or("").to_string();
            return Ok(match script_for_address(p, &a) {
                // Watch-only for every address, as on an installed chain: a lender's address index
                // answers for any of them, so importaddress is never needed (but is accepted).
                Some(sc) => json!({"isvalid": true, "address": a, "scriptPubKey": hex::encode(&sc), "ismine": false,
                                   "iswatchonly": true, "isscript": sc.first() == Some(&0xa9)}),
                None => json!({"isvalid": false}),
            });
        }
        "importaddress" => {
            script_for_address(p, param(0).as_str().unwrap_or("")).ok_or_else(|| rpc_err(-5, "Invalid address"))?;
            return Ok(Value::Null);
        }
        "decoderawtransaction" => {
            let raw = param(0).as_str().and_then(|s| hex::decode(s).ok()).ok_or_else(|| rpc_err(-22, "TX decode failed"))?;
            let t = Tx::parse_with(&raw, &p.format).map_err(|_| rpc_err(-22, "TX decode failed"))?;
            return Ok(crate::rpc::tx_json(p, &t));
        }
        // Nothing is watched for a program on a borrowed chain: no wallet history to list.
        "listtransactions" => return Ok(json!([])),
        _ => {}
    }
    let st = state(node, p.key).ok_or_else(|| rpc_err(-28, format!("{} is borrowed and has not started yet", p.name)))?;
    let tip = st["tip"].as_u64().unwrap_or(0) as u32;
    match method {
        "getblockcount" => Ok(json!(tip)),
        "getbestblockhash" => Ok(st["tip_hash"].clone()),
        "getblockchaininfo" => Ok(json!({"chain": if p.net.ends_with("test") { "test" } else { "main" }, "blocks": tip, "headers": tip,
                                          "bestblockhash": st["tip_hash"], "initialblockdownload": false, "pruned": true, "borrowed": true})),
        "sendrawtransaction" => {
            let raw = param(0).as_str().and_then(|s| hex::decode(s).ok()).ok_or_else(|| rpc_err(-22, "TX decode failed"))?;
            let tx = Tx::parse_with(&raw, &p.format).map_err(|_| rpc_err(-22, "TX decode failed"))?;
            broadcast_tx(node, p, &tx).map(|_| json!(tx.txid.to_hex())).map_err(|(why, _)| rpc_err(-26, why))
        }
        "gettxout" => {
            let txid = txid_param(&param(0))?;
            let n = param(1).as_u64().ok_or_else(|| rpc_err(-8, "n must be a number"))?;
            let mempool = param(2) != Value::Bool(false);
            if mempool && pool_spent(p.key).contains(&OutPoint { txid, vout: n as u32 }) {
                return Ok(Value::Null);
            }
            // Unspent status is the lender's word, as borrowing takes it (said so: checked false).
            let (_, a) = call_any(node, p, json!([["gettxout", [txid.to_hex(), n, mempool]]])).map_err(|x| rpc_err(-1, x))?;
            let mut v = r(&a[0]).cloned().map_err(|x| rpc_err(-1, x))?;
            if v.is_object() {
                v["checked"] = json!(false);
                v["from"] = json!("lender");
            }
            Ok(v)
        }
        "getrawtransaction" => {
            let txid = txid_param(&param(0))?;
            let verbose = match param(1) {
                Value::Bool(b) => b,
                v => v.as_i64().unwrap_or(0) != 0,
            };
            raw_tx_json(node, p, &txid, verbose, tip)
        }
        "listunspent" => unspent(node, p, tip, &param(0), &param(1), &param(2)),
        _ => Err(rpc_err(-32601, format!("Method not found: {method} ({} is borrowed here: getblockcount, getbestblockhash, getblockchaininfo, getrawtransaction, gettxout, listunspent, sendrawtransaction, decoderawtransaction, validateaddress, importaddress)", p.name))),
    }
}

/// getrawtransaction on a borrowed chain: the lender's copy, checked against its txid; where it
/// was mined checked against the headers kept here when its block is one of them. A transaction
/// sent from here that no lender returns yet is answered from the waiting ones (0 confirmations).
fn raw_tx_json(node: &Node, p: &'static ChainParams, txid: &Hash256, verbose: bool, tip: u32) -> crate::rpc::RpcResult {
    let pooled = || ST.pool.lock().unwrap().get(p.key).and_then(|m| m.get(txid).map(|v| v.0.clone()));
    let asked = call_any(node, p, json!([["getrawtransaction", [txid.to_hex(), if verbose { 1 } else { 0 }]]]))
        .and_then(|(_, a)| r(&a[0]).cloned());
    let (raw, lender) = match asked {
        Ok(v) => {
            let hx = if verbose { v["hex"].as_str() } else { v.as_str() };
            (hex::decode(hx.unwrap_or("")).map_err(|_| rpc_err(-1, "the lender's transaction is not hex"))?, Some(v))
        }
        Err(why) => (pooled().ok_or_else(|| rpc_err(-5, format!("No such mempool or blockchain transaction ({why})")))?, None),
    };
    let tx = Tx::parse_with(&raw, &p.format).map_err(|x| rpc_err(-22, x.to_string()))?;
    if tx.txid != *txid {
        return Err(rpc_err(-1, "the lender's transaction has another txid"));
    }
    if !verbose {
        return Ok(json!(hex::encode(&tx.raw)));
    }
    let mut v = crate::rpc::tx_json(p, &tx);
    let said = lender.as_ref().map(|l| (l["confirmations"].as_u64().unwrap_or(0), l["blockhash"].as_str().unwrap_or("").to_string()));
    // Where the answer comes from (for a program that must not act on a lender's word alone, a
    // swap checking a lock): checked = in a block this arcade checked by proof of work itself, on
    // its own header chain, with the transaction found in that block.
    v["confirmations"] = json!(0);
    v["checked"] = json!(false);
    v["from"] = json!("lender");
    if let Some((conf, bh)) = said.filter(|(c, _)| *c > 0) {
        v["blockhash"] = json!(bh);
        v["confirmations"] = json!(conf);
        // The lender's tip may be a block or two from ours: look for its block among our headers near there.
        let near = (tip + 1).saturating_sub(conf as u32);
        for h in near.saturating_sub(3)..=near + 3 {
            let Some((hash, hdr)) = stored_header(node, p, h) else { continue };
            if hash.to_hex() != bh {
                continue;
            }
            v["height"] = json!(h);
            v["confirmations"] = json!(tip.saturating_sub(h) + 1);
            v["time"] = json!(hdr.time);
            v["blocktime"] = json!(hdr.time);
            // The block itself, checked against our header for it (merkle root, work): is the transaction in it?
            if let Ok((b, bh_height, _)) = fetch_checked(node, p, &hash) {
                if bh_height == h && b.txs.iter().any(|t| t.txid == *txid) {
                    v["checked"] = json!(true);
                    v["from"] = json!("borrowed (checked blocks)");
                }
            }
            break;
        }
    }
    Ok(v)
}

/// A coin a lender's address index named, checked against its block and unspent at the lender
/// (its mempool included) when asked.
pub struct LentCoin {
    pub op: OutPoint,
    pub value: u64,
    pub height: u32,
    pub address: String,
    pub script: Vec<u8>,
    /// A coinbase output (as the lender says), and its confirmations by the chain followed here.
    pub coinbase: bool,
    pub confirmations: u32,
}

/// The unspent coins of these addresses on a borrowed chain (or one still catching up), from a
/// lender's address index: each coin checked against its block once (that output, that script,
/// that value), then asked of the lender whether it is still unspent. Coins spent by a
/// transaction sent from here are left out. At most RPC_MAX_COINS new coins are checked per
/// call (the largest first); a lender names at most 5,000 per address (the oldest).
pub fn lender_coins(node: &Node, p: &'static ChainParams, addrs: &[String]) -> Result<Vec<LentCoin>, String> {
    lender_coins_of(node, p, addrs, false)
}

/// lender_coins with zero-value coins too (DigiDollar coins, crate::ddsvc): a lender named a wallet's DigiDollar coin
/// every time and it was dropped as worth 0 satoshis, so the wallet showed $0 (2026-11-20).
pub fn lender_dd_coins(node: &Node, p: &'static ChainParams, addrs: &[String]) -> Result<Vec<LentCoin>, String> {
    lender_coins_of(node, p, addrs, true)
}

fn lender_coins_of(node: &Node, p: &'static ChainParams, addrs: &[String], keep_zero: bool) -> Result<Vec<LentCoin>, String> {
    if addrs.len() > SCAN_ADDRESSES * SCAN_PARTS {
        return Err(format!("at most {} addresses on a borrowed chain", SCAN_ADDRESSES * SCAN_PARTS));
    }
    let mut scripts: HashMap<String, Vec<u8>> = HashMap::new();
    for a in addrs {
        let sc = script_for_address(p, a).ok_or_else(|| format!("Invalid address: {a}"))?;
        scripts.insert(a.clone(), sc);
    }
    if addrs.is_empty() {
        return Ok(Vec::new());
    }
    let (lender, found) = scan_any(node, p, addrs, keep_zero)?;
    // Check the coins not checked before against their blocks (the largest first, when there are many).
    let known = |c: &Found| checked_here(node, p, &c.op).is_some();
    let mut fresh: Vec<&Found> = found.iter().filter(|c| c.height > 0 && !known(c)).collect();
    fresh.sort_by_key(|c| std::cmp::Reverse(c.value));
    fresh.truncate(RPC_MAX_COINS);
    // The blocks this lender names for them, and which of those are on the chain followed here: a coin in another block
    // is left out (one in a block that only just came is there a moment later).
    let heights: Vec<u32> = fresh.iter().map(|c| c.height).collect::<BTreeSet<_>>().into_iter().collect();
    let ids: Vec<(u32, Hash256)> = heights.iter().map(|h| hash_at(node, p, Some(&lender), *h).map(|id| (*h, id))).collect::<Result<_, _>>()?;
    let stands = stand_all(node, p, &ids);
    let one_host: HashSet<u32> = ids.iter().zip(&stands).filter(|(_, s)| **s == Stand::OneHost).map(|(x, _)| x.0).collect();
    let ids: HashMap<u32, Hash256> = ids.iter().zip(stands).filter(|(_, s)| *s != Stand::No).map(|(x, _)| *x).collect();
    let mut blocks: HashMap<u32, Block> = HashMap::new();
    for c in fresh {
        let Some(bh) = ids.get(&c.height).copied() else { continue };
        if !blocks.contains_key(&c.height) {
            if blocks.len() >= 50 {
                blocks.clear();
            }
            let (b, h, _) = fetch_checked(node, p, &bh)?;
            if h != c.height {
                continue;
            }
            blocks.insert(c.height, b);
        }
        let b = &blocks[&c.height];
        let Some(o) = b.txs.iter().find(|t| t.txid == c.op.txid).and_then(|t| t.outputs.get(c.op.vout as usize)) else { continue };
        if Some(&o.script_pubkey) != scripts.get(&c.address) || o.value != c.value {
            let _ = node.app.event("borrow", &format!("{}: a coin a lender named does not match its block {}", p.name, c.height));
            continue;
        }
        let mut m = CHECKED.lock().unwrap();
        if m.len() >= CHECKED_MAX {
            m.clear();
        }
        m.insert((p.key.to_string(), c.op), (o.value, o.script_pubkey.clone(), c.height, ids[&c.height], one_host.contains(&c.height)));
    }
    let spent = pool_spent(p.key);
    let checked: Vec<(&Found, u32)> = found
        .iter()
        .filter(|c| !spent.contains(&c.op))
        .filter_map(|c| checked_here(node, p, &c.op).map(|x| (c, x.2)))
        .collect();
    let mut out = Vec::new();
    let tip = tip_of(node, p.key);
    // Unspent now (the lender's mempool included), in batches.
    for part in checked.chunks(200) {
        let calls: Vec<Value> = part.iter().map(|(c, _)| json!(["gettxout", [c.op.txid.to_hex(), c.op.vout, true]])).collect();
        let answers = call(node, &lender, p, json!(calls))?;
        for ((c, h), o) in part.iter().zip(answers.iter()) {
            if r(o).map(|v| v.is_null()).unwrap_or(true) {
                continue;
            }
            let coinbase = r(o).map(|v| v["coinbase"] == true).unwrap_or(false);
            let confirmations = (tip + 1).saturating_sub(*h);
            out.push(LentCoin { op: c.op, value: c.value, height: *h, address: c.address.clone(), script: scripts[&c.address].clone(), coinbase, confirmations });
        }
    }
    Ok(out)
}

/// Outputs of transactions sent from here (still waiting) that pay `script` and that no other
/// waiting transaction spends: (coin, value, replaceable).
pub fn waiting_to(p: &ChainParams, script: &[u8]) -> Vec<(OutPoint, u64, bool)> {
    let spent = pool_spent(p.key);
    let pool: Vec<Vec<u8>> = ST.pool.lock().unwrap().get(p.key).map(|m| m.values().map(|v| v.0.clone()).collect()).unwrap_or_default();
    let mut out = Vec::new();
    for raw in pool {
        let Ok(t) = Tx::parse_with(&raw, &p.format) else { continue };
        let rbf = t.inputs.iter().any(|i| i.sequence < 0xffff_fffe);
        for (vout, o) in t.outputs.iter().enumerate() {
            let op = OutPoint { txid: t.txid, vout: vout as u32 };
            if o.script_pubkey == script && !spent.contains(&op) {
                out.push((op, o.value, rbf));
            }
        }
    }
    out
}

/// Coins spent by transactions sent from here that are still waiting.
pub fn waiting_spent(key: &str) -> HashSet<OutPoint> {
    pool_spent(key)
}

// ---------------- building on a borrowed chain (borrowed = installed, batch 6) ----------------

/// This wallet's coins of one script on a borrowed chain, for a transaction built and signed here: the coins a
/// lender's address index names (each checked against its block, then asked whether it is still unspent), the coins
/// this arcade follows itself (from the borrow floor on), and the change of its own transactions still waiting. None
/// is spent by a waiting transaction sent from here, and no coinbase is spent before it matures. Coins carrying an
/// inscription are the caller's to leave out (crate::ordsafe::keep_free).
pub fn own_coins(node: &Node, p: &'static ChainParams, script: &[u8]) -> Vec<Utxo> {
    let mut out = spendable(node, p, script);
    let Some(a) = arcade_ledger::address::wallet_address_of(script, p) else { return out };
    // (No lender with an address index answering: the coins followed here are all there is.)
    if let Ok(lent) = lender_coins(node, p, &[a]) {
        merge_lent(&mut out, lent, p.coinbase_maturity);
    }
    out
}

/// A coin found in its block before, while that block is still on the chain followed here.
fn checked_here(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<CheckedCoin> {
    CHECKED.lock().unwrap().get(&(p.key.to_string(), *op)).cloned().filter(|c| still_there(node, p, c.2, &c.3))
}

/// Whether a block that stood on the chain followed here does so still: another one at its height, or none any more
/// (taken back in a reorg), says no.
fn still_there(node: &Node, p: &ChainParams, height: u32, id: &Hash256) -> bool {
    if crate::arcborrow::is(p) {
        return crate::arcborrow::id_at(node, p, height as u64).is_none_or(|x| x == *id);
    }
    match header_id(node, p, height) {
        Some(x) => x == *id,
        None => height <= tip_of(node, p.key),
    }
}

/// Lender coins into `out` (the coins followed here): each once, and a coinbase only once it is mature.
fn merge_lent(out: &mut Vec<Utxo>, lent: Vec<LentCoin>, maturity: u32) {
    for c in lent {
        if c.coinbase && c.confirmations < maturity {
            continue;
        }
        if !out.iter().any(|u| u.outpoint == c.op) {
            out.push(Utxo { outpoint: c.op, value: c.value, script: c.script });
        }
    }
}

/// One coin on a borrowed chain, unspent now: (script, value, height; 0 while its transaction waits). Its output read
/// from the transaction a lender sends (checked against its txid) and, once mined, from the block the lender names
/// (checked against our headers, the transaction found in it); then asked whether it is still unspent. A coin spent
/// by a transaction waiting here is not unspent; a waiting output of one is (it is our own).
pub fn checked_coin(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<(Vec<u8>, u64, u32)> {
    if pool_spent(p.key).contains(op) {
        return None;
    }
    if let Some(o) = pool_txs(p).into_iter().find(|t| t.txid == op.txid).and_then(|t| t.outputs.get(op.vout as usize).cloned()) {
        return Some((o.script_pubkey, o.value, 0));
    }
    let (lender, script, value, height) = match checked_here(node, p, op) {
        Some((value, script, height, ..)) => (None, script, value, height),
        None => {
            let (addr, a) = call_any(node, p, json!([["getrawtransaction", [op.txid.to_hex(), 1]]])).ok()?;
            let v = r(&a[0]).ok()?.clone();
            let tx = Tx::parse_with(&hex::decode(v["hex"].as_str()?).ok()?, &p.format).ok()?;
            if tx.txid != op.txid {
                return None;
            }
            let o = tx.outputs.get(op.vout as usize)?.clone();
            let height = match v["blockhash"].as_str().and_then(|s| Hash256::from_hex(s).ok()) {
                Some(bh) => {
                    let (b, h, _) = fetch_checked(node, p, &bh).ok()?;
                    let st = stand(node, p, h, &bh);
                    if !b.txs.iter().any(|t| t.txid == op.txid) || st == Stand::No {
                        return None;
                    }
                    let mut m = CHECKED.lock().unwrap();
                    if m.len() >= CHECKED_MAX {
                        m.clear();
                    }
                    m.insert((p.key.to_string(), *op), (o.value, o.script_pubkey.clone(), h, bh, st == Stand::OneHost));
                    h
                }
                None => 0,
            };
            (Some(addr), o.script_pubkey, o.value, height)
        }
    };
    let ask = json!([["gettxout", [op.txid.to_hex(), op.vout, true]]]);
    let a = match lender {
        Some(addr) => call(node, &addr, p, ask).ok()?,
        None => call_any(node, p, ask).ok()?.1,
    };
    r(a.first()?).ok().filter(|v| !v.is_null())?;
    Some((script, value, height))
}

/// Which of `ops` are unspent now on a borrowed chain, as one lender says (its mempool included): gettxout in batches.
/// Coins spent by a transaction waiting here are not. What a send reads for coins whose values it doesn't take from
/// the lender (a prize pool's lots: their values are in the pool's record, and the network checks the claim).
pub fn unspent_of(node: &Node, p: &ChainParams, ops: &[OutPoint]) -> Result<HashSet<OutPoint>, String> {
    let spent = pool_spent(p.key);
    let ask: Vec<&OutPoint> = ops.iter().filter(|o| !spent.contains(o)).collect();
    let mut out = HashSet::new();
    let mut lender: Option<String> = None;
    for part in ask.chunks(200) {
        let calls = json!(part.iter().map(|o| json!(["gettxout", [o.txid.to_hex(), o.vout, true]])).collect::<Vec<_>>());
        let a = match &lender {
            Some(l) => call(node, l, p, calls)?,
            None => {
                let (l, a) = call_any(node, p, calls)?;
                lender = Some(l);
                a
            }
        };
        for (o, x) in part.iter().zip(a.iter()) {
            if r(x).is_ok_and(|v| !v.is_null()) {
                out.insert(**o);
            }
        }
    }
    Ok(out)
}

/// Txids found in a checked block, by chain: (height, the block's id).
static MINED: LazyLock<Mutex<HashMap<(String, Hash256), (u32, Hash256)>>> = LazyLock::new(Default::default);

/// The block a transaction is in, and how that block stands on the chain followed here (never `Stand::No`). A lender
/// names the block; it is fetched and checked, the transaction must be in it, and the block must be ours.
fn mined_at(node: &Node, p: &ChainParams, txid: &Hash256) -> Option<(u32, Hash256, Stand)> {
    let k = (p.key.to_string(), *txid);
    let known = MINED.lock().unwrap().get(&k).copied();
    if let Some((h, id)) = known {
        if still_there(node, p, h, &id) {
            return Some((h, id, Stand::Followed));
        }
        MINED.lock().unwrap().remove(&k);
    }
    let (_, a) = call_any(node, p, json!([["getrawtransaction", [txid.to_hex(), 1]]])).ok()?;
    let bh = r(&a[0]).ok().and_then(|v| v["blockhash"].as_str()).and_then(|s| Hash256::from_hex(s).ok())?;
    let (b, h, _) = fetch_checked(node, p, &bh).ok()?;
    if !b.txs.iter().any(|t| t.txid == *txid) {
        return None;
    }
    let st = stand(node, p, h, &bh);
    if matches!(st, Stand::Followed | Stand::Named) {
        let mut m = MINED.lock().unwrap();
        if m.len() >= 10_000 {
            m.clear();
        }
        m.insert(k, (h, bh));
    }
    (st != Stand::No).then_some((h, bh, st))
}

/// How deep a transaction is on a borrowed chain, counted to the tip followed here: 0 while it waits, nobody knows it,
/// or the block a lender names for it isn't on the chain followed here (one lender's word alone is not taken).
pub fn depth(node: &Node, p: &ChainParams, txid: &Hash256) -> u32 {
    match mined_at(node, p, txid) {
        Some((h, _, Stand::Followed | Stand::Named)) => tip_of(node, p.key).max(h) - h + 1,
        _ => 0,
    }
}

/// [`depth`] as it counts for the other side's lock in a swap: [`money_depths`], and a lone lender only when let.
pub fn money_depth(node: &Node, p: &ChainParams, txid: &Hash256) -> u32 {
    match mined_at(node, p, txid) {
        Some((h, _, Stand::Followed | Stand::Named)) => {
            // One arcade's word alone counts only with this person's say (its card: `only_holder`), also when it was not
            // the only one as the swap began.
            let trusted = trusted_alone(node, p.key);
            if !crate::arcborrow::is(p) && !may_rest(&answering(node, p), |l| lender_key(l).is_some_and(|k| trusted.contains(&k))) {
                say_alone(node, p);
                return 0;
            }
            money_depths(node, p, &[h]).get(&h).copied().unwrap_or(0)
        }
        _ => 0,
    }
}

/// Said at most once an hour a chain: why a swap's payment there isn't counted.
fn say_alone(node: &Node, p: &ChainParams) {
    static SAID: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());
    let now = arcade_app::now();
    let mut m = SAID.lock().unwrap();
    if m.get(p.key).is_none_or(|t| now >= t + 3600) {
        m.insert(p.key.to_string(), now);
        drop(m);
        let _ = node.app.event("borrow", &format!("{}: fewer than two arcades hold it now, so a swap's payment on it waits: for another arcade, for you to let the one there vouch alone (borrow.trust), or for {} installed here", p.name, p.name));
    }
}

/// Blocks this deep or deeper aren't asked about one by one: lenders' answers a few blocks under their tips cover them.
const ASK_BACKED: u32 = 12;

/// Confirmations for money of the followed chain's blocks at these heights: only blocks that count ([`counted`]), and
/// for a recent one above the floor, only when another lender host, where there is one, has it too ([`backed`]).
pub fn money_depths(node: &Node, p: &ChainParams, heights: &[u32]) -> HashMap<u32, u32> {
    let all: BTreeSet<u32> = heights.iter().copied().collect();
    if crate::arcborrow::is(p) {
        let tip = tip_of(node, p.key);
        return all.into_iter().map(|h| (h, tip.max(h) - h + 1)).collect();
    }
    let mut out: HashMap<u32, u32> = all.into_iter().map(|h| (h, counted(node, p, h))).collect();
    let floor = state(node, p.key).and_then(|s| s["floor"].as_u64()).unwrap_or(u64::MAX) as u32;
    let ask: Vec<u32> = out.iter().filter(|(h, n)| **h > floor && **n > 0 && **n < ASK_BACKED).map(|(h, _)| *h).collect();
    if !ask.is_empty() {
        let hosts = one_per_host(node, p);
        let named = if hosts.len() >= 2 { named_at(node, p, &hosts, &ask) } else { BTreeMap::new() };
        let count = voices(hosts.iter().map(|x| x.1.as_str()));
        for h in ask {
            let n = out[&h];
            if !header_id(node, p, h).is_some_and(|id| backed(named.get(&h), count, &id, n)) {
                out.insert(h, 0);
            }
        }
    }
    out
}

/// The transaction sent from here, still waiting, that spends `op` on a borrowed chain.
pub fn pool_spender(p: &ChainParams, op: &OutPoint) -> Option<Hash256> {
    waiting_spends(p).into_iter().find(|(_, ops)| ops.contains(op)).map(|(t, _)| t.txid)
}

// ---------------- swaps on a borrowed chain (borrowed = installed, batch 7) ----------------

/// The time of the block at `height` on a borrowed chain, from the headers followed here (None below the floor).
pub fn header_time(node: &Node, p: &ChainParams, height: u32) -> Option<u32> {
    stored_header(node, p, height).map(|(_, h)| h.time)
}

/// What spends `op` on a borrowed chain: None while it is unspent (as a lender says, its mempool included); the
/// spending transaction once it is known; Err while a lender calls it spent but its spender can't be shown yet.
///
/// A transaction this arcade sent and still waits is its own word. Any other spender is named by arcades keeping the
/// chain (explorer.tx's `spent_by`), read from a lender by its txid, and taken only when it really spends `op` and sits
/// in a block checked against the headers followed here ([`depth`]): a swap reads a claim's secret from it, or stops
/// waiting on a refunded lock, so one arcade's word alone never decides it.
pub fn spender_of(node: &Node, p: &'static ChainParams, op: &OutPoint) -> Result<Option<Tx>, String> {
    // This arcade's own waiting spender is the answer only while no block holds another: a transaction sent through
    // the lenders stays in this pool after it lost (a swap's refund that the other side's claim beat), and the claim
    // in a block is what the swap must read. So the lenders are asked for a mined spender first.
    // (One a lender only pushed is not: anybody can lend a chain, and a made-up spend of a swap's lock kept that lock's
    // refund from being sent.)
    let own = waiting_spends(p).into_iter().find(|(_, ops)| ops.contains(op)).map(|(t, _)| t);
    let unspent = match unspent_of(node, p, &[*op]) {
        Ok(u) => u.contains(op),
        Err(_) if own.is_some() => return Ok(own),
        Err(e) => return Err(e),
    };
    if unspent {
        return Ok(own);
    }
    let q = json!({"chain": p.key, "txid": op.txid.to_hex(), "local": true});
    let answers = crate::shares::ask_explorer_each(node, p, "", "explorer.tx", &q, 3, 6000);
    let named = spenders_named(&answers, op.vout);
    for txid in named {
        let Ok(t) = raw_tx(node, p, &txid) else { continue };
        if t.inputs.iter().any(|i| i.prevout == *op) && depth(node, p, &txid) >= 1 {
            return Ok(Some(t));
        }
    }
    if own.is_some() {
        return Ok(own);
    }
    Err(format!("{}:{} is spent at the lenders, but no arcade keeping {} shows its spender in a block yet", op.txid.to_hex(), op.vout, p.name))
}

/// Whether no block spends `op`, as one lender says, what waits in its pool left out (None: no lender answers).
pub fn unspent_in_blocks(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<bool> {
    let (_, a) = call_any(node, p, json!([["gettxout", [op.txid.to_hex(), op.vout, false]]])).ok()?;
    r(a.first()?).ok().map(|v| !v.is_null())
}

/// Transactions other arcades name as spending `op`, each one read and really spending it, on any chain somebody lends:
/// for a swap whose own copy of the chain is behind (crate::swaps). Not proof of anything in a block: only a secret that
/// its hash shows to be right is taken from one.
pub fn told_spenders(node: &Node, p: &'static ChainParams, op: &OutPoint) -> Vec<Tx> {
    let q = json!({"chain": p.key, "txid": op.txid.to_hex(), "local": true});
    let answers = crate::shares::ask_explorer_each(node, p, "", "explorer.tx", &q, 3, 6000);
    spenders_named(&answers, op.vout).into_iter().take(3).filter_map(|id| raw_tx(node, p, &id).ok()).filter(|t| t.inputs.iter().any(|i| i.prevout == *op)).collect()
}

/// The spenders of output `vout` that explorer.tx answers name (`outputs[vout].spent_by.txid`), each once.
fn spenders_named(answers: &[(Value, String)], vout: u32) -> Vec<Hash256> {
    let mut out: Vec<Hash256> = Vec::new();
    for (v, _) in answers {
        let outs = v["outputs"].as_array().or_else(|| v["vout"].as_array());
        let Some(o) = outs.and_then(|a| a.iter().find(|o| o["vout"].as_u64() == Some(vout as u64))) else { continue };
        if let Some(h) = o["spent_by"]["txid"].as_str().and_then(|s| Hash256::from_hex(s).ok()) {
            if !out.contains(&h) {
                out.push(h);
            }
        }
    }
    out
}

/// One output of a transaction on a borrowed chain, spent or not: (script, value). For reading a waiting
/// transaction's inputs (whose sender and values a ledger record needs): a coin followed here, a transaction waiting
/// here, else the transaction a lender sends, checked against its txid (the txid commits to every output).
pub fn prevout(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<(Vec<u8>, u64)> {
    if let Some(c) = coin(node, p, op) {
        if let (Some(s), Some(v)) = (c["s"].as_str().and_then(|s| hex::decode(s).ok()), c["v"].as_u64()) {
            return Some((s, v));
        }
    }
    if let Some((v, s, ..)) = CHECKED.lock().unwrap().get(&(p.key.to_string(), *op)).cloned() {
        return Some((s, v));
    }
    let t = pool_txs(p).into_iter().find(|t| t.txid == op.txid).or_else(|| raw_tx(node, p, &op.txid).ok())?;
    t.outputs.get(op.vout as usize).map(|o| (o.script_pubkey.clone(), o.value))
}

/// The arcades lending `key` that this one is linked to now (node ids), newest tip first: where an arcade that only
/// borrows the ARCADE chain fetches its blobs (crate::arcblob::view).
pub fn linked_lenders(key: &str) -> Vec<String> {
    let Some(node) = NODE.get().and_then(|w| w.upgrade()) else { return Vec::new() };
    node.cr_offerers(key).into_iter().map(|(id, _)| id).filter(|id| crate::crvia::linked(id)).collect()
}

/// The time of the newest block a borrowed chain is followed to (None while it isn't borrowed, or before its first).
pub fn tip_time(key: &str) -> Option<u64> {
    if !is_borrowed(key) {
        return None;
    }
    let node = NODE.get().and_then(|w| w.upgrade())?;
    state(&node, key).and_then(|s| s["tip_time"].as_u64())
}

/// The height a borrowed chain is followed to (None before it starts).
pub fn tip(node: &Node, key: &str) -> Option<u32> {
    state(node, key).and_then(|s| s["tip"].as_u64()).map(|h| h as u32)
}

/// [`tip`] of a borrowed chain while it is followed closely: its newest block is under an hour old, or under twenty blocks'
/// time on a slow chain. None where nothing is followed yet, and where following has stopped or this arcade was away: the
/// chain is further on by then, and arcades that say so are right.
pub fn fresh_tip(node: &Node, key: &str) -> Option<u64> {
    if !is_borrowed(key) {
        return None;
    }
    let st = state(node, key)?;
    let old = arcade_app::now().saturating_sub(st["tip_time"].as_u64()?);
    st["tip"].as_u64().filter(|t| *t > 0 && old < (20 * nominal_block_secs(key)).max(3600))
}

/// What a coin of [`unspent`] in a block rests on. One lenders name different blocks for isn't `safe`.
fn stands_on(node: &Node, p: &ChainParams, v: &mut Value, op: &OutPoint, height: u32, on_ours: bool) {
    v["height"] = json!(height);
    v["checked"] = json!(on_ours);
    v["from"] = json!(if on_ours { "borrowed (checked blocks)" } else { "lender" });
    v["backing"] = backing_name(node, p, op);
    if v["backing"] == "disputed" {
        v["safe"] = json!(false);
    }
}

/// listunspent on a borrowed chain, for the addresses named (a lender's address index answers
/// for any; nothing is watched, so no addresses means none).
fn unspent(node: &Node, p: &'static ChainParams, tip: u32, minconf: &Value, maxconf: &Value, addrs: &Value) -> crate::rpc::RpcResult {
    let minconf = minconf.as_u64().unwrap_or(1);
    let maxconf = maxconf.as_u64().unwrap_or(9_999_999);
    let addrs: Vec<String> = addrs.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    for a in &addrs {
        script_for_address(p, a).ok_or_else(|| rpc_err(-5, format!("Invalid address: {a}")))?;
    }
    let mut out: Vec<Value> = Vec::new();
    let row = |op: &OutPoint, a: &str, sc: &[u8], value: u64, conf: u64, safe: bool| {
        json!({"txid": op.txid.to_hex(), "vout": op.vout, "address": a, "scriptPubKey": hex::encode(sc),
               "amount": value as f64 / 1e8, "confirmations": conf, "spendable": false, "solvable": false, "safe": safe})
    };
    if maxconf >= 1 && !addrs.is_empty() {
        let floor = state(node, p.key).and_then(|s| s["floor"].as_u64()).unwrap_or(u64::MAX) as u32;
        let coins = lender_coins(node, p, &addrs).map_err(|x| rpc_err(-1, x))?;
        let depths = money_depths(node, p, &coins.iter().map(|c| c.height).collect::<Vec<_>>());
        for c in coins {
            let conf = depths.get(&c.height).copied().unwrap_or(0) as u64;
            if conf >= minconf && conf <= maxconf {
                // Every coin was found in its block; a block from the floor on is also on our own
                // checked header chain (below it, that the block is in the best chain is the lender's word).
                // Unspent status is the lender's word either way.
                let mut v = row(&c.op, &c.address, &c.script, c.value, conf, true);
                stands_on(node, p, &mut v, &c.op, c.height, c.height >= floor && c.height <= tip);
                out.push(v);
            }
        }
    }
    // Waiting outputs to them (minconf 0): of transactions sent from here, not spent by another.
    if minconf == 0 {
        for a in &addrs {
            let sc = script_for_address(p, a).unwrap_or_default();
            for (op, value, _) in waiting_to(p, &sc) {
                let mut v = row(&op, a, &sc, value, 0, false);
                v["checked"] = json!(false);
                v["from"] = json!("sent from here");
                out.push(v);
            }
        }
    }
    Ok(json!(out))
}

/// Every coin of these addresses from the first lender whose address index answers at once;
/// a lender still reading them (an older arcade's background scan) is passed over.
/// Lenders that answer "no coins" after the first one, before "no coins" is believed (lenders that fail aren't counted).
const EMPTY_RETRIES: usize = 2;

fn scan_any(node: &Node, p: &'static ChainParams, addrs: &[String], keep_zero: bool) -> Result<(String, Vec<Found>), String> {
    let refs: Vec<&str> = addrs.iter().map(String::as_str).collect();
    let parts: Vec<Value> = refs.chunks(SCAN_ADDRESSES).map(|c| json!(["arcade_coinscan", [{"addresses": c}]])).collect();
    // Every lender's answer, for the error when none could: "a shared Core does not answer" is an
    // arcade lending a coin node with no address index.
    let mut why: Vec<String> = Vec::new();
    // An empty answer isn't the last word: an older arcade's index may not know an address form (a DigiDollar's
    // Taproot address, dgb1p...) and answers "no coins" (2026-11-20: a DD wallet showed $0 from such a lender while
    // another lender held its coin). The first answer with coins wins; else the first empty one, after a few more asked.
    // Only lenders that answer count toward that: one that fails (a link that doesn't answer in time) is passed over,
    // or the lender holding the coins could be left unasked (v0.1.146: two failures after an empty answer, and the
    // V1 lender on the same router was never reached).
    let mut empty: Option<String> = None;
    let mut empties = 0usize;
    'lenders: for l in lenders(node, p) {
        if empties > EMPTY_RETRIES {
            break;
        }
        let a = match call(node, &l, p, json!(parts)) {
            Ok(a) => a,
            Err(x) => {
                why.push(format!("{l}: {x}"));
                continue;
            }
        };
        let mut found = Vec::new();
        for x in &a {
            match r(x).and_then(|v| parse_scan_of(v, &refs, keep_zero)) {
                Ok(ScanAnswer::Coins(f)) => found.extend(f),
                Ok(ScanAnswer::Waiting(n)) => {
                    why.push(format!("{l}: still reading these addresses (ask again in about {n} s)"));
                    continue 'lenders;
                }
                Err(x) => {
                    why.push(format!("{l}: {x}"));
                    continue 'lenders;
                }
            }
        }
        if found.is_empty() {
            empty.get_or_insert(l);
            empties += 1;
            continue;
        }
        return Ok((l, found));
    }
    if let Some(l) = empty {
        return Ok((l, Vec::new()));
    }
    if why.is_empty() {
        return Err(format!("no arcade lends {} now", p.name));
    }
    Err(format!("no lender of {} with an address index answered: {}", p.name, why.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::ready_top;

    /// A lender whose node already holds a send has it; one nobody answered for is not told as refused.
    #[test]
    fn a_send_somebody_was_handed_is_not_called_refused() {
        for (e, waiting) in [("txn-already-in-mempool", true), ("already known", true), ("transaction already in block chain", false), ("bad-txns-inputs-missingorspent", false), ("txn-mempool-conflict", false)] {
            assert_eq!(super::holds_waiting(e), waiting, "{e}");
        }
        let id = arcade_chain::Hash256([7; 32]);
        let answers = serde_json::json!([{"lender": "a", "error": "timed out", "code": "unreachable"}]);
        let unsure = super::none_took(&answers, &id, true);
        assert!(crate::receipts::maybe_out(&unsure) && unsure.contains(&id.to_hex()), "{unsure}");
        assert!(!crate::receipts::maybe_out(&super::none_took(&answers, &id, false)));
        // "In a block already" is sent once a block shows it, not on a lender's word (nobody lends here).
        let t = crate::sitesvc::tests::setup();
        let p = crate::chains::find("shic").unwrap();
        let said = serde_json::json!([{"lender": "a", "error": "transaction already in block chain", "code": "invalid"}]);
        assert!(!super::went_in(&t.node, p, &id, &said));
        super::note_mined(p, &id);
        assert!(super::went_in(&t.node, p, &id, &said) && !super::went_in(&t.node, p, &id, &answers));
    }

    #[test]
    fn money_rests_on_one_lender_only_when_let() {
        let hosts = |v: &[&str]| v.iter().map(|l| (l.to_string(), format!("host of {l}"))).collect::<Vec<_>>();
        let x_only = |l: &str| l == "x";
        assert!(!super::may_rest(&hosts(&[]), |_| true), "nobody lends it now");
        assert!(!super::may_rest(&hosts(&["x"]), |_| false), "nobody is trusted by default");
        assert!(super::may_rest(&hosts(&["x"]), x_only));
        assert!(!super::may_rest(&hosts(&["y"]), x_only), "that arcade only");
        assert!(super::may_rest(&hosts(&["x", "y"]), |_| false), "two are compared instead");
    }

    #[test]
    fn who_may_vouch_alone_is_this_persons_choice() {
        let t = crate::sitesvc::tests::setup();
        let k = "ab".repeat(32);
        assert!(super::trusted_alone(&t.node, "doge").is_empty());
        assert!(super::trust_alone(&t.node, "doge", "abab", true).is_err(), "a whole key only");
        super::trust_alone(&t.node, "doge", &k, true).unwrap();
        super::trust_alone(&t.node, "doge", &k.to_uppercase(), true).unwrap();
        assert_eq!(super::trusted_alone(&t.node, "doge"), vec![k.clone()], "once");
        assert!(super::trusted_alone(&t.node, "ltc").is_empty(), "for that chain only");
        super::set(&t.node, Some("ltc"), false).unwrap();
        assert_eq!(super::trusted_alone(&t.node, "doge").len(), 1, "the borrow switches leave it");
        super::trust_alone(&t.node, "doge", &k, false).unwrap();
        assert!(super::trusted_alone(&t.node, "doge").is_empty());
    }

    /// A block a lender names counts only on the headers followed here, and stops counting when they leave it.
    #[test]
    fn a_confirmation_is_on_the_headers_followed_here() {
        use arcade_chain::{Block, Hash256, Header};
        let t = crate::sitesvc::tests::setup();
        let p = t.node.params;
        let watch = std::collections::HashSet::new();
        let block = |id: u8| Block { id: Hash256([id; 32]), header: Header::parse(&[0u8; 80]), auxpow: None, txs: vec![], sig: None, extra: vec![] };
        super::clear(&t.node, p.key);
        super::connect(&t.node, p, 10, &block(10), &watch, super::Add::Floor).unwrap();
        super::connect(&t.node, p, 11, &block(11), &watch, super::Add::Next).unwrap();
        super::connect(&t.node, p, 12, &block(12), &watch, super::Add::Next).unwrap();
        assert!(super::not_another(&t.node, p, 11, &Hash256([11; 32])).is_ok());
        assert!(super::not_another(&t.node, p, 11, &Hash256([99; 32])).is_err(), "a coin's block must be the one kept here");
        assert!(super::not_another(&t.node, p, 13, &Hash256([99; 32])).is_ok(), "nothing kept there yet");
        let tx = Hash256([77; 32]);
        let named = |h: u32, id: u8| { super::MINED.lock().unwrap().insert((p.key.to_string(), tx), (h, Hash256([id; 32]))); };
        named(11, 11);
        assert_eq!(super::depth(&t.node, p, &tx), 2);
        assert_eq!(super::money_depth(&t.node, p, &tx), 0, "no lender there now, so nobody vouches for a swap's payment");
        named(11, 99);
        assert_eq!(super::depth(&t.node, p, &tx), 0, "another block at that height");
        named(5_000, 11);
        assert_eq!(super::depth(&t.node, p, &tx), 0, "above the tip followed here");
        named(12, 12);
        assert_eq!(super::depth(&t.node, p, &tx), 1);
        assert!(super::disconnect(&t.node, p).unwrap());
        assert_eq!(super::depth(&t.node, p, &tx), 0, "a reorg takes the confirmation away");
    }

    /// Wojakcoin borrowed across block 271,000: bits checked against the anchor kept here; where borrowing started
    /// above it, nothing to compare with, so a block is taken as before. Blocks an older release followed are found.
    #[test]
    fn borrowed_blocks_follow_the_asert_rule_where_its_anchor_is_kept() {
        use super::*;
        let t = crate::sitesvc::tests::setup();
        let mut p = arcade_chain::params::WOJAKCOIN_MAIN.clone();
        p.pow_limit_bits = 0x207fffff;
        let (rule, watch) = (p.asert.unwrap(), HashSet::new());
        let make = |prev: Hash256, time: u32, bits: u32| {
            let mut b = crate::sitesvc::tests::block(prev, vec![crate::sitesvc::tests::tx(&[], &[(5000, vec![0x51])], time)], time);
            b.header.bits = bits;
            b.header.nonce = 0;
            while !arcade_chain::pow::meets_target(&b.header.hash(), bits) {
                b.header.nonce += 1;
            }
            Block::parse(&b.encode()).unwrap()
        };
        let t0 = 1_700_000_000u32;
        let mut kept = vec![make(Hash256([7; 32]), t0, 0x207f_ffff)];
        kept.push(make(kept[0].id, t0 + 500, 0x1e7f_ffff));
        let anchor = Anchor { bits: 0x1e7f_ffff, parent_time: t0 };
        clear(&t.node, p.key);
        connect(&t.node, &p, 270_998, &kept[0], &watch, Add::Floor).unwrap();
        assert_eq!(stored_anchor(&t.node, &p), None);
        connect(&t.node, &p, 270_999, &kept[1], &watch, Add::Next).unwrap();
        assert_eq!(stored_anchor(&t.node, &p), Some(anchor));
        let want = rule.next_bits(p.pow_limit_bits, anchor, 271_000, t0 + 500);
        assert_ne!(want, 0x1e7f_ffff);
        let check = |b: &Block, parent: &Header, h: u32, a: Option<Anchor>| check_block(&p, &b.encode(), &b.id, parent, h, &stored_below(&t.node, &p, h), a);
        let (good, bad) = (make(kept[1].id, t0 + 900, want), make(kept[1].id, t0 + 900, 0x1e7f_ffff));
        assert!(check(&good, &kept[1].header, 271_000, stored_anchor(&t.node, &p)).is_ok());
        assert!(check(&bad, &kept[1].header, 271_000, stored_anchor(&t.node, &p)).unwrap_err().contains("difficulty"));
        assert!(check(&bad, &kept[1].header, 271_000, None).is_ok(), "no anchor, nothing compared");
        // Followed by a release without the rule: found, and only then.
        connect(&t.node, &p, 271_000, &good, &watch, Add::Next).unwrap();
        assert_eq!(breaks_asert(&t.node, &p, 271_000), None);
        disconnect(&t.node, &p).unwrap();
        connect(&t.node, &p, 271_000, &bad, &watch, Add::Next).unwrap();
        assert_eq!(breaks_asert(&t.node, &p, 271_000), Some(271_000));
        // Borrowed from above the anchor: none kept, nothing refused.
        clear(&t.node, p.key);
        connect(&t.node, &p, 271_000, &bad, &watch, Add::Floor).unwrap();
        assert_eq!((stored_anchor(&t.node, &p), breaks_asert(&t.node, &p, 271_000)), (None, None));
    }

    /// An arcade lending `blocks`, the first at height `from`: the address it answers at.
    fn lend(blocks: Vec<super::Block>, from: u32) -> String {
        use super::{json, Frame, Hash256, Link, Value};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let key = ed25519_dalek::SigningKey::from_bytes(&[blocks.len() as u8; 32]);
                let Ok(mut link) = Link::handshake(s.unwrap(), crate::meshsvc::NET, &key, false, None) else { continue };
                while let Ok(f) = link.recv() {
                    if f.head["op"] != "q" {
                        continue;
                    }
                    let one = |c: &Value| -> Option<Value> {
                        let by_id = || blocks.iter().position(|b| Hash256::from_hex(c[1][0].as_str().unwrap()).unwrap() == b.id);
                        Some(match c[0].as_str()? {
                            "getblockcount" => json!(from as usize + blocks.len() - 1),
                            "getblockhash" => json!(blocks.get(c[1][0].as_u64()?.checked_sub(from as u64)? as usize)?.id.to_hex()),
                            "getblock" => json!(hex::encode(blocks[by_id()?].encode())),
                            _ => {
                                let (at, h) = by_id().map(|i| (i, blocks[i].header))?;
                                if c[1][1] == false {
                                    json!(hex::encode(h.encode()))
                                } else {
                                    json!({"height": from as usize + at, "version": h.version, "previousblockhash": h.prev.to_hex(), "merkleroot": h.merkle_root.to_hex(), "time": h.time, "bits": format!("{:08x}", h.bits), "nonce": h.nonce})
                                }
                            }
                        })
                    };
                    let calls: Value = serde_json::from_slice(&f.blob).unwrap();
                    let a: Vec<Value> = calls.as_array().unwrap().iter().map(|c| one(c).map_or(json!({"e": {"code": -5, "message": "not found"}}), |v| json!({"r": v}))).collect();
                    let mut out = Frame::new(json!({"t": "cr", "op": "a", "id": f.head["id"], "end": true, "z": 0}));
                    out.blob = Value::Array(a).to_string().into_bytes();
                    link.send(&out).unwrap();
                }
            }
        });
        addr
    }

    /// `n` blocks of `bits` more on `chain`, 120 s apart: on schedule, so the ASERT rule keeps the anchor's bits (an old
    /// branch takes easier ones).
    fn grow(chain: &mut Vec<super::Block>, n: u32, bits: u32) {
        use super::{Block, Hash256};
        for _ in 0..n {
            let time = 1_700_000_000 + 120 * chain.len() as u32;
            let prev = chain.last().map_or(Hash256([7; 32]), |b| b.id);
            let mut b = crate::sitesvc::tests::block(prev, vec![crate::sitesvc::tests::tx(&[], &[(5000, vec![0x51])], time)], time);
            b.header.bits = bits;
            while !arcade_chain::pow::meets_target(&b.header.hash(), bits) {
                b.header.nonce += 1;
            }
            chain.push(Block::parse(&b.encode()).unwrap());
        }
    }

    /// A split longer than MAX_REORG at a new difficulty rule: a lender that never took the rule moves nothing here,
    /// whether the anchor is kept or not, and rests for this chain alone.
    #[test]
    fn a_long_split_at_the_asert_rule_is_not_followed() {
        use super::*;
        let t = crate::sitesvc::tests::setup();
        let mut p = arcade_chain::params::WOJAKCOIN_MAIN.clone();
        (p.key, p.net, p.pow_limit_bits) = ("wjk-split", "wjk-split", 0x207f_ffff);
        let p: &'static ChainParams = Box::leak(Box::new(p));
        let (first, bits) = (270_998u32, 0x1f00_ffffu32);
        let mut good = Vec::new();
        grow(&mut good, 2, bits);
        let mut old = good.clone();
        grow(&mut good, MAX_REORG + 20, bits);
        grow(&mut old, MAX_REORG + 30, 0x207f_ffff);
        let (good_at, old_at) = (lend(good.clone(), first), lend(old.clone(), first));
        let offer = |id: &str, addr: &str| {
            let cr = [(p.key.to_string(), 271_100), (by_key("doge").unwrap().net.to_string(), 1)].into();
            t.node.offers.lock().unwrap().insert(id.into(), crate::node::Offer { at: arcade_app::now(), addr: addr.into(), bk: Default::default(), cr });
        };
        let (run, watch) = (Run::default(), HashSet::new());
        let go = || step(&t.node, p, &watch, &run);
        let rested = || {
            assert!(refused(p.key, &old_at));
            assert_eq!(recent_fails(&old_at), 0);
            assert!(all_lenders(&t.node, by_key("doge").unwrap()).contains(&old_at), "its other chains go on");
        };
        // Its rest over, and it the quickest.
        let again = || {
            ST.refused.lock().unwrap().retain(|k, _| k.0 != p.key);
            for (a, ms) in [(&old_at, 1), (&good_at, 1000)] {
                ST.health.lock().unwrap().entry(a.clone()).or_default().rtt_ms = ms;
            }
        };
        clear(&t.node, p.key);

        // A first start from it alone: refused.
        offer("old", &old_at);
        assert!(go().unwrap_err().contains("difficulty"));
        assert!(state(&t.node, p.key).is_none());
        rested();
        // Beside one on the rule: that one is started from, above the anchor, and followed.
        offer("good", &good_at);
        assert_eq!(all_lenders(&t.node, p), [good_at.clone()]);
        assert_eq!(go(), Ok(true));
        assert_eq!(stored_anchor(&t.node, p), None);
        let top = first + good.len() as u32 - 1;
        assert_eq!((go(), tip_of(&t.node, p.key)), (Ok(false), top));
        again();
        assert!(go().unwrap_err().contains("difficulty"), "no anchor kept, and the old branch is still not taken");
        assert_eq!(header_id(&t.node, p, top), Some(good.last().unwrap().id));
        rested();

        // The anchor kept, our tip more than MAX_REORG above the split.
        clear(&t.node, p.key);
        for (i, b) in good[..good.len() - 2].iter().enumerate() {
            connect(&t.node, p, first + i as u32, b, &watch, if i == 0 { Add::Floor } else { Add::Next }).unwrap();
        }
        again();
        assert!(go().unwrap_err().contains("difficulty"));
        assert_eq!(tip_of(&t.node, p.key), top - 2);
        assert!(stored_anchor(&t.node, p).is_some());
        rested();
        // The next round follows the other one.
        assert_eq!((go(), tip_of(&t.node, p.key)), (Ok(false), top));
        assert!(stored_anchor(&t.node, p).is_some());

        // Blocks of the old branch followed by a release without the rule: taken back, the anchor kept.
        clear(&t.node, p.key);
        for (i, b) in old[..52].iter().enumerate() {
            connect(&t.node, p, first + i as u32, b, &watch, if i == 0 { Add::Floor } else { Add::Next }).unwrap();
        }
        run.asert_checked.store(false, Ordering::Relaxed);
        assert_eq!((go(), tip_of(&t.node, p.key)), (Ok(true), 270_999));
        while go().unwrap() {}
        assert_eq!(header_id(&t.node, p, top), Some(good.last().unwrap().id));
    }

    /// Every lender refused: asked in turn, so the good one is reached. One stopped under the rule's first block doesn't
    /// hold borrowing there while another is higher. A block looked up refuses nobody.
    #[test]
    fn a_good_lender_is_reached_past_refused_and_stopped_ones() {
        use super::*;
        let t = crate::sitesvc::tests::setup();
        let mut p = arcade_chain::params::WOJAKCOIN_MAIN.clone();
        (p.key, p.net, p.pow_limit_bits) = ("wjk-turns", "wjk-turns", 0x207f_ffff);
        let p: &'static ChainParams = Box::leak(Box::new(p));
        let first = 270_998u32;
        let mut good = Vec::new();
        grow(&mut good, 2, 0x1f00_ffff);
        let (stuck, mut old) = (good.clone(), good.clone());
        grow(&mut good, 10, 0x1f00_ffff);
        grow(&mut old, 12, 0x207f_ffff);
        let top = first + good.len() as u32 - 1;
        let (good_at, old_at, stuck_at) = (lend(good.clone(), first), lend(old.clone(), first), lend(stuck.clone(), first));
        let offer = |addrs: &[&String]| {
            let mut o = t.node.offers.lock().unwrap();
            o.clear();
            for a in addrs {
                let cr = [(p.key.to_string(), 271_100)].into();
                o.insert(a.to_string(), crate::node::Offer { at: arcade_app::now(), addr: a.to_string(), bk: Default::default(), cr });
            }
        };
        let (run, watch) = (Run::default(), HashSet::new());
        let go = || step(&t.node, p, &watch, &run);
        let at_anchor = || {
            clear(&t.node, p.key);
            connect(&t.node, p, first, &good[0], &watch, Add::Floor).unwrap();
            connect(&t.node, p, first + 1, &good[1], &watch, Add::Next).unwrap();
            ST.health.lock().unwrap().retain(|a, _| ![&good_at, &old_at, &stuck_at].contains(&a));
            for (a, ms) in [(&stuck_at, 1), (&old_at, 2), (&good_at, 1000)] {
                ST.health.lock().unwrap().entry(a.clone()).or_default().rtt_ms = ms;
            }
        };
        let now = arcade_app::now();
        let refuse_at = |a: &String, at: u64| { ST.refused.lock().unwrap().insert((p.key.to_string(), a.clone()), at); };

        // Both refused, the quick one longest ago, and it named the block taken as agreed: asked, refused again, then
        // it is the other one's turn.
        offer(&[&good_at, &old_at]);
        at_anchor();
        (refuse_at(&old_at, now - 20), refuse_at(&good_at, now - 10));
        ST.named.lock().unwrap().insert(p.key.into(), [(host_part(&good_at).to_string(), (false, now))].into());
        assert_eq!(lenders(&t.node, p), [old_at.clone(), good_at.clone()]);
        assert!(go().unwrap_err().contains("difficulty"));
        assert_eq!(lenders(&t.node, p), [good_at.clone(), old_at.clone()]);
        assert_eq!((go(), tip_of(&t.node, p.key)), (Ok(false), top));

        // One of the old branch's blocks looked up: not taken, and its lender isn't refused.
        ST.refused.lock().unwrap().retain(|k, _| k.0 != p.key);
        ST.named.lock().unwrap().remove(p.key);
        at_anchor();
        offer(&[&old_at]);
        assert!(fetch_lent(&t.node, p, &old[2].id).unwrap_err().contains("difficulty"));
        assert!(!refused(p.key, &old_at));

        // Stopped at 270,999 and the quickest: the higher one is asked.
        offer(&[&stuck_at, &good_at]);
        assert_eq!(lenders(&t.node, p)[0], stuck_at);
        assert_eq!((go(), tip_of(&t.node, p.key)), (Ok(false), top));
        // Nobody higher: at the tip.
        assert_eq!((go(), tip_of(&t.node, p.key)), (Ok(false), top));
        // The higher one on the old branch: refused, and nothing taken from it.
        at_anchor();
        offer(&[&stuck_at, &old_at]);
        assert!(go().unwrap_err().contains("difficulty"));
        assert_eq!(tip_of(&t.node, p.key), 270_999);
        assert!(refused(p.key, &old_at) && !refused(p.key, &stuck_at));
        // A chain without the rule stays with the lender it asked.
        let plain: &'static ChainParams = Box::leak(Box::new(ChainParams { asert: None, ..p.clone() }));
        at_anchor();
        offer(&[&stuck_at, &good_at]);
        assert_eq!((step(&t.node, plain, &watch, &run), tip_of(&t.node, p.key)), (Ok(false), 270_999));
    }

    #[test]
    fn a_word_counts_only_while_the_headers_are_long_old() {
        // Headers of these days to 977,200: neither a lying peer nor an arcade's offer moves the line.
        assert_eq!(ready_top(977_200, 983_224, 0, false), 977_200);
        assert_eq!(ready_top(977_200, 0, 4_000_000_000, false), 977_200);
        assert_eq!(ready_top(977_200, 977_100, 977_205, false), 977_200);
        // Headers of last month: the copy may be behind, and the highest word says how far.
        assert_eq!(ready_top(977_200, 978_300, 978_301, true), 978_301);
        assert_eq!(ready_top(977_200, 900_000, 0, true), 977_200);
        // No headers yet: a word is all there is.
        assert_eq!(ready_top(0, 500_000, 0, false), 500_000);
    }

    /// Borrowed = installed, batch 7: the spender of one output, as explorer.tx answers name it (each once; another
    /// output's spender, or an answer without one, names none).
    #[test]
    fn spenders_are_read_from_explorer_answers() {
        let (a, b) = ("aa".repeat(32), "bb".repeat(32));
        let said = |vout: u32, by: &str| (json!({"outputs": [{"vout": vout, "spent_by": {"txid": by, "vin": 0}}, {"vout": 9, "spent_by": null}]}), "x".to_string());
        let got = spenders_named(&[said(0, &a), said(0, &a), said(0, &b), said(1, &b), (json!({"error": "no"}), "y".into())], 0);
        assert_eq!(got, vec![Hash256::from_hex(&a).unwrap(), Hash256::from_hex(&b).unwrap()]);
        assert!(spenders_named(&[said(0, &a)], 9).is_empty(), "unspent output");
        assert!(spenders_named(&[said(0, "junk")], 0).is_empty());
    }

    use super::{arc_borrows, home_borrows, stalled, tips_apart, tips_slack, ARC_START_BEHIND};

    /// A coin made and spent in one block is spent here too, whichever of the two transactions comes first (the
    /// ARCADE chain orders a block's transactions by its seed); before, it stayed unspent and was picked again.
    #[test]
    fn a_coin_made_and_spent_in_one_block_is_spent() {
        use arcade_chain::{Block, Hash256, Header, OutPoint, Tx, TxIn, TxOut};
        let t = crate::sitesvc::tests::setup();
        let p = t.node.params;
        let mine = vec![0x76, 0xa9, 0x14, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 0x88, 0xac];
        let tx = |id: u8, ins: Vec<OutPoint>, value: u64| Tx {
            version: 1, time: None, lock_time: 0, txid: Hash256([id; 32]), raw: vec![id], hogex: false,
            inputs: ins.into_iter().map(|prevout| TxIn { prevout, script_sig: vec![1], sequence: 0xffff_ffff, witness: vec![] }).collect(),
            outputs: vec![TxOut { value, script_pubkey: mine.clone() }],
        };
        let outside = OutPoint { txid: Hash256([9; 32]), vout: 0 };
        let made = tx(1, vec![outside], 5_000);
        let spender = tx(2, vec![OutPoint { txid: made.txid, vout: 0 }], 4_000);
        for order in [vec![made.clone(), spender.clone()], vec![spender.clone(), made.clone()]] {
            super::clear(&t.node, p.key);
            let b = Block { id: Hash256([3; 32]), header: Header::parse(&[0u8; 80]), auxpow: None, txs: order, sig: None, extra: vec![] };
            let watch: std::collections::HashSet<Vec<u8>> = [mine.clone()].into_iter().collect();
            super::connect(&t.node, p, 10, &b, &watch, super::Add::Floor).unwrap();
            let first = super::coin(&t.node, p, &OutPoint { txid: made.txid, vout: 0 }).unwrap();
            assert_eq!(first["sp"], serde_json::json!(spender.txid.to_hex()), "the coin made in the block is spent by the other");
            assert!(super::unspent_coin(&t.node, p, &OutPoint { txid: spender.txid, vout: 0 }).is_some(), "the spender's own coin stays");
            // A reorg takes both away.
            assert!(super::disconnect(&t.node, p).is_ok());
        }
    }

    /// Node 2, 12-09: Luckycoin borrowed, its one lender timing out, the coin scan never done: wallet.keys said 0 and
    /// explorer.address 0 with tx_count 0. Not known now: null with why, until the scan is done.
    #[test]
    fn a_borrowed_wallet_is_not_known_until_read() {
        use arcade_chain::{Hash256, OutPoint};
        use serde_json::{json, Value};
        let t = crate::sitesvc::tests::setup();
        let p = super::by_key("lky").unwrap();
        let addr = arcade_ledger::address::base58check(p.p2pkh_version, &[7; 20]);
        let script = arcade_ledger::address::p2pkh_script(&[7; 20]);
        std::env::set_var("ARCADE_BORROW_WATCH", format!("lky:{addr}"));
        super::mark_for_test(p.key, true);
        let run = || {
            // Nothing read, nobody lending.
            let (code, why) = super::coins_unknown(&t.node, p).unwrap();
            assert_eq!(code, "lender", "{why}");
            assert_eq!(super::balance(&t.node, p, &script), None);
            let k = crate::balknown::of_wallet(&t.node, p);
            assert!(k.unknown.as_ref().unwrap().1.starts_with("Luckycoin is borrowed here and no arcade lends Luckycoin"), "{k:?}");
            // Blocks read from the floor on, one coin of ours in them; the coin scan of the older ones not done.
            super::put_state_for_test(&t.node, p.key, &json!({"floor": 1_214_000, "tip": 1_214_020}));
            let op = OutPoint { txid: Hash256([5; 32]), vout: 0 };
            t.node.app.store.write(|w| w.put(arcade_app::META, &super::k_c(p.key, &op), json!({"v": 70_000_000u64, "s": hex::encode(&script), "a": addr, "h": 1_214_010, "cb": false, "sp": null}).to_string().as_bytes())).unwrap();
            let (code, why) = super::coins_unknown(&t.node, p).unwrap();
            assert_eq!(code, "lender");
            assert!(why.contains("older than block 1214000 come from a lender's coin scan"), "{why}");
            assert_eq!(super::balance(&t.node, p, &script), None, "a part read is not the balance");
            assert_eq!(crate::sitesvc::wallet_figures(&t.node, p, std::slice::from_ref(&script)), None);
            let x = super::x_addr(&t.node, p, &addr).unwrap();
            assert!(x.get("balance").is_none() && x.get("tx_count").is_none(), "{x}");
            assert_eq!(x["unknown_code"], "lender");
            assert_eq!(x["history"].as_array().map(|a| a.len()), Some(1), "what was read still shows");
            let st = super::status(&t.node, p.key).unwrap();
            assert_eq!((st["balance"].clone(), st["spendable"].clone(), st["known"].clone()), (Value::Null, Value::Null, json!(false)));
            assert!(st["unknown_why"].as_str().unwrap().contains("coin scan"));
            assert_eq!(super::coins(&t.node, p.key).unwrap()["balance"], Value::Null);
            // The scan done: known, the number as read.
            super::scan_done_for_test(p.key, true);
            assert_eq!(super::coins_unknown(&t.node, p), None);
            assert_eq!(super::balance(&t.node, p, &script), Some(70_000_000));
            let k = crate::balknown::of_wallet(&t.node, p);
            assert!(k.known());
            assert_eq!(k.as_of, Some(1_214_020));
            let x = super::x_addr(&t.node, p, &addr).unwrap();
            assert_eq!((x["balance"].clone(), x["tx_count"].clone()), (json!(70_000_000u64), json!(1)));
            let st = super::status(&t.node, p.key).unwrap();
            assert_eq!((st["balance"].clone(), st["known"].clone(), st["as_of"].clone()), (json!(70_000_000u64), json!(true), json!(1_214_020)));
        };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
        super::mark_for_test(p.key, false);
        std::env::remove_var("ARCADE_BORROW_WATCH");
        r.unwrap();
    }

    #[test]
    fn the_home_chain_is_borrowed_until_installed_and_while_its_copy_is_far_behind() {
        // Not installed: borrowed whatever the lag (its own copy never moves).
        assert!(home_borrows(false, false, 0, false));
        assert!(home_borrows(false, true, 0, true));
        // Installed, far behind: starts; a block or two behind: doesn't.
        assert!(home_borrows(true, false, 500_000, false));
        assert!(!home_borrows(true, false, 5, true));
        // Borrowing: goes on until within 10 with its address rows built.
        assert!(home_borrows(true, true, 50, true));
        assert!(home_borrows(true, true, 3, false));
        assert!(!home_borrows(true, true, 3, true));
    }

    #[test]
    fn an_installed_arcade_chain_is_borrowed_while_far_behind() {
        // A fresh install syncing from block 0: borrowed, so coins and claims work at once.
        assert!(arc_borrows(false, false, 1_800));
        // A copy ten blocks behind (about half an hour) reads from a lender, not its own stale copy.
        assert!(arc_borrows(false, false, 10));
        assert!(!arc_borrows(false, false, 1));
        // A block or two behind for a moment (a new block on the way): it gets its blocks itself.
        assert!(!arc_borrows(false, false, 2));
        assert!(!arc_borrows(false, false, ARC_START_BEHIND - 1));
        assert!(arc_borrows(false, false, ARC_START_BEHIND));
        // Once borrowing, it stays on, however close, until the own copy has caught up.
        assert!(arc_borrows(false, true, 0));
        assert!(!arc_borrows(true, true, 0));
        assert!(!arc_borrows(true, false, 5_000));
    }

    #[test]
    fn a_lender_stopped_far_behind_is_not_a_disagreement() {
        // Pepecoin, 16 Nov: four lenders at the tip, one stopped about 6,850 blocks behind.
        let tips = [1_296_303, 1_296_303, 1_296_303, 1_289_457, 1_289_457];
        assert_eq!(tips_apart("pep", &tips, 1_296_303), None);
        assert!(stalled("pep", 1_289_457, 1_296_303));
        assert!(!stalled("pep", 1_296_281, 1_296_303));
        // A few blocks behind is still compared: caution as before.
        assert!(tips_apart("pep", &[1_296_303, 1_296_296], 1_296_303).is_some());
        // A lender far AHEAD of us and the others is never left out.
        assert!(tips_apart("pep", &[1_296_303, 1_296_303, 1_310_000], 1_296_303).is_some());
        // Our tip above every lender: measured from the highest lender, so they are still compared.
        assert!(tips_apart("pep", &[1_290_000, 1_290_010], 1_296_303).is_some());
    }

    #[test]
    fn a_host_naming_another_block_is_marked_until_it_agrees_again() {
        use super::{note_named, Agreement, ST};
        let (a, b) = (arcade_chain::Hash256::from_hex(&"11".repeat(32)).unwrap(), arcade_chain::Hash256::from_hex(&"22".repeat(32)).unwrap());
        let ag = |x, y| Agreement { height: 5, at: 1, asked: 3, answers: vec![("h1".into(), a), ("h2".into(), x), ("h3".into(), y)], relayed: Vec::new() };
        note_named("test-named", &ag(a, b), a);
        let m = || ST.named.lock().unwrap().get("test-named").cloned().unwrap();
        assert_eq!(m()["h3"].0, false);
        assert_eq!(m()["h2"].0, true);
        // h3 names the agreed block again: used again.
        note_named("test-named", &ag(a, a), a);
        assert_eq!(m()["h3"].0, true);
    }

    #[test]
    fn a_relayed_lender_that_lies_is_marked_alone() {
        use super::{named_same, note_named, Agreement, RELAYED, ST};
        let (a, b) = (arcade_chain::Hash256([1; 32]), arcade_chain::Hash256([2; 32]));
        let said = |direct: Option<arcade_chain::Hash256>| {
            let relayed = vec![("honest".to_string(), a), ("liar".to_string(), b)];
            let answers = direct.map(|h| ("h1".to_string(), h)).into_iter().chain(relayed.iter().map(|x| (RELAYED.to_string(), x.1))).collect();
            Agreement { height: 5, at: 1, asked: 1, answers, relayed }
        };
        let of = |key: &str, l: &str| named_same(ST.named.lock().unwrap().get(key).unwrap(), l, RELAYED);
        note_named("test-relayed", &said(Some(a)), a);
        assert_eq!((of("test-relayed", "honest"), of("test-relayed", "liar")), (Some(true), Some(false)));
        // Nobody reached directly: neither is left out, whichever was picked.
        for picked in [a, b] {
            note_named("test-relayed-only", &said(None), picked);
            assert!(of("test-relayed-only", "honest") != Some(false) && of("test-relayed-only", "liar") != Some(false));
        }
    }

    #[test]
    fn digibyte_tips_a_minute_apart_agree() {
        // DigiByte, 16 Nov: 15 s blocks, lenders told 4 blocks apart.
        assert_eq!(tips_slack("dgb"), 8);
        assert_eq!(tips_apart("dgb", &[24_575_848, 24_575_852], 24_575_878), None);
        assert!(tips_apart("dgb", &[24_575_840, 24_575_852], 24_575_852).is_some());
        // Minute (and slower) chains keep the old 3-block limit.
        assert_eq!(tips_slack("pep"), 3);
        assert_eq!(tips_slack("btc"), 3);
    }
    use super::*;

    /// Borrowed = installed, batch 6: a lender's coins join the ones followed here once each, and a coinbase only once
    /// it has matured.
    #[test]
    fn lent_coins_join_the_followed_ones() {
        let op = |n: u8| OutPoint { txid: Hash256([n; 32]), vout: 0 };
        let lent = |n: u8, coinbase: bool, confirmations: u32| LentCoin { op: op(n), value: 1000 + n as u64, height: 5, address: "A".into(), script: vec![0x51], coinbase, confirmations };
        let mut out = vec![Utxo { outpoint: op(1), value: 1001, script: vec![0x51] }];
        merge_lent(&mut out, vec![lent(1, false, 3), lent(2, false, 1), lent(3, true, 59), lent(4, true, 60)], 60);
        let got: Vec<OutPoint> = out.iter().map(|u| u.outpoint).collect();
        assert_eq!(got, vec![op(1), op(2), op(4)], "followed once, plain coin, mature coinbase; not the young coinbase");
    }

    #[test]
    fn scan_shapes() {
        let t = "aa".repeat(32);
        let a = ["DK8Z"];
        // As an existing arcade answers: queued first, then the coins.
        let q = json!({"coins": {}, "height": {}, "waiting": ["DK8Z"], "next": 600});
        assert!(matches!(parse_scan(&q, &a).unwrap(), ScanAnswer::Waiting(600)));
        let done = json!({"coins": {"DK8Z": [[t, 0, 24793026605u64, 24528599]], "other": [[t, 1, 5, 7]]}, "height": {"DK8Z": 24528812}, "waiting": [], "next": 448});
        match parse_scan(&done, &a).unwrap() {
            ScanAnswer::Coins(f) => assert_eq!((f.len(), f[0].op.vout, f[0].value, f[0].height), (1, 0, 24793026605, 24528599)),
            x => panic!("{x:?}"),
        }
        assert!(matches!(parse_scan(&json!({"coins": {"DK8Z": []}, "height": {"DK8Z": 9}, "waiting": [], "next": 0}), &a).unwrap(), ScanAnswer::Coins(v) if v.is_empty()));
        assert!(parse_scan(&json!("what"), &a).is_err());
        // A zero-value coin (a DigiDollar's): kept only when asked for.
        let zero = json!({"coins": {"DK8Z": [["11".repeat(32), 0, 0, 7]]}, "height": {"DK8Z": 9}, "waiting": [], "next": 0});
        assert!(matches!(parse_scan(&zero, &a).unwrap(), ScanAnswer::Coins(c) if c.is_empty()), "left out for coin sends");
        assert!(matches!(parse_scan_of(&zero, &a, true).unwrap(), ScanAnswer::Coins(c) if c.len() == 1 && c[0].value == 0), "kept for DigiDollars");
    }

    fn hash(n: u8) -> Hash256 {
        Hash256([n; 32])
    }

    fn ag(height: u32, answers: &[(&str, u8)]) -> Agreement {
        Agreement { height, at: 0, asked: answers.len(), answers: answers.iter().map(|(h, n)| (bucket(h).unwrap(), hash(*n))).collect(), relayed: Vec::new() }
    }

    #[test]
    fn lenders_count_once_per_host() {
        assert_eq!(host_part("203.0.113.5:8421"), "203.0.113.5");
        assert_eq!(host_part("[2001:db8:1:2::5]:8421"), "2001:db8:1:2::5");
        assert_eq!(host_part("2001:db8:1:2:ffff::9"), "2001:db8:1:2:ffff::9");
        // Any port, and any address in one IPv4 /24 or IPv6 /48, is one host.
        assert_eq!(bucket("203.0.113.5:9000"), bucket("203.0.113.77:8421"));
        assert_eq!(bucket("203.0.113.5:8421").as_deref(), Some("203.0.113.0/24"));
        assert_ne!(bucket("203.0.114.5:8421"), bucket("203.0.113.5:8421"));
        assert_eq!(bucket("[2001:db8:1:2::5]:8421").as_deref(), Some("2001:db8:1::/48"));
        assert_eq!(bucket("2001:db8:1:2:ffff::9"), bucket("[2001:db8:1:2::5]:8421"));
        assert_eq!(bucket("[2001:db8:1:3::5]:8421"), bucket("[2001:db8:1:2::5]:8421"));
        assert_ne!(bucket("[2001:db8:2:2::5]:8421"), bucket("[2001:db8:1:2::5]:8421"));
        // An address as a link has it, however long it is and whatever its port.
        for ip in ["2001:db8:1:2:3:4:5:6", "2001:db8:1::4", "[2001:db8:1:9::1]"] {
            assert_eq!(bucket(&crate::node::host_port(ip, Some(58_421))).as_deref(), Some("2001:db8:1::/48"), "{ip}");
        }
        assert_eq!(crate::node::host_port("::ffff:203.0.113.5", None), "203.0.113.5:0");
        // No address: not counted.
        assert_eq!(bucket(""), None);
        assert_eq!(bucket(":8421"), None);
    }

    #[test]
    fn green_needs_lenders_to_have_agreed_lately() {
        // Two lender hosts on offer, not compared yet: yellow, never green.
        let mut rec = json!({});
        trust_level(&mut rec, 2, false, None, "Dogecoin", 1000);
        assert_eq!(rec["trust"], "yellow");
        // Both named our block: green, counting the hosts that agreed.
        let pk = ag(500, &[("203.0.113.5:1", 1), ("192.0.2.9:1", 1)]).pick(Some(hash(1))).unwrap();
        trust_compared(&mut rec, &pk, Some(hash(1)), "Dogecoin", 1000);
        trust_level(&mut rec, 3, false, None, "Dogecoin", 1000);
        assert_eq!((rec["trust"].as_str(), rec["hosts"].as_u64()), (Some("green"), Some(2)));
        // Not compared again for AGREE_FRESH: yellow again.
        trust_level(&mut rec, 3, false, None, "Dogecoin", 1000 + AGREE_FRESH);
        assert_eq!(rec["trust"], "yellow");
        // Only one host answered: no agreement to show.
        let mut rec = json!({});
        let pk = ag(500, &[("203.0.113.5:1", 1)]).pick(Some(hash(1))).unwrap();
        trust_compared(&mut rec, &pk, Some(hash(1)), "Dogecoin", 1000);
        trust_level(&mut rec, 2, false, None, "Dogecoin", 1000);
        assert_eq!(rec["trust"], "yellow");
    }

    #[test]
    fn another_block_than_ours_is_red_and_only_shown() {
        // Every host names another block than ours: red, and nothing to act on (false).
        let pk = ag(500, &[("203.0.113.5:1", 1), ("192.0.2.9:1", 1)]).pick(Some(hash(2))).unwrap();
        assert_eq!(pk.hash, hash(1));
        let mut rec = json!({});
        assert!(!trust_compared(&mut rec, &pk, Some(hash(2)), "Dogecoin", 1000));
        assert!(rec["agreed_at"].is_null());
        trust_level(&mut rec, 2, false, None, "Dogecoin", 1000);
        assert_eq!(rec["trust"], "red");
        assert!(rec["note"].as_str().unwrap().contains("than the one this arcade follows"));
    }

    #[test]
    fn one_lender_host_proceeds_yellow() {
        // One host, however many ports or node ids it lends under, is one lender: its block is
        // taken, and the chain shows yellow.
        let pk = ag(1_000_355, &[("198.51.100.7:8421", 9), ("198.51.100.7:8422", 9)]).pick(None).unwrap();
        assert_eq!((pk.hash, pk.hosts, pk.split), (hash(9), 1, false));
        let mut rec = json!({});
        trust_compared(&mut rec, &pk, None, "Dogecoin", 1000);
        assert_eq!(trust_level(&mut rec, 1, false, None, "Dogecoin", 1000), None, "no event for yellow");
        assert_eq!(rec["trust"], "yellow");
        // Nobody answered: nothing to pick (and no lender: grey, no event).
        assert_eq!(ag(700, &[]).pick(None), None);
        let mut rec = json!({});
        assert_eq!(trust_level(&mut rec, 0, false, None, "Dogecoin", 1000), None);
        assert_eq!(rec["trust"], "grey");
    }

    #[test]
    fn a_card_says_how_many_hold_a_chain() {
        assert!(super::held_by("Dogecoin", "@leek", 1).starts_with("Only one arcade (@leek) holds Dogecoin"));
        assert!(super::held_by("Dogecoin", "@leek", 3).starts_with("3 arcades hold Dogecoin right now, but they may all"));
    }

    #[test]
    fn relayed_lenders_are_no_second_host() {
        let t = crate::sitesvc::tests::setup();
        let id = |n: u8| hex::encode([n; 32]);
        let link = |n: u8, addr: &str| {
            crate::node::link_add(&t.node.links, addr, &id(n), 1);
        };
        link(0xe0, "203.0.113.5:8421");
        for (n, said) in [(0xe1, "198.51.100.7:0"), (0xe2, "192.0.2.9:0")] {
            link(n, said);
            crate::relaysvc::relayed_for_test(&id(n), &id(0xe0));
        }
        link(0xe3, "198.51.100.8:0");
        let ls: Vec<String> = [0xe1, 0xe2, 0xe3].map(|n| crate::crvia::name(&id(n))).to_vec();
        let hosts: Vec<String> = super::lender_host_list(&t.node, t.node.params, &ls).into_iter().map(|x| x.1).collect();
        assert_eq!(hosts, [super::RELAYED, super::RELAYED, "198.51.100.0/24"], "whatever addresses the relay gave them");
        // Beside a direct lender they add no host; with none reached directly they are one together.
        let each = |ls: &[String]| super::one_each(super::lender_host_list(&t.node, t.node.params, ls));
        assert_eq!(each(&ls), [(ls[2].clone(), "198.51.100.0/24".to_string())]);
        assert_eq!(each(&ls[..2]), [(ls[0].clone(), super::RELAYED.to_string())]);
        // An address counts where it is, also when one behind the relay says it is its own.
        let p = t.node.params;
        let offer = |n: u8, addr: &str, tip: u64| {
            t.node.offers.lock().unwrap().insert(id(n), crate::node::Offer { addr: addr.into(), at: arcade_app::now(), cr: [(p.net.to_string(), tip)].into(), ..Default::default() });
        };
        offer(0xe4, "192.0.2.77:8421", 500);
        offer(0xe1, "192.0.2.77:8421", 400);
        offer(0xe2, "192.0.2.200:8421", 400);
        let at = |a: &str| super::lender_host_list(&t.node, p, &[a.to_string()]).remove(0).1;
        assert_eq!(at("192.0.2.77:8421"), "192.0.2.0/24", "a direct one offers it too");
        assert_eq!(at("192.0.2.200:8421"), super::RELAYED, "only the relay's word so far");
        super::ST.proved.lock().unwrap().insert("192.0.2.200:8421".into(), id(0xe2));
        assert_eq!(at("192.0.2.200:8421"), "192.0.2.0/24", "it answered there");
        let both = super::lender_host_list(&t.node, p, &[ls[1].clone(), "192.0.2.200:8421".to_string()]);
        assert!(both.iter().all(|x| x.1 == "192.0.2.0/24"), "reached both ways: where it answered");
        // What never answered is no second arcade for money.
        let there = |a: &str| super::answering(&t.node, p).iter().any(|x| x.0 == a);
        assert!(there("192.0.2.200:8421") && !there("192.0.2.77:8421"));
        super::ST.proved.lock().unwrap().remove("192.0.2.200:8421");
    }

    #[test]
    fn a_far_ahead_tip_does_not_pick_the_height() {
        // More than half of the hosts must say they have it, so a few claiming a far higher tip don't move it.
        let tips = vec![("198.51.100.7".to_string(), 1_000_361), ("203.0.113.5".to_string(), 1_000_000), ("192.0.2.9".to_string(), 1_000_001)];
        assert_eq!(agree_height(&tips), Some(1_000_001 - FLOOR_DEPTH));
        let far = |n: usize| (0..n).map(|i| (format!("far {i}"), 1_009_000)).chain((0..3).map(|i| (format!("here {i}"), 1_000_000))).collect::<Vec<_>>();
        assert_eq!(agree_height(&far(2)), Some(1_000_000 - FLOOR_DEPTH), "two far ones beside three");
        assert_eq!(agree_height(&far(3)), Some(1_000_000 - FLOOR_DEPTH), "nor as many as the others");
        assert_eq!(agree_height(&[]), None);
        // Nor do some that name a block without a tip: two of four hosts are no majority.
        let named: Vec<(String, Hash256)> = ["quiet 1", "quiet 2", "here 0", "here 1"].map(|h| (h.to_string(), hash(1))).to_vec();
        assert_eq!(super::answered(&far(0)[..2], &named), 4);
        assert_eq!(agree_height(&[("203.0.113.5".to_string(), 3)]), Some(0));
    }

    #[test]
    fn two_agreeing_hosts_are_green() {
        let pk = ag(500, &[("203.0.113.5:8421", 1), ("192.0.2.9:8421", 1)]).pick(None).unwrap();
        assert_eq!((pk.hash, pk.hosts, pk.split), (hash(1), 2, false));
        let mut rec = json!({});
        trust_compared(&mut rec, &pk, None, "Dogecoin", 1000);
        assert_eq!(trust_level(&mut rec, 2, false, None, "Dogecoin", 1000), None, "no event for green");
        assert_eq!(rec["trust"], "green");
        // The same two hosts, with one of them gone now: yellow.
        trust_level(&mut rec, 1, false, None, "Dogecoin", 1001);
        assert_eq!(rec["trust"], "yellow");
    }

    #[test]
    fn disagreeing_hosts_are_red() {
        let a = ag(500, &[("198.51.100.7:1", 2), ("203.0.113.5:1", 1), ("192.0.2.9:1", 1)]);
        let pk = a.pick(Some(hash(2))).unwrap();
        // The block most hosts name (a new floor or a coin's block takes it); shown red.
        assert_eq!((pk.hash, pk.hosts, pk.split), (hash(1), 2, true));
        // A tie keeps what we follow; with nothing followed, the first-listed lender's block.
        let tie = ag(500, &[("203.0.113.5:1", 1), ("198.51.100.7:1", 2)]);
        assert_eq!(tie.pick(Some(hash(2))).unwrap().hash, hash(2));
        assert_eq!(tie.pick(None).unwrap().hash, hash(1));
        let mut rec = json!({});
        trust_compared(&mut rec, &pk, None, "Dogecoin", 1000);
        let ev = trust_level(&mut rec, 3, false, None, "Dogecoin", 1000);
        assert_eq!(rec["trust"], "red");
        assert!(ev.is_some_and(|x| x.contains("marked red") && x.contains("height 500")));
        // Still red a little later (no second event); once hosts agree again and RED_HOLD has
        // passed, green again, with one event.
        assert_eq!(trust_level(&mut rec, 3, false, None, "Dogecoin", 1100), None);
        let agreed = ag(510, &[("203.0.113.5:1", 1), ("192.0.2.9:1", 1)]).pick(None).unwrap();
        trust_compared(&mut rec, &agreed, None, "Dogecoin", 1200);
        assert_eq!(trust_level(&mut rec, 3, false, None, "Dogecoin", 1200), None, "split seen less than RED_HOLD ago");
        let ev = trust_level(&mut rec, 3, false, None, "Dogecoin", 1000 + RED_HOLD);
        assert_eq!(rec["trust"], "green");
        assert!(ev.is_some_and(|x| x.contains("no longer red")));
    }

    #[test]
    fn far_apart_tips_are_yellow_and_quiet() {
        // A lender behind is caution, not a problem: yellow, and no event.
        let mut rec = json!({"agreed_at": 1000, "agreed_hosts": 2});
        let ev = trust_level(&mut rec, 2, false, Some("lenders disagree on the tip: 10 to 20".into()), "Dogecoin", 1000);
        assert_eq!(rec["trust"], "yellow");
        assert_eq!(rec["hosts"], 2, "the dot shows how many lender hosts vouch");
        assert!(ev.is_none());
        let ev = trust_level(&mut rec, 2, false, None, "Dogecoin", 1000 + RED_HOLD);
        assert_eq!(rec["trust"], "green");
        assert!(ev.is_none());
    }

    #[test]
    fn a_cheap_block_is_taken_and_red_until_it_recovers() {
        let mut rec = json!({});
        let mut events = Vec::new();
        let mut tick = |rec: &mut Value, t: u64| events.extend(trust_level(rec, 1, false, None, "Dogecoin", t));
        tick(&mut rec, 1000);
        assert!(trust_block(&mut rec, 7001, true));
        tick(&mut rec, 1001);
        assert_eq!(rec["trust"], "red");
        assert!(rec["note"].as_str().unwrap().contains("payments from block 7001 on may not be real"));
        // A second cheap block keeps the first height.
        trust_block(&mut rec, 7002, true);
        for i in 0..REF_RECOVER - 1 {
            trust_block(&mut rec, 7003 + i as u32, false);
            tick(&mut rec, 1002 + i);
            assert_eq!(rec["trust"], "red");
        }
        trust_block(&mut rec, 9999, false);
        tick(&mut rec, 2000);
        assert_eq!(rec["trust"], "yellow");
        assert_eq!(events.len(), 2, "one event turning red, one leaving it: {events:?}");
        // Lenders on two hosts agreeing above a cheap block end its mark at once.
        let mut rec = json!({});
        trust_block(&mut rec, 50, true);
        let pk = ag(60, &[("203.0.113.5:1", 1), ("192.0.2.9:1", 1)]).pick(None).unwrap();
        assert!(trust_compared(&mut rec, &pk, None, "Dogecoin", 1000));
        assert!(rec["cheap_from"].is_null());
        // Agreeing below it does not.
        let mut rec = json!({});
        trust_block(&mut rec, 50, true);
        let pk = ag(40, &[("203.0.113.5:1", 1), ("192.0.2.9:1", 1)]).pick(None).unwrap();
        assert!(!trust_compared(&mut rec, &pk, None, "Dogecoin", 1000));
        assert_eq!(rec["cheap_from"], 50);
    }

    /// Bits for a target `n` times easier (n > 0) or harder (n < 0) than `bits`.
    fn scaled(bits: u32, n: i64) -> u32 {
        let t = target_from_bits(bits).unwrap();
        bits_from_target(if n > 0 { t.mul_u64(n as u64).unwrap() } else { t.div_u64((-n) as u64) })
    }

    #[test]
    fn cheap_bits_are_detected() {
        use arcade_chain::params::{DIGIBYTE_MAIN, DOGECOIN_MAIN, LITECOIN_TEST};
        let p = &DOGECOIN_MAIN;
        let recent = 0x1a03_1f2e;
        assert!(!too_cheap(p, recent, recent));
        assert!(!too_cheap(p, scaled(recent, -100), recent), "harder is always fine");
        assert!(!too_cheap(p, scaled(recent, 15), recent));
        assert!(too_cheap(p, scaled(recent, 17), recent));
        // A block at the chain's powLimit (next to no work) is refused.
        assert!(too_cheap(p, p.pow_limit_bits, recent));
        // Not where the chain's own rules allow such blocks.
        assert!(!too_cheap(&LITECOIN_TEST, LITECOIN_TEST.pow_limit_bits, recent));
        assert!(!too_cheap(&DIGIBYTE_MAIN, DIGIBYTE_MAIN.pow_limit_bits, recent));
    }

    #[test]
    fn the_reference_eases_slowly() {
        let recent = 0x1a03_1f2e;
        // A harder block sets it at once.
        assert_eq!(next_ref(recent, scaled(recent, -2)), scaled(recent, -2));
        let t0 = target_from_bits(recent).unwrap();
        let after_1440 = (0..1440).fold(recent, |r, _| next_ref(r, scaled(r, 15)));
        let t1 = target_from_bits(after_1440).unwrap();
        // Blocks each made 15x easier than the reference get in, but move it by about 1/1440
        // each: about e (2.7x) easier after 1440 of them.
        assert!(t1 > t0.mul_u64(2).unwrap() && t1 < t0.mul_u64(3).unwrap(), "{t0:?} -> {t1:?}");
    }

    #[test]
    fn honest_catch_up_passes_the_reference() {
        // A chain whose difficulty falls by half over a few hundred blocks, block to block a
        // little up and down, as Digishield moves: every block passes, no agreement needed.
        let p = &arcade_chain::params::DOGECOIN_MAIN;
        let start = 0x1a03_1f2e;
        let t0 = target_from_bits(start).unwrap();
        let mut r = start;
        for i in 0..600u64 {
            let wobble = if i % 3 == 0 { 9 } else { 11 };
            let t = t0.mul_u64(10 + i / 60).unwrap().div_u64(10).mul_u64(wobble).unwrap().div_u64(10);
            let bits = bits_from_target(t);
            assert!(!too_cheap(p, bits, r), "block {i}");
            r = next_ref(r, bits);
        }
        // Gaps up to MAX_GAP are still read block by block from our tip (no agreement asked).
        assert!(MAX_GAP >= 360 && FLOOR_DEPTH < MAX_GAP);
    }

    /// A block a lender names counts only as the block at its height on the chain followed here.
    #[test]
    fn a_block_counts_only_on_the_chain_followed_here() {
        use arcade_chain::{Block, Hash256, Header, OutPoint};
        let t = crate::sitesvc::tests::setup();
        let p = super::by_key("doge").unwrap();
        let block = |id: u8| Block { id: Hash256([id; 32]), header: Header::parse(&[0u8; 80]), auxpow: None, txs: vec![], sig: None, extra: vec![] };
        let none = std::collections::HashSet::new();
        assert_eq!(super::stand(&t.node, p, 100, &Hash256([1; 32])), Stand::OneHost, "nothing followed yet");
        super::clear(&t.node, p.key);
        super::connect(&t.node, p, 100, &block(1), &none, super::Add::Floor).unwrap();
        super::connect(&t.node, p, 101, &block(2), &none, super::Add::Next).unwrap();
        super::connect(&t.node, p, 102, &block(3), &none, super::Add::Next).unwrap();
        let at = |h: u32, id: u8| super::stand(&t.node, p, h, &Hash256([id; 32]));
        assert_eq!(at(101, 2), Stand::Followed);
        assert_eq!(at(100, 1), Stand::Followed);
        assert_eq!(at(101, 9), Stand::No, "another block at that height");
        assert_eq!(at(102, 2), Stand::No, "our block, at a height that isn't its own");
        assert_eq!(at(103, 9), Stand::No, "above the tip");
        assert_eq!(at(99, 9), Stand::No, "under the floor, and no lender to read its header from");
        // Counted to the tip, and to nothing while the chain shows red.
        assert_eq!(super::counted(&t.node, p, 101), 2);
        assert_eq!(super::counted(&t.node, p, 103), 0);
        assert!(super::confirms(&t.node, p).is_ok());
        let mut rec = super::trust_rec(&t.node, p.key);
        trust_block(&mut rec, 102, true);
        super::put_trust(&t.node, p.key, &rec);
        assert_eq!(super::counted(&t.node, p, 101), 1, "the far easier block on top confirms nothing");
        assert_eq!(super::counted(&t.node, p, 102), 0);
        assert!(super::confirms(&t.node, p).is_err());
        // A coin found in a block is known only while that block is ours.
        let op = OutPoint { txid: Hash256([7; 32]), vout: 0 };
        let k = (p.key.to_string(), op);
        super::CHECKED.lock().unwrap().insert(k.clone(), (5, vec![1], 102, Hash256([3; 32]), false));
        assert!(super::checked_here(&t.node, p, &op).is_some());
        assert!(super::disconnect(&t.node, p).unwrap());
        assert!(super::checked_here(&t.node, p, &op).is_none(), "its block was taken back");
        super::connect(&t.node, p, 102, &block(4), &none, super::Add::Next).unwrap();
        assert!(super::checked_here(&t.node, p, &op).is_none(), "another block is there now");
        super::CHECKED.lock().unwrap().remove(&k);
        super::clear(&t.node, p.key);
    }

    #[test]
    fn deep_blocks_need_two_hosts() {
        use arcade_chain::Hash256;
        let id = Hash256([1; 32]);
        let two = ag(60, &[("203.0.113.5:1", 1), ("192.0.2.9:1", 1)]);
        let apart = ag(60, &[("203.0.113.5:1", 1), ("192.0.2.9:1", 2)]);
        let other = ag(60, &[("203.0.113.5:1", 2), ("192.0.2.9:1", 2)]);
        let alone = ag(60, &[("203.0.113.5:1", 1)]);
        assert_eq!(super::stand_named(Some(&two), &two.answers[0].1), Stand::Named);
        assert_eq!(super::stand_named(Some(&other), &two.answers[0].1), Stand::No);
        assert_eq!(super::stand_named(Some(&apart), &two.answers[0].1), Stand::No);
        assert_eq!(super::stand_named(Some(&alone), &two.answers[0].1), Stand::OneHost, "the other said nothing");
        assert_eq!(super::stand_named(None, &id), Stand::OneHost);
        // A new block: one lender host alone is enough where it is the only one.
        let mine = two.answers[0].1;
        assert!(super::backed(None, 1, &mine, 1));
        assert!(super::backed(Some(&two), 2, &mine, 1));
        assert!(!super::backed(Some(&alone), 2, &mine, 1));
        assert!(super::backed(Some(&alone), 2, &mine, super::ALONE_EXTRA + 1));
        assert!(!super::backed(Some(&other), 2, &mine, 50));
    }

    #[test]
    fn an_old_coin_says_whose_word_it_rests_on() {
        use super::Backing::{Disputed, OneWord, Settled};
        let of = |w: Value| super::backing_of(&json!({"src": "scan", "w": w}));
        assert_eq!((of(json!(null)), super::backing_of(&json!({"src": "scan"}))), (OneWord, OneWord));
        assert_eq!((of(json!("headers")), of(json!("hosts")), of(json!("split"))), (Settled, Settled, Disputed));
        assert_eq!(super::backing_of(&json!({"src": "block"})), Settled);
    }

    /// A coin lenders disagree about stays out of a send (unless picked), and one arcade's word alone is said.
    #[test]
    fn a_send_minds_how_its_coins_are_backed() {
        use arcade_chain::{Hash256, OutPoint};
        let t = crate::sitesvc::tests::setup();
        let p = super::by_key("bel").unwrap();
        let script = arcade_ledger::address::p2pkh_script(&[7; 20]);
        super::put_state_for_test(&t.node, p.key, &json!({"floor": 5_000_000, "tip": 5_000_100}));
        let put = |n: u8, w: Value| {
            let op = OutPoint { txid: Hash256([n; 32]), vout: 0 };
            super::put_row_for_test(&t.node, p.key, &op, &json!({"v": 1_000u64 * n as u64, "s": hex::encode(&script), "h": 1_000, "cb": false, "sp": null, "src": "scan", "w": w}));
            op
        };
        let (two, one, split) = (put(1, json!("hosts")), put(2, json!(null)), put(3, json!("split")));
        let (coins, left_out) = super::undisputed(&t.node, p, &script, |_| false);
        let mut ops: Vec<OutPoint> = coins.iter().map(|u| u.outpoint).collect();
        ops.sort_by_key(|o| o.txid.0);
        assert_eq!((ops, left_out), (vec![two, one], 1));
        assert_eq!(super::spendable(&t.node, p, &script).len(), 3, "it can still be picked");
        let word = |ops: &[OutPoint]| super::backing_word(&t.node, p, ops).map(|c| c["level"].clone());
        assert_eq!((word(&[two]), word(&[two, one]), word(&[one, split])), (None, Some(json!("yellow")), Some(json!("red"))));
        // What a website's list and an RPC program's rows say of them.
        for (op, name, safe) in [(&two, None, true), (&one, Some("one_word"), true), (&split, Some("disputed"), false)] {
            let listed = crate::sitesvc::lent_row(&t.node, p, op, 1, 1_000, 7);
            assert_eq!((listed["backing"].as_str(), listed["confirmations"].as_u64()), (name, Some(7)));
            let mut row = json!({"safe": true});
            super::stands_on(&t.node, p, &mut row, op, 1_000, false);
            assert_eq!((row["backing"].as_str(), row["safe"].as_bool(), row["from"].as_str()), (name, Some(safe), Some("lender")));
        }
        // One read from a lender's address index, not kept: as that lender's block stood.
        let lent = OutPoint { txid: Hash256([4; 32]), vout: 0 };
        for (one_host, level) in [(true, Some(json!("yellow"))), (false, None)] {
            super::CHECKED.lock().unwrap().insert((p.key.to_string(), lent), (5, vec![1], 1_000, Hash256([3; 32]), one_host));
            assert_eq!(word(&[lent]), level);
        }
        super::CHECKED.lock().unwrap().remove(&(p.key.to_string(), lent));
    }

    /// Lenders behind relays add nothing to what a direct one says, but what they say against it is heard.
    #[test]
    fn relayed_lenders_can_object_but_not_vouch() {
        let r = super::RELAYED;
        let list = |hosts: &[&str]| hosts.iter().enumerate().map(|(i, h)| (format!("l{i}"), h.to_string())).collect::<Vec<_>>();
        let asked = |hosts: &[&str]| super::to_compare(list(hosts)).into_iter().map(|x| x.1).collect::<Vec<_>>();
        assert_eq!(asked(&[r, "a", "a", r, "b", r, r]), ["a", "b", r, r, r]);
        assert_eq!(asked(&[r, r]), [r, r], "all of them when nobody is reached directly");
        for (hosts, n) in [(&["a", r][..], 1), (&["a", "b", r, r], 2), (&[r, r], 1), (&["a"], 1), (&[], 0)] {
            assert_eq!(super::voices(hosts.iter().copied()), n, "{hosts:?}");
        }
        let said = |v: &[(&str, u8)]| super::Agreement { height: 60, at: 0, asked: v.len(), answers: v.iter().map(|(h, b)| (h.to_string(), arcade_chain::Hash256([*b; 32]))).collect(), relayed: Vec::new() };
        let (mine, theirs) = (arcade_chain::Hash256([1; 32]), arcade_chain::Hash256([2; 32]));
        let pk = said(&[("a", 1), (r, 1), (r, 1)]).pick(Some(mine)).unwrap();
        assert_eq!((pk.hash, pk.hosts, pk.split), (mine, 1, false), "one host's word still");
        let ag = said(&[("a", 1), (r, 2), (r, 2)]);
        let pk = ag.pick(Some(theirs)).unwrap();
        assert_eq!((pk.hash, pk.hosts, pk.split, pk.others), (mine, 1, true, 1), "never the relayed ones' block over a direct one's");
        assert_eq!(super::stand_named(Some(&ag), &mine), Stand::No);
        assert!(!super::backed(Some(&ag), 1, &mine, 50), "money waits");
        let mut rec = json!({});
        super::trust_compared(&mut rec, &pk, Some(mine), "Dogecoin", 1_000);
        assert_eq!((rec["split_seen"].as_u64(), rec["split_money"].as_u64()), (Some(1_000), Some(1_000)));
        assert_eq!(super::named_backing(Some(&ag), &mine), None, "an older coin there: one lender's word");
        assert_eq!(super::named_backing(Some(&said(&[("a", 1), ("b", 2)])), &mine), Some("split"));
        assert_eq!(super::named_backing(Some(&said(&[("a", 1), ("b", 1), (r, 2)])), &mine), Some("hosts"));
        // Two direct ones outweigh them; the light still shows it.
        let ag = said(&[("a", 1), ("b", 1), (r, 2)]);
        assert!(super::backed(Some(&ag), 2, &mine, 1));
        let mut rec = json!({});
        super::trust_compared(&mut rec, &ag.pick(Some(mine)).unwrap(), Some(mine), "Dogecoin", 1_000);
        assert_eq!((rec["split_seen"].as_u64(), rec["split_money"].as_u64()), (Some(1_000), None));
        // Only relayed ones: any that differ are heard, not just the quickest.
        assert_eq!(super::stand_named(Some(&said(&[(r, 1), (r, 2)])), &mine), Stand::No);
        assert!(super::backed(Some(&said(&[(r, 1), (r, 1)])), 1, &mine, 1));
        assert_eq!(super::agree_height(&[("a".into(), 1_000_000), (r.into(), 5)]), Some(1_000_000 - super::FLOOR_DEPTH), "nor do they move where it looks");
    }

    #[test]
    fn unchecked_work_confirms_nothing() {
        use arcade_chain::pow::U256;
        let w = |n: u64| U256([n, 0, 0, 0]);
        let min = w(1);
        // As DigiByte: two blocks in five carry work checked here.
        let usual: Vec<U256> = (0..200).map(|i| if i % 5 < 2 { w(1001) } else { min }).collect();
        assert_eq!(super::proven_blocks(min, &usual, &[min; 50]), 0, "blocks of no checked work");
        assert_eq!(super::proven_blocks(min, &usual, &[w(1001)]), 1);
        assert_eq!(super::proven_blocks(min, &usual, &usual[..10]), 10, "never more than the blocks there are");
        assert_eq!(super::proven_blocks(min, &usual[..50], &[w(1001)]), 0, "too few blocks to measure by");
        assert_eq!(super::proven_blocks(min, &[min; 200], &[w(1001)]), 0, "nothing checked to measure by");
    }

    #[test]
    fn a_red_chain_counts_less() {
        let now = 10_000;
        assert_eq!(super::counts_to(&json!({}), 50, now), Some(50));
        assert_eq!(super::counts_to(&json!({"cheap_from": 40}), 50, now), Some(39));
        assert_eq!(super::counts_to(&json!({"split_money": now - 1}), 50, now), None);
        assert_eq!(super::counts_to(&json!({"split_money": now - RED_HOLD}), 50, now), Some(50));
        // One lender that names another block doesn't stop payments the others confirm; a tie, a lone lender against
        // another, or most hosts against the block kept here do.
        let ask = |a: &[(&str, u8)], ours: Option<u8>| {
            let ag = super::Agreement { height: 9, at: now, asked: a.len(), answers: a.iter().map(|(h, x)| (h.to_string(), Hash256([*x; 32]))).collect(), relayed: Vec::new() };
            let ours = ours.map(|x| Hash256([x; 32]));
            let mut rec = json!({});
            super::trust_compared(&mut rec, &ag.pick(ours).unwrap(), ours, "Dogecoin", now);
            assert_eq!(rec["split_seen"].as_u64(), Some(now), "shown in every case");
            super::counts_to(&rec, 50, now)
        };
        assert_eq!(ask(&[("a", 1), ("b", 1), ("x", 2)], Some(1)), Some(50));
        assert_eq!(ask(&[("a", 1), ("x", 2)], Some(1)), None);
        assert_eq!(ask(&[("a", 1), ("b", 1), ("x", 2), ("y", 2)], Some(1)), None);
        assert_eq!(ask(&[("a", 2), ("b", 2), ("x", 1)], Some(1)), None);
        // Relayed lenders against it are one voice however many blocks they name, and none beside a host that says so too;
        // two hosts are two, on one block or on two.
        let r = super::RELAYED;
        assert_eq!(ask(&[("a", 1), ("b", 1), (r, 2), (r, 3)], Some(1)), Some(50));
        assert_eq!(ask(&[("a", 1), ("b", 1), ("x", 2), (r, 2)], Some(1)), Some(50));
        assert_eq!(ask(&[("a", 1), ("b", 1), ("x", 2), (r, 3)], Some(1)), Some(50));
        assert_eq!(ask(&[("a", 1), ("b", 1), ("x", 2), ("y", 3)], Some(1)), None);
        // An older coin's block, with none kept here: the same.
        assert_eq!(ask(&[("a", 1), ("b", 1), ("x", 2)], None), Some(50));
        assert_eq!(ask(&[("a", 1), ("x", 2)], None), None);
    }

    #[test]
    fn switches() {
        assert!(chain_on(&json!({"on": true, "off": []}), "doge"));
        assert!(!chain_on(&json!({"on": true, "off": ["doge"]}), "doge"));
        assert!(!chain_on(&json!({"on": false, "off": []}), "doge"));
        assert!(chain_on(&json!({}), "ltc"));
    }
}
