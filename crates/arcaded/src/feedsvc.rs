//! The public feed (docs/compat/MSG.md §1-2): posts (type 4, any channel) and feed acts
//! (type 7), resolved as the original's feedview.py does, with V1.0's stricter tip rule.
//!
//! - DELETE / EDIT count only from the post's own author (latest wins).
//! - Opinions (like, unlike, dislike, undislike): each person's latest stands.
//! - SHARE counts unless its own author later deleted the share.
//! - TIP: what the act's transaction paid to the post author's address (V1.0: only that),
//!   not from the author themself. Totals are kept per coin.
//! - REPLY: threaded by target, oldest first; replies are posts' children and can be acted on.
//! - Score = likes − dislikes + shares + Σ(2 + log10(1 + coins)); hot = (1 + score)/((age_h + 2)^1.5).
//! - Muting hides the words only (counts and order stay); V1.0 can also hide muted authors or
//!   everyone outside your contacts.

use crate::node::Node;
use arcade_ledger::messages as m;
use arcade_msg::public::{Act, FeedAct, Post};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// A row read from ledger chain `p`: addresses as their person's home-chain address (crate::hometag::person_home: one
/// person, whichever chain they wrote on; an address no person is known for stays as it is), its chain `c`, and its order key `o`: its block's time (chains side by side by time, not by their heights),
/// what is waiting last. `times` caches block times by (chain, height).
fn norm(node: &Node, mut v: Value, p: &'static arcade_chain::params::ChainParams, times: &mut BTreeMap<(u16, u64), u64>) -> Value {
    let c = p.chain_no;
    if let Some(a) = v["from"].as_str().map(|a| crate::hometag::home_on(node, p, a)) {
        v["from"] = json!(a);
    }
    if let Some(outs) = v["outs"].as_array() {
        let outs: Vec<Value> = outs.iter().map(|o| json!([o[0].as_str().map(|a| crate::hometag::home_on(node, p, a)), o[1]])).collect();
        v["outs"] = json!(outs);
    }
    let h = v["h"].as_u64().unwrap_or(0);
    v["c"] = json!(c);
    let o = if h == 0 {
        u64::MAX
    } else {
        // Time first, then the height within the chain (blocks of one second keep their order).
        // (Rows read from a lender carry their block's time: this arcade may not have the header yet.)
        let t = match v["_t"].as_u64() {
            Some(t) => t,
            None => *times.entry((c, h)).or_insert_with(|| block_time(node, c, h as u32)),
        };
        t.saturating_mul(1 << 24).saturating_add(h & 0xff_ffff)
    };
    v["o"] = json!(o);
    v
}

/// A messages table's rows from every ledger chain (HOMECHAIN.md phase 3: the old home's posts and acts stay readable
/// as history), oldest chain first, each [`norm`]ed.
pub(crate) fn ledger_rows(node: &Node, table: &str) -> Vec<Value> {
    let mut times = BTreeMap::new();
    let mut out = Vec::new();
    for p in node.ledger_chains() {
        for v in chain_rows(node, p, table) {
            out.push(norm(node, v, p, &mut times));
        }
    }
    // One order across the chains (follows settle the newest act last; the feed reads `o` too).
    out.sort_by_key(|v| v["o"].as_u64().unwrap_or(u64::MAX));
    out
}

/// One messages table of one ledger chain: this arcade's own rows, or, where it can't read the chain for itself yet,
/// what arcades that keep it hold (crate::lentrows).
/// what arcades that keep it hold besides (crate::lentrows): one row per txid, this arcade's own first.
fn chain_rows(node: &Node, p: &'static arcade_chain::params::ChainParams, table: &str) -> Vec<Value> {
    let own = m::rows(&node.chain, table, p.chain_no).unwrap_or_default();
    let t = if table == m::POST { "post" } else if table == m::ACT { "act" } else { return own };
    if !crate::lentrows::lent(node, p) {
        return own;
    }
    crate::lentrows::merged(own, crate::lentrows::rows(node, p, t))
}

/// The acts on `target` from every ledger chain, [`norm`]ed and in one order (oldest first).
pub(crate) fn ledger_acts_on(node: &Node, target: &str) -> Vec<Value> {
    let mut times = BTreeMap::new();
    let on = |p: &'static arcade_chain::params::ChainParams| -> Vec<Value> {
        let own = m::acts_on(&node.chain, p.chain_no, target);
        if !crate::lentrows::lent(node, p) {
            return own;
        }
        crate::lentrows::merged(own, crate::lentrows::rows(node, p, "act").into_iter().filter(|a| a["target"] == target).collect())
    };
    let mut out: Vec<Value> = node.ledger_chains().into_iter().flat_map(|p| on(p).into_iter().map(move |v| (p, v))).collect::<Vec<_>>()
        .into_iter().map(|(p, v)| norm(node, v, p, &mut times)).collect();
    out.sort_by_key(|v| v["o"].as_u64().unwrap_or(u64::MAX));
    out
}

/// A post by txid on any ledger chain: (its chain, the row [`norm`]ed).
fn find_post(node: &Node, txid: &str) -> Option<(u16, Value)> {
    let mut times = BTreeMap::new();
    node.ledger_chains().into_iter().rev().find_map(|p| {
        let v = m::post(&node.chain, p.chain_no, txid)
            .or_else(|| crate::lentrows::lent(node, p).then(|| crate::lentrows::rows(node, p, "post").into_iter().find(|v| v["txid"] == txid)).flatten());
        v.map(|v| (p.chain_no, norm(node, v, p, &mut times)))
    })
}

/// Acts waiting in the mempool, and posts too (shown at once, read live each time).
/// The feed acts still waiting for a block (follows.rs reads them too).
pub(crate) fn pending_acts(node: &Node) -> Vec<Value> {
    pending(node).1
}

fn pending(node: &Node) -> (Vec<Value>, Vec<Value>) {
    let (mut posts, mut acts) = (Vec::new(), Vec::new());
    let p = node.ledger_home();
    for (tx, atx) in crate::claims::pending_arcade(node) {
        let Some(a) = m::arcm_of(&atx.payload) else { continue };
        let txid = tx.txid.to_hex();
        match a.get(5) {
            Some(&arcade_msg::envelope::GROUP) => {
                if let Some(post) = Post::parse(a) {
                    let mut v = json!({"txid": txid, "from": node.home_address(&atx.sender), "channel": post.channel, "nick": post.nick, "text": post.text, "h": 0, "p": 0, "o": u64::MAX});
                    if let Some(f) = &post.file {
                        v["file"] = json!({"name": f.name, "type": f.mime, "size": f.bytes.len()});
                    }
                    posts.push(v);
                }
            }
            Some(&arcade_msg::envelope::FEED_ACT) => {
                if let Some(act) = FeedAct::parse(a) {
                    let outs: Vec<Value> = tx.outputs.iter().filter_map(|o| arcade_ledger::address::address_of(&o.script_pubkey, p).filter(|ad| *ad != atx.sender).map(|ad| json!([node.home_address(&ad), o.value]))).collect();
                    acts.push(json!({"txid": txid, "from": node.home_address(&atx.sender), "kind": act.act as u8, "target": act.target, "text": act.text, "outs": outs, "h": 0, "o": u64::MAX}));
                }
            }
            _ => {}
        }
    }
    (posts, acts)
}

/// [`author`] for a post written on chain number `c`: the tag shown is the one the author holds on that chain (tags per
/// chain, Martin 2026-11-18), with its full name (`alice.doge`) and label (`@alice · DOGE`); else the usual one.
fn author_on(node: &Node, address: &str, c: Option<u64>, cache: &mut BTreeMap<String, Value>) -> Value {
    let mut v = author(node, address, cache);
    let on = c.and_then(|c| crate::hometag::tag_chains(node).into_iter().find(|p| p.chain_no as u64 == c));
    if let Some(p) = on {
        // The tag the author's person holds on that chain: their proven address there, or the same key where allowed.
        if let Some(t) = crate::hometag::tag_on(node, p, address) {
            v["tag"] = json!(t);
            v["full"] = json!(crate::hometag::qualified(p, &t));
            v["label"] = json!(crate::hometag::label(p, &t));
        }
    }
    v
}

/// Who an address is on the home chain: @tag and published name.
fn author(node: &Node, address: &str, cache: &mut BTreeMap<String, Value>) -> Value {
    if let Some(v) = cache.get(address) {
        return v.clone();
    }
    let tag = crate::hometag::of_address(node, address);
    // The home chain's profile first, then an older chain's (each at the person's own address there).
    let prof = crate::msgsvc::profile_of(node, address, |_, _, _| true).map(|(_, _, v)| v);
    let v = json!({"address": address, "tag": tag, "name": prof.as_ref().map(|p| p["name"].clone()), "pfp": prof.as_ref().map(|p| p["pfp"].clone()), "key": prof.as_ref().map(|p| p["pubkey"].clone())});
    cache.insert(address.to_string(), v.clone());
    v
}

/// Everything resolved for one post (or reply): counts, edits, tips, my opinion, replies.
struct Resolved {
    hidden: bool,
    text: Option<String>,
    likes: usize,
    dislikes: usize,
    shares: usize,
    tips: u64,
    tip_count: usize,
    mine: Option<&'static str>,
    replies: Vec<Value>,
}

fn resolve(post_txid: &str, post_author: &str, acts: &[Value], me: &str) -> Resolved {
    let on: Vec<&Value> = acts.iter().filter(|a| a["target"] == post_txid).collect();
    let k = |a: &Value| a["kind"].as_u64().unwrap_or(0) as u8;
    let order = |a: &Value| (a["o"].as_u64().or_else(|| a["h"].as_u64().filter(|h| *h > 0)).unwrap_or(u64::MAX), a["txid"].as_str().unwrap_or("").to_string());
    let latest = |kind: u8| on.iter().filter(|a| k(a) == kind && a["from"] == post_author).max_by_key(|a| order(a)).copied();
    let hidden = latest(Act::Delete as u8).is_some();
    let text = latest(Act::Edit as u8).and_then(|a| a["text"].as_str().map(String::from));
    // Opinions: the latest of each person's like/unlike/dislike/undislike.
    let mut op: BTreeMap<String, (u8, (u64, String))> = BTreeMap::new();
    for a in on.iter().filter(|a| matches!(k(a), 1 | 2 | 8 | 9)) {
        let who = a["from"].as_str().unwrap_or("").to_string();
        let o = order(a);
        if op.get(&who).is_none_or(|x| o > x.1) {
            op.insert(who, (k(a), o));
        }
    }
    let likes = op.values().filter(|x| x.0 == 1).count();
    let dislikes = op.values().filter(|x| x.0 == 8).count();
    let mine = op.get(me).map(|x| match x.0 {
        1 => "like",
        8 => "dislike",
        _ => "none",
    });
    // Shares, unless the sharer deleted their share.
    let shares = on
        .iter()
        .filter(|a| k(a) == Act::Share as u8)
        .filter(|s| !acts.iter().any(|d| k(d) == Act::Delete as u8 && d["target"] == s["txid"] && d["from"] == s["from"]))
        .count();
    // Tips: confirmed, not from the author, paid to the author's address.
    let mut tips = 0u64;
    let mut tip_count = 0;
    for t in on.iter().filter(|a| k(a) == Act::Tip as u8 && a["h"].as_u64().unwrap_or(0) > 0 && a["from"] != post_author) {
        let paid: u64 = t["outs"].as_array().map(|o| o.iter().filter(|x| x[0] == post_author).filter_map(|x| x[1].as_u64()).sum()).unwrap_or(0);
        if paid > 0 {
            tips += paid;
            tip_count += 1;
        }
    }
    let replies = on.iter().filter(|a| k(a) == Act::Reply as u8).map(|a| (*a).clone()).collect();
    Resolved { hidden, text, likes, dislikes, shares, tips, tip_count, mine, replies }
}

fn score(r: &Resolved) -> f64 {
    let tip_value: f64 = if r.tip_count > 0 { r.tip_count as f64 * 2.0 + (1.0 + r.tips as f64 / 1e8).log10() } else { 0.0 };
    r.likes as f64 - r.dislikes as f64 + r.shares as f64 + tip_value
}

pub struct View {
    pub order: String,
    /// One post (and its replies) by txid.
    pub txid: Option<String>,
    pub channel: Option<String>,
    pub author: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

/// The feed: posts (with their replies threaded under them), resolved and ordered.
pub fn feed(node: &Node, v: &View) -> Result<Value, String> {
    let mut posts = ledger_rows(node, m::POST);
    let mut acts = ledger_rows(node, m::ACT);
    let (pp, pa) = pending(node);
    let known: BTreeSet<String> = posts.iter().filter_map(|p| p["txid"].as_str().map(String::from)).collect();
    posts.extend(pp.into_iter().filter(|p| !known.contains(p["txid"].as_str().unwrap_or(""))));
    let known_acts: BTreeSet<String> = acts.iter().filter_map(|a| a["txid"].as_str().map(String::from)).collect();
    acts.extend(pa.into_iter().filter(|a| !known_acts.contains(a["txid"].as_str().unwrap_or(""))));
    let me = crate::msgsvc::sender_key(node).map(|(a, _, _)| a).unwrap_or_default();
    // Muted accounts kept by address (any chain's form) or messaging key: addresses as the home chain's.
    let muted: BTreeMap<String, u64> = crate::msgsvc::mutes(node).into_iter().map(|(k, v)| (node.home_address(&k), v)).collect();
    let settings = settings(node);
    let friends = friend_addresses(node);
    let following: BTreeSet<String> = if v.order == "following" { crate::follows::following_of(node, &me).into_iter().collect() } else { BTreeSet::new() };
    let mut cache = BTreeMap::new();
    let now = arcade_app::now();
    let render = |node: &Node, p: &Value, cache: &mut BTreeMap<String, Value>, depth: usize| -> Option<Value> {
        fn go(node: &Node, p: &Value, acts: &[Value], me: &str, muted: &BTreeMap<String, u64>, cache: &mut BTreeMap<String, Value>, depth: usize) -> Option<Value> {
            let txid = p["txid"].as_str()?;
            let from = p["from"].as_str()?;
            let r = resolve(txid, from, acts, me);
            if r.hidden {
                return None;
            }
            let replies: Vec<Value> = if depth < 6 {
                let mut rs = r.replies.clone();
                rs.sort_by_key(|a| a["o"].as_u64().or_else(|| a["h"].as_u64().filter(|h| *h > 0)).unwrap_or(u64::MAX));
                rs.iter().filter_map(|a| go(node, &json!({"txid": a["txid"], "from": a["from"], "text": a["text"], "h": a["h"], "o": a["o"], "c": a["c"]}), acts, me, muted, cache, depth + 1)).collect()
            } else {
                vec![]
            };
            let is_muted = muted.contains_key(from);
            Some(json!({
                "txid": txid, "author": author_on(node, from, p["c"].as_u64(), cache), "channel": p["channel"], "nick": p["nick"],
                "text": if is_muted { Value::Null } else { json!(r.text.clone().unwrap_or_else(|| p["text"].as_str().unwrap_or("").to_string())) },
                "edited": r.text.is_some(), "muted": is_muted, "file": p["file"], "height": p["h"],
                // The chain it is written on (a:// ARCADE, p:// Pepecoin testnet), for a badge.
                "chain": p["c"].as_u64().and_then(|c| crate::chains::all().into_iter().chain(crate::arcsvc::defined()).find(|x| x.chain_no as u64 == c)).map(|x| x.key),
                "likes": r.likes, "dislikes": r.dislikes, "shares": r.shares, "tips": r.tips, "tip_count": r.tip_count,
                "mine": from == me, "my_opinion": r.mine, "score": score(&r), "replies": replies,
            }))
        }
        go(node, p, &acts, &me, &muted, cache, depth)
    };
    let mut out: Vec<(f64, u64, Value)> = Vec::new();
    for p in &posts {
        let from = p["from"].as_str().unwrap_or("");
        if v.channel.as_deref().is_some_and(|ch| p["channel"] != ch) || v.author.as_deref().is_some_and(|a| !crate::hometag::same_key(a, from)) || v.txid.as_deref().is_some_and(|t| p["txid"] != t) {
            continue;
        }
        if (settings["hide_muted"] == true && muted.contains_key(from)) || (settings["contacts_only"] == true && from != me && !friends.contains(from)) {
            continue;
        }
        if v.order == "friends" && from != me && !friends.contains(from) {
            continue;
        }
        // Following (2026-11-12): posts by the accounts this wallet follows, and its own.
        if v.order == "following" && from != me && !following.contains(from) {
            continue;
        }
        let Some(mut row) = render(node, p, &mut cache, 0) else {
            if v.txid.is_some() {
                return Ok(json!({"posts": [], "total": 0, "deleted": true}));
            }
            continue;
        };
        let h = p["h"].as_u64().unwrap_or(0);
        let pc = p["c"].as_u64().map(|c| c as u16).unwrap_or(node.ledger_home().chain_no);
        // Age from the block's time (as the original), 0 while waiting.
        let age_h = if h == 0 { 0.0 } else { now.saturating_sub(block_time(node, pc, h as u32)) as f64 / 3600.0 };
        let hot = (1.0 + row["score"].as_f64().unwrap_or(0.0)) / (age_h + 2.0).powf(1.5);
        row["age_hours"] = json!(age_h);
        let o = p["o"].as_u64().unwrap_or(u64::MAX);
        let newest = o; // block time, then height (waiting ones newest)
        out.push((hot, newest, row));
    }
    if v.order == "popular" {
        out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(b.1.cmp(&a.1)));
    } else {
        out.sort_by(|a, b| b.1.cmp(&a.1));
    }
    let total = out.len();
    let page: Vec<Value> = out.into_iter().skip(v.offset).take(v.limit).map(|x| x.2).collect();
    Ok(json!({"posts": page, "total": total, "offset": v.offset, "order": v.order}))
}

fn block_time(node: &Node, cc: u16, h: u32) -> u64 {
    node.chain.hash_at(cc, h).ok().flatten().and_then(|hash| node.chain.header(cc, &hash).ok().flatten()).map(|r| r.header.time as u64).unwrap_or(0)
}

/// Channels with their post counts.
pub fn channels(node: &Node) -> Value {
    let mut n: BTreeMap<String, usize> = BTreeMap::new();
    for p in ledger_rows(node, m::POST) {
        *n.entry(p["channel"].as_str().unwrap_or("main").to_string()).or_default() += 1;
    }
    json!(n.into_iter().map(|(k, v)| json!({"channel": k, "posts": v})).collect::<Vec<_>>())
}

/// Addresses of people in our contacts (their stated address or the one saved).
fn friend_addresses(node: &Node) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for c in crate::msgsvc::contacts_list(node).as_array().cloned().unwrap_or_default() {
        if let Some(a) = c["address"].as_str().filter(|a| !a.is_empty()) {
            out.insert(node.home_address(a));
        }
    }
    out
}

pub fn settings(node: &Node) -> Value {
    node.app.store.read(|r| r.get(arcade_app::META, b"feed_settings")).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or(json!({"hide_muted": false, "contacts_only": false}))
}

pub fn set_settings(node: &Node, v: &Value) -> Result<Value, String> {
    let s = json!({"hide_muted": v["hide_muted"] == true, "contacts_only": v["contacts_only"] == true});
    node.app.store.write(|w| w.put(arcade_app::META, b"feed_settings", s.to_string().as_bytes())).map_err(|e| e.to_string())?;
    Ok(s)
}

/// Post publicly (needs a @tag, as the original).
pub fn post(node: &Node, text: &str, channel: &str, file: Option<arcade_msg::content::File>) -> Result<Value, String> {
    let (_, tag, _) = crate::msgsvc::sender_key(node)?;
    let Some(_tag) = tag else { return Err("claim a @tag first: public posts show your @tag".into()) };
    let p = make_post(text, channel, file)?;
    let (txids, fee) = crate::msgsvc::send_payloads(node, &p.payloads())?;
    Ok(json!({"txid": txids[0], "txids": txids, "fee": fee}))
}

/// A public post's record, checked as feed.post checks it.
pub(crate) fn make_post(text: &str, channel: &str, file: Option<arcade_msg::content::File>) -> Result<Post, String> {
    if text.trim().is_empty() && file.is_none() {
        return Err("write something".into());
    }
    if file.as_ref().is_some_and(|f| f.bytes.len() > 1 << 20) {
        return Err("files on public posts are at most 1 MB".into());
    }
    let ch = channel.trim().to_lowercase();
    if ch.len() > 24 {
        return Err("a channel name is at most 24 characters".into());
    }
    Ok(Post { channel: if ch.is_empty() { "main".into() } else { ch }, nick: String::new(), text: text.to_string(), file })
}

/// A feed act's kind by name (feed.act's `kind`).
pub(crate) fn act_kind(kind: &str) -> Result<Act, String> {
    Ok(match kind {
        "like" => Act::Like,
        "unlike" => Act::Unlike,
        "dislike" => Act::Dislike,
        "undislike" => Act::Undislike,
        "reply" => Act::Reply,
        "share" => Act::Share,
        "edit" => Act::Edit,
        "delete" => Act::Delete,
        "tip" => Act::Tip,
        _ => return Err(format!("unknown act {kind}: like, unlike, dislike, undislike, reply, share, edit, delete, tip")),
    })
}

/// A post or reply a tip is for, in a block.
struct Tipped {
    p: &'static arcade_chain::params::ChainParams,
    /// Its row, [`norm`]ed.
    row: Value,
    /// Read from a lender (crate::lentrows): its table there and its key.
    lent: Option<(&'static str, Vec<u8>)>,
}

/// The post or reply `target`: this arcade's own row on any ledger chain first, else a lender's.
fn tipped(node: &Node, target: &str) -> Option<Tipped> {
    let mut times = BTreeMap::new();
    let chains: Vec<_> = node.ledger_chains().into_iter().rev().collect();
    for &p in &chains {
        let own = m::post(&node.chain, p.chain_no, target).or_else(|| m::rows(&node.chain, m::ACT, p.chain_no).unwrap_or_default().into_iter().find(|a| a["txid"] == target));
        if let Some(v) = own {
            return Some(Tipped { p, row: norm(node, v, p, &mut times), lent: None });
        }
    }
    chains.into_iter().filter(|p| crate::lentrows::lent(node, p)).find_map(|p| {
        ["post", "act"].into_iter().find_map(|t| crate::lentrows::find(node, p, t, target).map(|(k, v)| Tipped { p, row: norm(node, v, p, &mut times), lent: Some((t, k)) }))
    })
}

/// Whether arcades asked now back that `t` (the post or reply `target`, read from a lender) is by `author`: the row at its
/// place on the chain, from several. Err when one has another author or something else there; the caution when one alone
/// could be heard. A row of this arcade's own asks nobody.
fn author_word(node: &Node, t: &Tipped, target: &str, author: &str) -> Result<Option<Value>, String> {
    let Some((table, key)) = &t.lent else { return Ok(None) };
    let at = <[u8; 8]>::try_from(key.as_slice()).map(u64::from_be_bytes).ok().filter(|k| k >> 32 > 0).ok_or("where this post is on the chain can't be told, so nothing is paid: tip them by address")?;
    let ix = crate::lentrows::index_of(t.p, table);
    // A place past every arcade's own height, or past the chain as it is followed here, can't be checked.
    if crate::shares::index_holders(node, t.p.net, ix).iter().map(|h| h.1).max().is_some_and(|top| at >> 32 > top + 10) {
        return Err("this post says it is past the newest block known here, so nothing is paid: try again in a few minutes, or tip them by address".into());
    }
    let q = json!({"chain": t.p.key, "table": table, "after": format!("{:016x}", at - 1), "limit": 1, "local": true});
    let read = |r: Result<Value, String>| r.ok().and_then(|v| author_said(node, t.p, target, at >> 32, &v));
    let said = crate::shares::ask_direct_at(node, t.p, ix, "explorer.msg_rows", &q, at >> 32, (5, 3), 6000, read);
    if said.iter().any(|a| a != author) {
        return Err("the arcades asked don't agree on who wrote this post, so nothing is paid: tip them by address".into());
    }
    if said.len() < 2 {
        return Ok(Some(crate::shares::caution(crate::shares::Trust::Yellow, "Fewer than two arcades could confirm who wrote this post. Make sure it is theirs before you tip.")));
    }
    Ok(None)
}

/// Who an arcade's `explorer.msg_rows` answer for the row at `target`'s place says wrote it ("": it has something else, or
/// nothing, there). None: it says nothing, or hasn't read that far.
fn author_said(node: &Node, p: &'static arcade_chain::params::ChainParams, target: &str, height: u64, v: &Value) -> Option<String> {
    let row = v["rows"].as_array()?.first().map(|r| r["v"].clone()).unwrap_or_default();
    if row["txid"] == target {
        return norm(node, row.clone(), p, &mut BTreeMap::new())["from"].as_str().map(String::from);
    }
    (v["indexed"].as_u64().is_none_or(|h| h >= height)).then(String::new)
}

/// Who a tip on `target` pays: the post's sender, or a reply's (the home chain's form).
fn tip_author(node: &Node, target: &str) -> Result<(String, Tipped), String> {
    let t = tipped(node, target).ok_or("that post isn't in a block yet; tip it once it is")?;
    let a = t.row["from"].as_str().ok_or("the post's author can't be read")?.to_string();
    // An author no person is known for (another chain's address whose holder's wallet proofs don't name it): never paid
    // by a guess.
    if crate::hometag::address_on(node.ledger_home(), &a).as_deref() != Some(a.as_str()) {
        return Err(format!("the post's author ({a}) isn't known on {}: tip them by address", node.ledger_home().name));
    }
    Ok((a, t))
}

/// The output script a tip on chain `coin` to the author of post `target` pays (crate::hometag::pay_address: the
/// author's own address there, proven or by the same-key rule; refused otherwise), and a caution where one arcade's word
/// alone says who that is.
pub(crate) fn tip_script(node: &Node, coin: &'static arcade_chain::params::ChainParams, target: &str) -> Result<(Vec<u8>, Option<Value>), String> {
    let (author, t) = tip_author(node, target)?;
    let home = node.ledger_home();
    let tag = crate::hometag::of_address(node, &author).unwrap_or_default();
    let at = crate::hometag::pay_address(node, coin, home, &tag, &author)?;
    // (The author is an address, not a name: only who wrote the post, and which address they proved, rest on others.)
    let word = author_word(node, &t, target, &author)?;
    let script = arcade_ledger::address::script_for_address(coin, &at).ok_or_else(|| format!("the author's address {at} doesn't read"))?;
    Ok((script, word))
}

/// `feed.tip_to`: what a tip on `target` would pay with and whom, as feed.act would do it right now (the same author
/// lookup, the same write chain: run under the same `chain`). The window asks this before it shows a tip's card, so the
/// card names the coin (and whether it is a real one) and the person paid: an app picks both the post and the chain.
pub fn tip_to(node: &Node, target: &str) -> Result<Value, String> {
    if hex::decode(target).map(|b| b.len()) != Ok(32) {
        return Err("target is a post's txid".into());
    }
    let (author, _) = tip_author(node, target)?;
    let p = crate::msgsvc::active_write_chain(node);
    let unit = crate::explorer::unit(p);
    if unit.is_empty() {
        return Err(format!("{}'s coin has no name here: a tip there can't be shown, so it isn't sent", p.name));
    }
    // Where the tip goes, by the lookup feed.act makes; what can't be paid is said now, not after the card.
    let (script, word) = tip_script(node, p, target)?;
    let to = arcade_ledger::address::wallet_address_of(&script, p).ok_or("the author's address there can't be shown")?;
    Ok(json!({"caution": word, "to": to, "tag": crate::hometag::of_address(node, &author), "chain": p.key, "name": p.name, "unit": unit, "test": p.key.ends_with("test")}))
}

/// A feed act on a post or reply. Tips pay `amount` (satoshis) to the post's author in the same transaction.
pub fn act(node: &Node, kind: &str, target: &str, text: &str, amount: u64) -> Result<Value, String> {
    let act = act_kind(kind)?;
    if hex::decode(target).map(|b| b.len()) != Ok(32) {
        return Err("target is a post's txid".into());
    }
    let mut extra = Vec::new();
    if act == Act::Tip {
        if amount == 0 {
            return Err("a tip needs an amount".into());
        }
        // Paid on the chain the act is written on, to the author's own address there.
        let (script, _) = tip_script(node, crate::msgsvc::active_write_chain(node), target)?;
        extra.push(arcade_wallet::tx::TxOutSpec { value: amount, script });
    }
    let fa = FeedAct { act, target: target.to_string(), text: text.to_string() };
    let (txids, fee) = crate::msgsvc::send_payloads_with(node, &[fa.encode()], extra)?;
    Ok(json!({"txid": txids[0], "fee": fee}))
}

pub fn file(node: &Node, txid: &str) -> Result<Value, String> {
    let (c, p) = find_post(node, txid).ok_or("no such post")?;
    use base64::Engine;
    if let Some(bytes) = m::file(&node.chain, c, txid) {
        return Ok(json!({"name": p["file"]["name"], "type": p["file"]["type"], "data": base64::engine::general_purpose::STANDARD.encode(bytes)}));
    }
    if p["file"].is_null() {
        return Err("this post has no file".into());
    }
    // A lent post (this arcade's own copy of its chain is borrowed or still catching up): its file from an arcade that
    // keeps the chain's messages index, checked against the post's own record of it where that names a size.
    let chain = crate::chains::all().into_iter().find(|q| q.chain_no == c).ok_or("no such post")?;
    lent_file(node, chain, txid, &p)
}

/// Files fetched from lenders, kept a while: a feed shows the same pictures again on every refresh.
static LENT_FILES: std::sync::Mutex<Vec<(String, Value)>> = std::sync::Mutex::new(Vec::new());
/// Lent files kept in memory at most (oldest out first).
const LENT_FILES_KEPT: usize = 32;

fn lent_file(node: &Node, p: &'static arcade_chain::params::ChainParams, txid: &str, post: &Value) -> Result<Value, String> {
    if let Some(v) = LENT_FILES.lock().unwrap().iter().find(|(t, _)| t == txid).map(|(_, v)| v.clone()) {
        return Ok(v);
    }
    let (v, _) = crate::shares::ask_explorer(node, p, crate::lentrows::index_of(p, "post"), "explorer.msg_file", &json!({"chain": p.key, "txid": txid}))?;
    use base64::Engine;
    let bytes = v["data"].as_str().and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok()).ok_or("the lender's answer has no file")?;
    if let Some(size) = post["file"]["size"].as_u64() {
        if size != bytes.len() as u64 {
            return Err(format!("the lender's file is {} bytes, the post says {size}", bytes.len()));
        }
    }
    let out = json!({"name": post["file"]["name"], "type": post["file"]["type"], "data": base64::engine::general_purpose::STANDARD.encode(&bytes), "lent": true});
    let mut kept = LENT_FILES.lock().unwrap();
    kept.push((txid.to_string(), out.clone()));
    if kept.len() > LENT_FILES_KEPT {
        kept.remove(0);
    }
    Ok(out)
}

#[cfg(test)]
mod tip_to_tests {
    use super::*;
    use crate::sitesvc::tests::{addr, setup};
    use arcade_store::KeyBuf;

    /// A lender's post is paid only when other arcades don't say otherwise: one that has something else (or nothing) at its
    /// place counts against it, and a place nobody could be asked about is refused, not passed.
    #[test]
    fn a_lent_post_is_asked_about_at_its_place() {
        let t = setup();
        let (author, other) = (addr(&t, 2), addr(&t, 3));
        let lent = |txid: &str, h: u32| Tipped { p: t.p, row: json!({"txid": txid, "from": author}), lent: Some(("post", [h.to_be_bytes(), 4u32.to_be_bytes()].concat())) };
        let row = |txid: &str, from: &str| Ok(json!({"rows": [{"v": {"txid": txid, "from": from, "h": 5, "p": 4}}], "indexed": 900}));
        let ask = |n: u8, h: u32, said: Vec<Result<Value, String>>| {
            // (Each case at its own place: what the question is known by here.)
            let txid = hex::encode([n; 32]);
            let place = format!("{:016x}", ((h as u64) << 32 | 4) - 1);
            crate::shares::arcades_say(&place, said);
            author_word(&t.node, &lent(&txid, h), &txid, &author)
        };
        let id = |n: u8| hex::encode([n; 32]);
        assert_eq!(ask(1, 1001, vec![row(&id(1), &author), row(&id(1), &author)]), Ok(None));
        assert_eq!(ask(2, 1002, vec![row(&id(2), &author)]).unwrap().unwrap()["level"], "yellow");
        assert!(ask(3, 1003, vec![row(&id(3), &author), row(&id(3), &other)]).is_err());
        // Arcades with another post there, or none, say no.
        assert!(ask(4, 900, vec![row(&id(9), &other)]).is_err());
        assert!(ask(5, 899, vec![row(&id(5), &author), Ok(json!({"rows": [], "indexed": 900}))]).is_err());
        // One that hasn't read so far says nothing.
        assert_eq!(ask(6, 1006, vec![row(&id(6), &author), row(&id(6), &author), Ok(json!({"rows": [], "indexed": 900}))]), Ok(None));
        // No place, or height 0: refused.
        assert!(author_word(&t.node, &lent(&id(7), 0), &id(7), &author).is_err());
        assert!(author_word(&t.node, &Tipped { lent: Some(("post", vec![])), ..lent(&id(7), 1) }, &id(7), &author).is_err());
    }

    /// A post said to be past the newest block of a borrowed chain, as it is followed here, isn't paid; once following has
    /// stopped for long, the arcades asked decide again.
    #[test]
    fn a_lent_post_is_no_newer_than_the_chain_followed_here() {
        // (A chain no other test marks as borrowed.)
        let (t, p) = (setup(), crate::chains::find("kot").unwrap());
        let (author, now, txid) = (addr(&t, 2), arcade_app::now(), "c7".repeat(32));
        let ix = crate::lentrows::index_of(p, "post");
        for (n, h) in [(1u8, 5_000), (2, 90_000), (3, 90_000)] {
            t.node.holds.lock().unwrap().insert(hex::encode([n; 32]), (now, json!({p.net: {"mode": "full", "h": h, "ix": [ix]}})));
        }
        let word = |h: u32| {
            let row = Ok(json!({"rows": [{"v": {"txid": txid, "from": author, "h": h, "p": 4}}], "indexed": h}));
            crate::shares::arcades_say(&format!("{:016x}", ((h as u64) << 32 | 4) - 1), vec![row.clone(), row]);
            let lent = Tipped { p, row: json!({"txid": txid, "from": author}), lent: Some(("post", [h.to_be_bytes(), 4u32.to_be_bytes()].concat())) };
            author_word(&t.node, &lent, &txid, &author)
        };
        let followed = |age: u64| crate::borrow::put_state_for_test(&t.node, p.key, &json!({"floor": 900, "tip": 5_000, "tip_time": now - age}));
        crate::borrow::mark_for_test(p.key, true);
        followed(60);
        assert!(word(89_999).unwrap_err().contains("newest block known here"));
        // One in a block just come, that this arcade doesn't follow yet.
        assert_eq!(word(5_002), Ok(None));
        followed(5 * 3600);
        assert_eq!(word(89_998), Ok(None));
        crate::borrow::mark_for_test(p.key, false);
    }

    /// What the tip card is built from: the coin of the chain the tip is written on and the post's author. No post, or
    /// a chain this arcade can't write to: an error, so the window shows no card and sends nothing.
    #[test]
    fn a_tip_names_its_coin_and_who_is_paid() {
        let t = setup();
        let (n, c) = (&t.node, t.p.chain_no);
        let (post, author) = ("ab".repeat(32), addr(&t, 2));
        let _ = n.chain.add_indexer(c, std::sync::Arc::new(m::MessageIndexer));
        let key = KeyBuf::new().u16(c).bytes(&hex::decode(&post).unwrap()).done();
        n.chain.store(c).write(|w| {
            w.put(m::POST_TX, &key, b"k1")?;
            w.put(m::POST, b"k1", json!({"txid": post, "from": author, "channel": "", "text": "hi", "h": 2}).to_string().as_bytes())
        }).unwrap();
        let v = tip_to(n, &post).unwrap();
        assert_eq!((v["to"].as_str(), v["unit"].as_str(), v["chain"].as_str(), v["test"].as_bool()), (Some(author.as_str()), Some("PEPtest"), Some("peptest"), Some(true)), "{v}");
        assert_eq!(v["name"], t.p.name);
        // As the API runs it for `chain`: one this arcade can't write to is refused before any card.
        let on = |k: &str| crate::msgsvc::with_write_on(n, Some(k), || tip_to(n, &post));
        assert_eq!(on("peptest").unwrap()["unit"], "PEPtest");
        assert!(on("doge").is_err(), "Dogecoin isn't kept or borrowed in this fixture");
        assert!(tip_to(n, &"cd".repeat(32)).is_err(), "no such post: no author to name");
        assert!(tip_to(n, "nonsense").is_err());
    }
}
