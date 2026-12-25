//! Coins that carry inscriptions stay out of ordinary sends.
//!
//! An ord inscription (a Doginal, a Pepecoin ord) lives on a coin: a transaction that spends the
//! coin as plain money hands the inscription to whoever gets that coin's value (most often as a
//! fee to the miner), and it is gone. So every send that gathers coins on its own (a payment,
//! a claim, a trade's coins, a message, a DigiDollar send, a page's coin list) passes them
//! through [`keep_free`] first. A coin is left out when:
//!
//! - **it carries an inscription**, or a piece of one still being written, as this arcade's own
//!   ord index knows (once the index has read the block the coin is in);
//! - **an arcade on the mesh keeping the chain's ord index says so** (asked when this arcade
//!   does not know: the chain is borrowed, its ord index is not kept here or still catching up),
//!   or **the arcades asked disagree** about it. Up to three independent ones are asked at once
//!   (no two with the same node id or host). A coin is free on green (two or more agree) or
//!   yellow (only one answered): one source is still used, and the send's preview carries a
//!   caution saying so ([`caution`]), so the user can double-check before approving;
//! - **nobody can tell and the coin is small** (at most [`POSTAGE_MAX`], 0.01: the size
//!   inscriptions are sent in). Bigger coins nobody can read may be spent (the original arcade's
//!   rule, doginals.py `spendable`).
//!
//! A coin of a waiting transaction carries one when that transaction makes an inscription or
//! spends a coin carrying one; it is free when every coin it spends is free (this arcade's own
//! sends, which only ever spend free coins, among them).
//!
//! Chains without ord inscriptions (`ord_start` None) are not checked, except those where
//! inscriptions are known to be made but no ord index here reads them (Kotia: [`unread_by_ord`]):
//! there every coin is unknown, so small ones stay out of sends and a send's preview says its
//! coins could not be checked. On Bitcoin a coin nobody can check is held back up to 10,000
//! satoshis (ord's postage). Bellscoin and Junkcoin have an ord index that reads one of their two
//! envelope kinds: there a coin the index finds an inscription on is held, and every other coin
//! is unknown, as above ([`half_read`]).
//!
//! **.arcade items** (ARCADE testnet: arcade_ledger::arcnames) are held the same way: a name sits on a coin, and
//! spending that coin as money gives the name to whoever is paid first, or to nobody. Review of PR 98 (2026-12-06):
//! only two coin lists left those coins out, so an ordinary wallet.send, a blob publish, a swap or a picked coin
//! could spend one. Now [`verdicts`] knows them too, wherever `arcnames::runs_on` (see [`item_verdicts`]): a coin
//! the names index here says carries an item is held; a coin that index can't speak for (ARCADE only borrowed, its
//! own copy still behind the coin, a waiting transaction this arcade can't see) is unknown, and stays out when it is
//! small, as above. Only `arcade.name_send` (and `arcade.item_send`, for one item alone on its coin) spends an item coin.
//!
//! **Dunes** (Dogecoin, docs/DUNES.md) live on coins too: a plain send of a coin holding dunes hands them to
//! whoever gets the coin's value. So on Dogecoin a coin is also left out when it holds dunes, as this arcade's dunes
//! index knows, or a waiting transaction that made it carries a dunestone or spends one that holds some, or any
//! arcade keeping the dunes index says it does. A coin nobody can check (this arcade's dunes index hasn't read its
//! block yet, or isn't kept here and fewer than two arcades vouch for the coin) follows the inscriptions' size rule
//! ([`free_to_spend`]): dunes sit on coins of 0.001, so a coin of 0.01 or less stays out and a bigger one is spent
//! with a caution in the send's preview ([`dune_view`], [`caution`]).

use crate::node::Node;
use crate::shares::Trust;
use arcade_chain::params::ChainParams;
use arcade_chain::{OutPoint, Tx};
use arcade_ledger::ord;
use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;

/// The biggest coin that may carry an inscription unseen (0.01, the original's POSTAGE_MAX).
pub const POSTAGE_MAX: u64 = 1_000_000;

/// The biggest unknown coin held back on Bitcoin: ord's postage (10,000 satoshis). 0.01 BTC
/// would hold back most of a small wallet.
pub const BTC_POSTAGE_MAX: u64 = 10_000;

/// Inscriptions are made on `p`, but no ord index here can read them (2026-12-04): every coin is
/// unknown. Once a chain gets its ord index (`ord_start`), the ordinary rules apply.
pub fn unread_by_ord(p: &ChainParams) -> bool {
    ord::ord_start(p).is_none() && matches!(p.key, "btc" | "bel" | "lky" | "jkc" | "kot")
}

/// Chains whose inscriptions come in two envelope kinds while the ord index here reads only one (review of #137,
/// 2026-12-14): Bellscoin's index reads the Doginals (scriptSig) envelope, but Bellscoin has SegWit and Taproot from
/// 144,000 and may carry ord's witness envelope too; Junkcoin's reads ord's witness envelope from Taproot (1,155,000),
/// but Doginals-style Junkinals may sit on older coins. There an index's "carries one" is believed, its "carries none"
/// is not: such a coin counts as unknown, so a small one (0.01 or less) stays out of sends and a bigger one goes with
/// a grey caution, as on a chain nobody reads ([`unread_by_ord`]). Nor does this arcade vouch for those coins to others.
pub fn half_read(p: &ChainParams) -> bool {
    matches!(p.key, "bel" | "jkc")
}

/// The biggest coin that may carry an inscription unseen on `p` (see [`free_to_spend_on`]).
pub fn unseen_max(p: &ChainParams) -> u64 {
    if matches!(p.key, "btc" | "btctest") {
        BTC_POSTAGE_MAX
    } else {
        POSTAGE_MAX
    }
}

/// How deep a chain of waiting transactions is followed back.
const DEPTH: u32 = 25;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Held {
    Yes,
    No,
    Unknown,
}

/// The most waiting transactions one walk reads (see [`Walk`]).
const WALK_MOST: usize = 20_000;

/// One walk back through the waiting transactions behind a list of coins: each transaction's verdict is worked out
/// once and remembered, and the walk reads at most [`WALK_MOST`] of them; past that every coin is Unknown (so a
/// small one stays out of sends and nothing is vouched for to another arcade).
///
/// Review of PR 105 (2026-12-07): the walks went over every input of every waiting transaction again each time they
/// met it, to depth 25. A diamond-shaped chain in the pool (each transaction spending two outputs of the one before)
/// cost about 2^25 visits per coin, and any peer could ask for 500 coins at once through the public
/// `explorer.ord_outpoints` and `explorer.dune_outpoints`.
struct Walk {
    /// Per waiting transaction: its verdict, and how deep in the walk it was worked out.
    seen: HashMap<arcade_chain::Hash256, (Held, u32)>,
    left: usize,
}

impl Walk {
    fn new() -> Walk {
        Walk { seen: HashMap::new(), left: WALK_MOST }
    }

    /// The verdict already worked out for waiting transaction `id`. A Yes or No is final; an Unknown may only be the
    /// depth limit cutting the walk short, so it counts only when it was reached from at least as far back.
    fn known(&self, id: &arcade_chain::Hash256, depth: u32) -> Option<Held> {
        self.seen.get(id).and_then(|(v, at)| (*v != Held::Unknown || *at <= depth).then_some(*v))
    }

    fn keep(&mut self, id: arcade_chain::Hash256, depth: u32, v: Held) {
        if self.known(&id, depth).is_none() {
            self.seen.insert(id, (v, depth));
        }
    }

    /// One more waiting transaction to read: false once the walk has read its share.
    fn step(&mut self) -> bool {
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        true
    }
}

/// How far this arcade's own ord index has read chain `p` (None: not kept here, or borrowed).
fn local_ord(node: &Node, p: &ChainParams) -> Option<u32> {
    if crate::borrow::is_borrowed(p.key) {
        return None;
    }
    let indexes = if p.chain_no == node.params.chain_no {
        crate::chains::home_indexes(node)
    } else {
        node.extra.lock().unwrap().get(p.key)?.indexes.clone()
    };
    if !indexes.iter().any(|i| i == "ord") {
        return None;
    }
    node.chain.indexed_to(p.chain_no, crate::chains::indexer_name("ord")).ok().flatten()
}

/// What this arcade itself knows of a coin: from its ord index (read past the coin's block)
/// and its pool.
fn here_at(node: &Node, p: &ChainParams, start: u32, read_to: Option<u32>, op: &OutPoint, depth: u32, w: &mut Walk) -> Held {
    if let Ok(Some(coin)) = node.chain.coin(p, op) {
        if coin.height < start {
            return Held::No; // made before any inscription could be
        }
        return match read_to {
            Some(h) if h >= coin.height => match ord::carries(&node.chain, p, op) {
                Ok(true) => Held::Yes,
                Ok(false) => Held::No,
                Err(_) => Held::Unknown,
            },
            _ => Held::Unknown,
        };
    }
    // A waiting transaction's coin: every coin of one transaction has the same answer, worked out once a walk.
    if depth > DEPTH {
        return Held::Unknown;
    }
    if let Some(v) = w.known(&op.txid, depth) {
        return v;
    }
    if !w.step() {
        return Held::Unknown;
    }
    // (Or one this arcade sent through the lenders of a chain it borrows.)
    let waiting = node.chain.mempool_tx(p.chain_no, &op.txid).ok().flatten().and_then(|raw| Tx::parse_with(&raw, &p.format).ok())
        .or_else(|| crate::borrow::is_borrowed(p.key).then(|| crate::borrow::pool_txs(p).into_iter().find(|t| t.txid == op.txid)).flatten());
    let v = match waiting {
        Some(tx) => pooled(node, p, start, read_to, &tx, depth, w),
        None => Held::Unknown,
    };
    w.keep(op.txid, depth, v);
    v
}

/// Whether a transaction makes an inscription: written in its first input (the Dogecoin family's way) or in any input's
/// witness (Bitcoin's and Litecoin's). Both are looked for on every chain: a coin kept back a while costs nothing.
fn makes_one(p: &ChainParams, tx: &Tx) -> bool {
    tx.inputs.first().is_some_and(|i| ord::genesis_ctype(&i.script_sig, ord::dialect(p)).is_some()) || !arcade_ledger::ordwit::envelopes(tx).is_empty()
}

/// Whether a waiting transaction's coins carry an inscription: it makes one, or spends one.
fn pooled(node: &Node, p: &ChainParams, start: u32, read_to: Option<u32>, tx: &Tx, depth: u32, w: &mut Walk) -> Held {
    if makes_one(p, tx) {
        return Held::Yes;
    }
    let mut all = Held::No;
    for i in &tx.inputs {
        match here_at(node, p, start, read_to, &i.prevout, depth + 1, w) {
            Held::Yes => return Held::Yes,
            Held::Unknown => all = Held::Unknown,
            Held::No => {}
        }
    }
    all
}

// ---------------- .arcade items (ARCADE testnet) ----------------

/// What this arcade's own .arcade names index knows of a coin: `read_to` is how far it has read (None: not kept
/// here), `waiting` finds a waiting transaction by its txid.
fn item_at(node: &Node, p: &ChainParams, read_to: Option<u32>, waiting: &dyn Fn(&arcade_chain::Hash256) -> Option<Tx>, op: &OutPoint, depth: u32, w: &mut Walk) -> Held {
    use arcade_ledger::arcnames;
    if let Ok(Some(coin)) = node.chain.coin(p, op) {
        // What rides on a coin is decided by the transaction that made it, and never changes while it is unspent.
        return match read_to {
            Some(h) if h >= coin.height => {
                if arcnames::on_coin(&node.chain, p.chain_no, &op.txid.to_hex(), op.vout).is_empty() { Held::No } else { Held::Yes }
            }
            _ => Held::Unknown,
        };
    }
    if depth > DEPTH {
        return Held::Unknown;
    }
    let Some(tx) = waiting(&op.txid) else { return Held::Unknown };
    // A transaction's items sit on its first output that isn't an OP_RETURN, and nowhere else.
    if tx.outputs.iter().position(|o| o.script_pubkey.first() != Some(&0x6a)) != Some(op.vout as usize) {
        return Held::No;
    }
    if tx.outputs.iter().any(|o| arcnames::inline(&o.script_pubkey).is_some()) {
        return Held::Yes;
    }
    // What its item output carries is worked out once a walk ([`Walk`]).
    if let Some(v) = w.known(&op.txid, depth) {
        return v;
    }
    if !w.step() {
        return Held::Unknown;
    }
    let mut all = Held::No;
    for i in &tx.inputs {
        match item_at(node, p, read_to, waiting, &i.prevout, depth + 1, w) {
            Held::Yes => {
                all = Held::Yes;
                break;
            }
            Held::Unknown => all = Held::Unknown,
            Held::No => {}
        }
    }
    w.keep(op.txid, depth, all);
    all
}

/// Whether each coin (in order) carries a .arcade item, where those are read (`arcnames::runs_on`; elsewhere all No):
/// from this arcade's own names index and the waiting transactions it can see. Unknown when the index isn't kept
/// here or hasn't read the coin's block (ARCADE only borrowed, or its own copy still catching up), and for a waiting
/// coin whose transaction isn't here: [`free_to_spend_on`] then keeps a small coin out, as for an unread inscription.
pub fn item_verdicts(node: &Node, p: &ChainParams, coins: &[OutPoint]) -> Vec<Held> {
    use arcade_chaindb::Indexer;
    if !arcade_ledger::arcnames::runs_on(p) {
        return vec![Held::No; coins.len()];
    }
    let read_to = node.chain.indexed_to(p.chain_no, arcade_ledger::arcnames::ArcNamesIndexer.name()).ok().flatten();
    // The waiting transactions: the ARCADE chain's own pool (or, borrowed, the ones sent from here), read once and
    // only when a coin isn't confirmed; else the store's pool.
    let pool: std::cell::OnceCell<Vec<Tx>> = std::cell::OnceCell::new();
    let waiting = |id: &arcade_chain::Hash256| -> Option<Tx> {
        pool.get_or_init(crate::arcsvc::pool_txs).iter().find(|t| t.txid == *id).cloned()
            .or_else(|| node.chain.mempool_tx(p.chain_no, id).ok().flatten().and_then(|raw| Tx::parse_with(&raw, &p.format).ok()))
    };
    let mut w = Walk::new();
    coins.iter().map(|op| item_at(node, p, read_to, &waiting, op, 0, &mut w)).collect()
}

/// `coins` without the ones that carry, or may carry, a .arcade item (frozen coins and inscriptions are other
/// questions: [`keep_free`] asks all three). For the ARCADE wallet's own coin lists (crate::claims::arc_coins,
/// the blob publisher), which take any chain parameters.
pub fn item_free(node: &Node, p: &ChainParams, coins: Vec<Utxo>) -> Vec<Utxo> {
    if !arcade_ledger::arcnames::runs_on(p) {
        return coins;
    }
    let ops: Vec<OutPoint> = coins.iter().map(|u| u.outpoint).collect();
    let verdicts = item_verdicts(node, p, &ops);
    coins.into_iter().zip(verdicts).filter(|(u, v)| free_to_spend_on(p, *v, u.value)).map(|(u, _)| u).collect()
}

/// The more careful of two verdicts on one coin: held by either is held; else unknown to either is unknown.
fn both(a: Held, b: Held) -> Held {
    match (a, b) {
        (Held::Yes, _) | (_, Held::Yes) => Held::Yes,
        (Held::Unknown, _) | (_, Held::Unknown) => Held::Unknown,
        _ => Held::No,
    }
}

// ---------------- asking the mesh ----------------

/// Answers heard from the mesh, per (chain, coin): (carries one, how well backed), kept while
/// the coin may still be spent here.
static HEARD: Mutex<Option<HashMap<(u16, OutPoint), Said>>> = Mutex::new(None);
const HEARD_MOST: usize = 20_000;

/// What was said of a coin, when that was first said and when last. A coin still waiting may be read differently once it
/// is in a block, and an answer doesn't say which it was: it stands for [`SAID_SECS`], and for good once the same is
/// said [`SETTLED_SECS`] or more after the first time, green both times (two independent arcades, or this one's own
/// reading). One arcade's word always runs out, however often it is given.
#[derive(Clone, Copy)]
struct Said {
    yes: bool,
    trust: Trust,
    first: std::time::Instant,
    at: std::time::Instant,
}
impl Said {
    fn stands(&self) -> bool {
        self.at.elapsed().as_secs() < SAID_SECS || (self.trust == Trust::Green && self.at.duration_since(self.first).as_secs() >= SETTLED_SECS)
    }
}
const SAID_SECS: u64 = 600;
const SETTLED_SECS: u64 = 3600;

fn note(m: &mut HashMap<(u16, OutPoint), Said>, k: (u16, OutPoint), yes: bool, trust: Trust, at: std::time::Instant) {
    let first = m.get(&k).filter(|s| s.yes == yes && s.trust == trust).map_or(at, |s| s.first);
    m.insert(k, Said { yes, trust, first, at });
}

/// How long a send waits for the arcades keeping the ord index.
const ASK_MS: u64 = 6000;

/// How many arcades keeping the index are asked at once: one more than it takes to call a
/// coin free on green, so one that doesn't answer still leaves two.
const ASK_MOST: usize = 3;

fn heard(c: u16, op: &OutPoint) -> Option<(bool, Trust)> {
    let g = HEARD.lock().unwrap();
    let s = g.as_ref()?.get(&(c, *op))?;
    s.stands().then_some((s.yes, s.trust))
}

/// What the arcades asked say of one coin, from how many independent ones called it held and
/// how many free: green from two that agree, yellow from one, and red (kept out as held) when
/// they disagree. None when none could tell.
pub fn mesh_verdict(held: usize, free: usize) -> Option<(Held, Trust)> {
    match (held, free) {
        (0, 0) => None,
        (h, f) if h > 0 && f > 0 => Some((Held::Yes, Trust::Red)),
        (h, 0) => Some((Held::Yes, Trust::of_sources(h))),
        (_, f) => Some((Held::No, Trust::of_sources(f))),
    }
}

/// The answers (answer, node id) of independent arcades, counted per coin asked about:
/// (held, free). One answer per arcade counts.
fn tally(answers: &[(Value, String)], ops: &[OutPoint]) -> HashMap<OutPoint, (usize, usize)> {
    let mut seen = std::collections::HashSet::new();
    let mut n: HashMap<OutPoint, (usize, usize)> = HashMap::new();
    for (v, id) in answers {
        if !seen.insert(id.as_str()) {
            continue;
        }
        let said = |key: &str| -> std::collections::HashSet<OutPoint> {
            v[key].as_array().into_iter().flatten().filter_map(|x| x.as_str()).filter_map(parse_op).filter(|o| ops.contains(o)).collect()
        };
        let held = said("held");
        for op in &held {
            n.entry(*op).or_default().0 += 1;
        }
        // A coin one arcade names both held and free counts as held.
        for op in said("free").difference(&held) {
            n.entry(*op).or_default().1 += 1;
        }
    }
    n
}

/// Ask the arcades keeping chain `p`'s ord index about coins this arcade can't read: up to
/// ASK_MOST independent ones at once (crate::shares::ask_explorer_each), their verdicts
/// compared (see [`mesh_verdict`]).
fn ask_mesh(node: &Node, p: &'static ChainParams, ops: &[OutPoint]) {
    if ops.is_empty() || crate::shares::index_holders(node, p.net, "ord").is_empty() {
        return;
    }
    // Nobody answered lately: don't make every send wait again (a minute's pause).
    static FAILED: Mutex<Vec<(u16, std::time::Instant)>> = Mutex::new(Vec::new());
    if FAILED.lock().unwrap().iter().any(|(c, at)| *c == p.chain_no && at.elapsed().as_secs() < 60) {
        return;
    }
    let list: Vec<String> = ops.iter().map(|o| format!("{}:{}", o.txid.to_hex(), o.vout)).collect();
    let q = json!({"chain": p.key, "outpoints": list});
    let answers = crate::shares::ask_explorer_each(node, p, "ord", "explorer.ord_outpoints", &q, ASK_MOST, ASK_MS);
    if answers.is_empty() {
        let mut f = FAILED.lock().unwrap();
        f.retain(|(c, _)| *c != p.chain_no);
        f.push((p.chain_no, std::time::Instant::now()));
        return;
    }
    let mut g = HEARD.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > HEARD_MOST {
        m.clear();
    }
    for (op, (held, free)) in tally(&answers, ops) {
        let Some((v, trust)) = mesh_verdict(held, free) else { continue };
        if trust == Trust::Red {
            let _ = node.app.event("wallet", &format!("arcades disagree whether coin {}:{} on {} carries an inscription ({held} say yes, {free} no); it stays out of sends", op.txid.to_hex(), op.vout, p.name));
        }
        note(m, (p.chain_no, op), v == Held::Yes, trust, std::time::Instant::now());
    }
}

pub(crate) fn parse_op(s: &str) -> Option<OutPoint> {
    let (t, v) = s.split_once(':')?;
    Some(OutPoint { txid: arcade_chain::Hash256::from_hex(t).ok()?, vout: v.parse().ok()? })
}

/// explorer.ord_outpoints {chain, outpoints: ["txid:vout"]}: which of the coins carry an
/// inscription, as this arcade's own ord index and pool know ({held, free}; coins it can't
/// tell are in neither). Asked by arcades that don't keep the index (see [`keep_free`]).
pub fn answer(node: &Node, p: &ChainParams, req: &Value) -> Result<Value, String> {
    let Some(start) = ord::ord_start(p) else {
        // .arcade items (ARCADE testnet): what this arcade's own names index says; a coin it can't tell is in neither.
        if arcade_ledger::arcnames::runs_on(p) {
            let asked: Vec<(&str, OutPoint)> = req["outpoints"].as_array().ok_or("give outpoints: [\"txid:vout\"]")?.iter().take(500).filter_map(|x| x.as_str()).filter_map(|s| Some((s, parse_op(s)?))).collect();
            let verdicts = item_verdicts(node, p, &asked.iter().map(|a| a.1).collect::<Vec<_>>());
            let said = |want: Held| asked.iter().zip(&verdicts).filter(|(_, v)| **v == want).map(|(a, _)| a.0).collect::<Vec<_>>();
            return Ok(json!({"held": said(Held::Yes), "free": said(Held::No)}));
        }
        // A chain with inscriptions no index here reads: vouch for nothing.
        let free = if unread_by_ord(p) { json!([]) } else { req["outpoints"].clone() };
        return Ok(json!({"held": [], "free": free}));
    };
    let Some(read_to) = local_ord(node, p) else { return Err(format!("the ord index is not on {}; add it in Chains & Coins", p.name)) };
    let (mut held, mut free) = (Vec::new(), Vec::new());
    // And, for each confirmed coin that carries some, which ones and where in the coin they sit: what an arcade that
    // only borrows the chain sends an inscription by (crate::ordsend, borrowed = installed, batch 6).
    let mut on = serde_json::Map::new();
    let mut w = Walk::new();
    for s in req["outpoints"].as_array().ok_or("give outpoints: [\"txid:vout\"]")?.iter().take(500).filter_map(|x| x.as_str()) {
        let Some(op) = parse_op(s) else { continue };
        match here_at(node, p, start, Some(read_to), &op, 0, &mut w) {
            Held::Yes => {
                held.push(s);
                let list = ord::on_coin_at(&node.chain, p, &op);
                if !list.is_empty() {
                    on.insert(s.to_string(), json!(list.into_iter().map(|(id, offset, n)| json!({"id": id, "offset": offset, "number": n})).collect::<Vec<_>>()));
                }
            }
            // (Where only one envelope kind is read, this arcade vouches for no coin: see [`half_read`].)
            Held::No if !half_read(p) => free.push(s),
            Held::No | Held::Unknown => {}
        }
    }
    Ok(json!({"held": held, "free": free, "on": on}))
}

// ---------------- the guard ----------------

/// `coins` without the ones that carry, or may carry, an inscription (see the module notes),
/// nor the ones the user froze (coin control, crate::coinctl): what a send gathering coins on
/// its own may spend.
pub fn keep_free(node: &Node, p: &'static ChainParams, coins: Vec<Utxo>) -> Vec<Utxo> {
    let frozen = crate::coinctl::frozen(node, p);
    let coins: Vec<Utxo> = if frozen.is_empty() { coins } else { coins.into_iter().filter(|u| !frozen.contains(&u.outpoint)).collect() };
    ord_free(node, p, coins)
}

/// `coins` without the ones that carry, or may carry, an inscription (frozen ones kept: what a
/// coin carries, not whether the user lets it be spent).
pub fn ord_free(node: &Node, p: &'static ChainParams, coins: Vec<Utxo>) -> Vec<Utxo> {
    let verdicts = verdicts(node, p, &coins);
    coins.into_iter().zip(verdicts).filter(|(u, v)| free_to_spend_on(p, *v, u.value)).map(|(u, _)| u).collect()
}

/// What is known of one coin: whether it carries an inscription or a .arcade item (`ord`), and what is known of
/// dunes on it (`dunes`; on Dogecoin only). [`keep_free`] decides by the more careful of the two ([`View::held`]);
/// coin control (crate::coinctl) tells them apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct View {
    pub ord: Held,
    pub dunes: DuneView,
}

impl View {
    pub fn held(&self) -> Held {
        both(self.ord, self.dunes.held)
    }
}

/// What is known of each coin of `coins` (in order): from this arcade's own ord index and pool, else the mesh; where
/// .arcade items are read, from the names index ([`item_verdicts`]); and on Dogecoin from the dunes index
/// ([`dune_views`]). The mesh is asked at most once for inscriptions and once for dunes.
pub fn views(node: &Node, p: &'static ChainParams, coins: &[Utxo]) -> Vec<View> {
    let mut ord = ord_verdicts(node, p, coins);
    if arcade_ledger::arcnames::runs_on(p) {
        let items = item_verdicts(node, p, &coins.iter().map(|u| u.outpoint).collect::<Vec<_>>());
        ord = ord.into_iter().zip(items).map(|(a, b)| both(a, b)).collect();
    }
    ord.into_iter().zip(dune_views(node, p, coins)).map(|(ord, dunes)| View { ord, dunes }).collect()
}

/// What is known of each coin of `coins` (in order), as [`keep_free`] decides by it: the most careful of what
/// [`views`] found. All No on chains with no inscriptions, items or dunes.
pub fn verdicts(node: &Node, p: &'static ChainParams, coins: &[Utxo]) -> Vec<Held> {
    views(node, p, coins).iter().map(View::held).collect()
}

// ---------------- dunes ----------------

/// How far this arcade's own dunes index has read chain `p`: None when it isn't kept here (or
/// the chain is borrowed), Some(None) when kept but nothing read yet.
pub(crate) fn local_dunes(node: &Node, p: &ChainParams) -> Option<Option<u32>> {
    if crate::borrow::is_borrowed(p.key) {
        return None;
    }
    let indexes = if p.chain_no == node.params.chain_no {
        crate::chains::home_indexes(node)
    } else {
        node.extra.lock().unwrap().get(p.key)?.indexes.clone()
    };
    if !indexes.iter().any(|i| i == "dunes") {
        return None;
    }
    Some(node.chain.indexed_to(p.chain_no, arcade_ledger::dunes::INDEX).ok().flatten())
}

/// Whether a coin holds dunes, as this arcade's dunes index and pool know.
fn dune_here(node: &Node, p: &ChainParams, read_to: Option<Option<u32>>, op: &OutPoint, depth: u32, w: &mut Walk) -> Held {
    if let Ok(Some(coin)) = node.chain.coin(p, op) {
        if coin.height < arcade_ledger::dunes::START_DOGE {
            return Held::No;
        }
        return match read_to {
            Some(Some(h)) if h >= coin.height => match arcade_ledger::dunes::carries(&node.chain, p.chain_no, op) {
                Ok(true) => Held::Yes,
                Ok(false) => Held::No,
                Err(_) => Held::Unknown,
            },
            _ => Held::Unknown,
        };
    }
    // A waiting transaction's coin: every coin of one transaction has the same answer, worked out once a walk.
    if depth > DEPTH {
        return Held::Unknown;
    }
    if let Some(v) = w.known(&op.txid, depth) {
        return v;
    }
    if !w.step() {
        return Held::Unknown;
    }
    let waiting = node.chain.mempool_tx(p.chain_no, &op.txid).ok().flatten().and_then(|raw| Tx::parse_with(&raw, &p.format).ok())
        .or_else(|| crate::borrow::is_borrowed(p.key).then(|| crate::borrow::pool_txs(p).into_iter().find(|t| t.txid == op.txid)).flatten());
    let v = match waiting {
        Some(tx) => dune_pooled(node, p, read_to, &tx, depth, w),
        None => Held::Unknown,
    };
    w.keep(op.txid, depth, v);
    v
}

/// Whether a waiting transaction's coins hold dunes: it carries a dunestone, or spends a coin that holds some.
fn dune_pooled(node: &Node, p: &ChainParams, read_to: Option<Option<u32>>, tx: &Tx, depth: u32, w: &mut Walk) -> Held {
    // A dunestone may put dunes on any of its outputs (a send's change, a mint, an etching).
    if arcade_ledger::dunes::Dunestone::from_tx(tx).is_some() {
        return Held::Yes;
    }
    let mut all = Held::No;
    for i in &tx.inputs {
        match dune_here(node, p, read_to, &i.prevout, depth + 1, w) {
            Held::Yes => return Held::Yes,
            Held::Unknown => all = Held::Unknown,
            Held::No => {}
        }
    }
    all
}

/// What is known of dunes on one coin: `held`, and how well that is backed. A coin whose `held` is Unknown follows
/// the inscriptions' size rule ([`free_to_spend`]): spent when bigger than 0.01 (dunes sit on coins of 0.001), with
/// a caution in the send's preview by `trust` (yellow: one arcade said it holds none; grey: nobody could tell).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DuneView {
    pub held: Held,
    pub trust: Trust,
}

/// The rule for one coin (review of PR 105, 2026-12-07). `local`: what this arcade's own dunes index and pool say;
/// `kept`: the dunes index is kept here; `heard`: what the mesh said (holds dunes, how well backed), if anything.
///
/// - This arcade's own word stands, whatever anyone else says.
/// - "Holds dunes" is believed from any one arcade (and from arcades that disagree): the coin stays out.
/// - "Holds none" is never taken from the mesh where the index is kept here: this arcade waits for its own index
///   (before, one answer from any one arcade freed a 0.001 coin whose dunes then went to the payee of a plain send).
/// - Where the index isn't kept, "holds none" frees a coin only from two independent arcades that agree. From one
///   alone it stays Unknown (yellow).
pub fn dune_view(local: Held, kept: bool, heard: Option<(bool, Trust)>) -> DuneView {
    match (local, heard) {
        (Held::Unknown, Some((true, t))) => DuneView { held: Held::Yes, trust: t },
        (Held::Unknown, Some((false, Trust::Green))) if !kept => DuneView { held: Held::No, trust: Trust::Green },
        (Held::Unknown, Some((false, Trust::Yellow))) if !kept => DuneView { held: Held::Unknown, trust: Trust::Yellow },
        (Held::Unknown, _) => DuneView { held: Held::Unknown, trust: Trust::Grey },
        (v, _) => DuneView { held: v, trust: Trust::Green },
    }
}

/// Whether asking the mesh about a coin this arcade can't tell about could change what a send does with it. Where
/// the index is kept here, a small coin stays out whatever the mesh says ("holds none" isn't taken, see
/// [`dune_view`]), so nobody is asked and no send waits for it.
fn dune_worth_asking(kept: bool, value: u64) -> bool {
    !kept || value > POSTAGE_MAX
}

/// Per coin of `coins` (in order): what is known of dunes on it ([`dune_view`]). All "none" off Dogecoin. The mesh
/// is asked at most once a call, only about coins whose answer could matter ([`dune_worth_asking`]) and that nobody
/// was asked about in the last [`DUNE_HEARD_SECS`].
pub fn dune_views(node: &Node, p: &ChainParams, coins: &[Utxo]) -> Vec<DuneView> {
    if p.net != "doge" {
        return vec![DuneView { held: Held::No, trust: Trust::Green }; coins.len()];
    }
    let read_to = local_dunes(node, p);
    let kept = read_to.is_some();
    let mut w = Walk::new();
    let local: Vec<Held> = coins.iter().map(|u| dune_here(node, p, read_to, &u.outpoint, 0, &mut w)).collect();
    let ask: Vec<OutPoint> = coins.iter().zip(&local)
        .filter(|(u, l)| **l == Held::Unknown && dune_worth_asking(kept, u.value) && dune_heard(p.chain_no, &u.outpoint).is_none())
        .map(|(u, _)| u.outpoint).collect();
    if !ask.is_empty() {
        dune_ask_mesh(node, p, &ask);
    }
    coins.iter().zip(local).map(|(u, l)| dune_view(l, kept, dune_heard(p.chain_no, &u.outpoint).flatten())).collect()
}

/// Per coin of `coins` (in order): whether it holds dunes ([`dune_views`]' `held`).
pub fn dune_verdicts(node: &Node, p: &ChainParams, coins: &[Utxo]) -> Vec<Held> {
    dune_views(node, p, coins).into_iter().map(|v| v.held).collect()
}

/// How long what the mesh said of a coin's dunes is kept, "nobody could tell" included: a send's preview and the
/// send itself (and coin control's list) ask once between them, not for [`ASK_MS`] each.
const DUNE_HEARD_SECS: u64 = 300;

/// What the arcades keeping the dunes index said of coins, and when: Some((holds dunes, how well backed)), or None
/// when they were asked and none could tell.
#[allow(clippy::type_complexity)]
static DUNE_HEARD: Mutex<Option<HashMap<(u16, OutPoint), (Option<(bool, Trust)>, std::time::Instant)>>> = Mutex::new(None);

/// What was heard of a coin lately: None when nobody was asked in the last [`DUNE_HEARD_SECS`], Some(None) when
/// they were and none could tell.
fn dune_heard(c: u16, op: &OutPoint) -> Option<Option<(bool, Trust)>> {
    DUNE_HEARD.lock().unwrap().as_ref().and_then(|m| m.get(&(c, *op)).filter(|(_, at)| at.elapsed().as_secs() < DUNE_HEARD_SECS).map(|(v, _)| *v))
}

fn dune_heard_put(c: u16, said: impl IntoIterator<Item = (OutPoint, Option<(bool, Trust)>)>) {
    let mut g = DUNE_HEARD.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > HEARD_MOST {
        m.retain(|_, (_, at)| at.elapsed().as_secs() < DUNE_HEARD_SECS);
        if m.len() > HEARD_MOST {
            m.clear();
        }
    }
    let now = std::time::Instant::now();
    for (op, v) in said {
        m.insert((c, op), (v, now));
    }
}

/// Ask the arcades keeping chain `p`'s dunes index whether coins hold dunes (explorer.dune_outpoints): up to
/// ASK_MOST independent ones at once, their verdicts compared as for inscriptions. Arcades that don't know dunes
/// aren't asked (they don't list the index). Every coin asked about is noted ([`DUNE_HEARD`]), also when no arcade
/// could tell, so the next call doesn't wait for the same coins again.
fn dune_ask_mesh(node: &Node, p: &ChainParams, ops: &[OutPoint]) {
    let Some(p) = crate::chains::find(p.key) else { return };
    if ops.is_empty() || crate::shares::index_holders(node, p.net, "dunes").is_empty() {
        return;
    }
    static FAILED: Mutex<Vec<(u16, std::time::Instant)>> = Mutex::new(Vec::new());
    if FAILED.lock().unwrap().iter().any(|(c, at)| *c == p.chain_no && at.elapsed().as_secs() < 60) {
        return;
    }
    // (An arcade answers for 500 coins a question.)
    let ops = &ops[..ops.len().min(500)];
    let list: Vec<String> = ops.iter().map(|o| format!("{}:{}", o.txid.to_hex(), o.vout)).collect();
    let q = json!({"chain": p.key, "outpoints": list});
    let answers = crate::shares::ask_explorer_each(node, p, "dunes", "explorer.dune_outpoints", &q, ASK_MOST, ASK_MS);
    if answers.is_empty() {
        let mut f = FAILED.lock().unwrap();
        f.retain(|(c, _)| *c != p.chain_no);
        f.push((p.chain_no, std::time::Instant::now()));
    }
    let counted = tally(&answers, ops);
    let said: Vec<(OutPoint, Option<(bool, Trust)>)> = ops
        .iter()
        .map(|op| {
            let (held, free) = counted.get(op).copied().unwrap_or((0, 0));
            let v = mesh_verdict(held, free);
            if v.is_some_and(|(_, t)| t == Trust::Red) {
                let _ = node.app.event("wallet", &format!("arcades disagree whether coin {}:{} on {} holds dunes ({held} say yes, {free} no); it stays out of sends", op.txid.to_hex(), op.vout, p.name));
            }
            (*op, v.map(|(h, t)| (h == Held::Yes, t)))
        })
        .collect();
    dune_heard_put(p.chain_no, said);
}

/// Where the check of a coin's dunes stands here, for a caution or an error: how far this arcade's own Dunes index
/// has read, or that it keeps none.
pub(crate) fn dunes_progress(node: &Node, p: &ChainParams) -> String {
    let tip = node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height);
    let of = tip.map(|t| format!(" of {t}")).unwrap_or_default();
    match local_dunes(node, p) {
        Some(Some(h)) => format!("the Dunes index here has read to block {h}{of}"),
        Some(None) => format!("the Dunes index here hasn't read a block yet{of}"),
        None => format!("this arcade keeps no Dunes index for {} (add it in Chains & Coins), and fewer than two arcades on the mesh could vouch for them", p.name),
    }
}

/// Why coins of `coins` (a wallet's, before [`keep_free`]) are kept out of a send on Dogecoin for dunes, for the
/// error of a send that came up short: the ones holding dunes, and the small ones nobody could check, with where
/// this arcade's Dunes index stands. None when no coin is kept out for dunes.
pub fn dunes_held_note(node: &Node, p: &ChainParams, coins: &[Utxo]) -> Option<String> {
    if p.net != "doge" {
        return None;
    }
    let views = dune_views(node, p, coins);
    let holding = views.iter().filter(|v| v.held == Held::Yes).count();
    let maybe = views.iter().zip(coins).filter(|(v, u)| v.held == Held::Unknown && u.value <= POSTAGE_MAX).count();
    let mut out = Vec::new();
    if holding > 0 {
        out.push(format!("{holding} coin(s) holding dunes are kept out of plain sends (send dunes from Tokens → Dunes)"));
    }
    if maybe > 0 {
        out.push(format!("{maybe} coin(s) of 0.01 {} or less are kept back because they may hold dunes: {}", crate::explorer::unit(p), dunes_progress(node, p)));
    }
    (!out.is_empty()).then(|| out.join("; "))
}

/// The dunes on one coin a send is about to spend on purpose (an inscription's coin: crate::ordsend, a swap's lock):
/// what is known ([`dune_view`]) and, where this arcade's own index has read them, which ("12.5 NAME", ...).
pub fn dunes_on(node: &Node, p: &ChainParams, coin: &Utxo) -> (DuneView, Vec<String>) {
    let view = dune_views(node, p, std::slice::from_ref(coin))[0];
    let mut names = Vec::new();
    if view.held == Held::Yes && local_dunes(node, p).is_some() {
        for (id, n) in arcade_ledger::dunes::balances_on(&node.chain, p.chain_no, &coin.outpoint) {
            let e = arcade_ledger::dunes::entry(&node.chain, p.chain_no, id);
            let name = e.as_ref().map(|e| arcade_ledger::dunes::spaced_name(e.dune, e.spacers)).unwrap_or_else(|| arcade_ledger::dunes::id_text(id));
            names.push(format!("{} {name}", crate::dunesend::units_text(n, e.map(|e| e.divisibility).unwrap_or(0))));
        }
    }
    (view, names)
}

/// The caution for dunes on the coins a send spends ([`caution`]): none when this arcade's own index (or, where it
/// keeps none, two arcades that agree) says they hold none.
fn dune_caution(node: &Node, p: &ChainParams, spent: &[OutPoint]) -> Option<Value> {
    if p.net != "doge" {
        return None;
    }
    let read_to = local_dunes(node, p);
    let mut w = Walk::new();
    let worst = spent
        .iter()
        .map(|op| {
            let v = dune_view(dune_here(node, p, read_to, op, 0, &mut w), read_to.is_some(), dune_heard(p.chain_no, op).flatten());
            match v.held {
                Held::No => Trust::Green,
                // (Coins holding dunes stay out of sends, so none is ever spent.)
                Held::Yes => Trust::Red,
                Held::Unknown => v.trust,
            }
        })
        .max()?;
    match worst {
        Trust::Green => None,
        Trust::Yellow => Some(crate::shares::caution(worst, "Only one arcade vouched that these coins hold no dunes; they are spent because they are bigger than the coins dunes sit on (0.01). If this wallet holds dunes, double-check before sending.")),
        Trust::Grey => Some(crate::shares::caution(worst, &format!("These coins couldn't be checked for dunes ({}); they are spent because they are bigger than the coins dunes sit on (0.01). If this wallet holds dunes, double-check before sending.", dunes_progress(node, p)))),
        Trust::Red => Some(crate::shares::caution(worst, "These coins hold dunes, or arcades disagree whether they do. Don't send: a plain send hands the dunes to whoever is paid.")),
    }
}

/// explorer.dune_outpoints {chain, outpoints: ["txid:vout"]}: which of the coins hold dunes, as this arcade's own
/// dunes index and pool know ({held, free}; coins it can't tell are in neither). Asked by arcades that don't keep the
/// index, or whose index is behind (see [`dune_views`]).
pub fn dune_answer(node: &Node, p: &ChainParams, req: &Value) -> Result<Value, String> {
    if p.net != "doge" {
        return Ok(json!({"held": [], "free": req["outpoints"]}));
    }
    let Some(read_to) = local_dunes(node, p) else { return Err(format!("the dunes index is not on {}; add it in Chains & Coins", p.name)) };
    let (mut held, mut free) = (Vec::new(), Vec::new());
    let mut w = Walk::new();
    for s in req["outpoints"].as_array().ok_or("give outpoints: [\"txid:vout\"]")?.iter().take(500).filter_map(|x| x.as_str()) {
        let Some(op) = parse_op(s) else { continue };
        match dune_here(node, p, Some(read_to), &op, 0, &mut w) {
            Held::Yes => held.push(s),
            Held::No => free.push(s),
            Held::Unknown => {}
        }
    }
    Ok(json!({"held": held, "free": free}))
}

/// The ord part of [`verdicts`] (crate::dunesend checks a dune's coins for inscriptions by it).
pub(crate) fn ord_verdicts(node: &Node, p: &'static ChainParams, coins: &[Utxo]) -> Vec<Held> {
    let Some(start) = ord::ord_start(p) else {
        let v = if unread_by_ord(p) { Held::Unknown } else { Held::No };
        return vec![v; coins.len()];
    };
    let read_to = local_ord(node, p);
    let mut w = Walk::new();
    let mut verdicts: Vec<Held> = coins.iter().map(|u| here_at(node, p, start, read_to, &u.outpoint, 0, &mut w)).collect();
    // Kept: a waiting coin found free (this arcade's own change) stays known once it confirms,
    // also where no ord index can be read. This arcade's own word: green.
    {
        let mut g = HEARD.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        if m.len() > HEARD_MOST {
            m.clear();
        }
        for (v, u) in verdicts.iter().zip(coins) {
            // (Confirmed coins this arcade reads itself are read again: cheap, and always current.)
            if *v != Held::Unknown && node.chain.coin(p, &u.outpoint).ok().flatten().is_none() {
                note(m, (p.chain_no, u.outpoint), *v == Held::Yes, Trust::Green, std::time::Instant::now());
            }
        }
    }
    let from_heard = |verdicts: &mut Vec<Held>| {
        for (v, u) in verdicts.iter_mut().zip(coins) {
            if *v == Held::Unknown {
                if let Some((yes, _)) = heard(p.chain_no, &u.outpoint) {
                    *v = if yes { Held::Yes } else { Held::No };
                }
            }
        }
    };
    from_heard(&mut verdicts);
    let ask: Vec<OutPoint> = coins.iter().zip(&verdicts).filter(|(_, v)| **v == Held::Unknown).map(|(u, _)| u.outpoint).collect();
    if !ask.is_empty() {
        ask_mesh(node, p, &ask);
        from_heard(&mut verdicts);
    }
    // Only one of the chain's envelope kinds is read: "none" isn't known (see [`half_read`]).
    if half_read(p) {
        for v in verdicts.iter_mut().filter(|v| **v == Held::No) {
            *v = Held::Unknown;
        }
    }
    verdicts
}

/// How well backed the "free" of the coins a send spends is (they came through [`keep_free`]):
/// a caution for its preview when it rests on one arcade (yellow) or on nobody (grey: a coin
/// over 0.01 nobody could read). None when this arcade's own index, or two or more independent
/// arcades, vouch for every coin (green), and on chains without inscriptions.
pub fn caution(node: &Node, p: &ChainParams, spent: &[OutPoint]) -> Option<Value> {
    // On Dogecoin also for dunes ([`dune_caution`]): the more serious of the two, both notes kept.
    crate::shares::worse_caution(ord_caution(node, p, spent), dune_caution(node, p, spent))
}

/// The inscriptions' and .arcade items' part of [`caution`].
fn ord_caution(node: &Node, p: &ChainParams, spent: &[OutPoint]) -> Option<Value> {
    // .arcade items: a coin the names index here couldn't speak for is spent only when it is bigger than the coins
    // names sit on; said before Send.
    if arcade_ledger::arcnames::runs_on(p) && item_verdicts(node, p, spent).contains(&Held::Unknown) {
        return Some(crate::shares::caution(
            Trust::Grey,
            &format!("This arcade couldn't check these {} coins for .arcade names (its own copy of the chain hasn't read them yet, or the chain is only borrowed); they are spent because they are bigger than the coins names sit on (0.01). If this wallet holds .arcade names, double-check before sending.", p.name),
        ));
    }
    if unread_by_ord(p) && !spent.is_empty() {
        return Some(crate::shares::caution(
            Trust::Grey,
            &format!("This arcade can't check {} coins for inscriptions yet; coins small enough to carry one are kept out, and these are bigger. If this wallet holds inscriptions on {}, double-check before sending.", p.name, p.name),
        ));
    }
    if half_read(p) && !spent.is_empty() {
        return Some(crate::shares::caution(
            Trust::Grey,
            &format!("This arcade reads only one of the two ways inscriptions are written on {}, so it can't be sure these coins carry none; coins small enough to carry one are kept out, and these are bigger. If this wallet holds inscriptions on {}, double-check before sending.", p.name, p.name),
        ));
    }
    let start = ord::ord_start(p)?;
    let read_to = local_ord(node, p);
    let mut w = Walk::new();
    let worst = spent
        .iter()
        .map(|op| match here_at(node, p, start, read_to, op, 0, &mut w) {
            Held::Unknown => heard(p.chain_no, op).map(|(_, t)| t).unwrap_or(Trust::Grey),
            _ => Trust::Green,
        })
        .max()?;
    caution_for(worst)
}

/// The words for a send's coins backed only so well (see [`caution`]).
pub fn caution_for(t: Trust) -> Option<Value> {
    match t {
        Trust::Green => None,
        Trust::Yellow => Some(crate::shares::caution(t, "Only one arcade vouched that these coins carry no inscription. Double-check before sending: an inscription sent by mistake can't be taken back.")),
        Trust::Grey => Some(crate::shares::caution(t, "No arcade could check these coins for inscriptions; they are spent because they are bigger than the coins inscriptions are sent in (0.01; on Bitcoin 0.0001). If this wallet holds inscriptions, double-check before sending.")),
        // Coins arcades disagree about stay out of sends, so none is ever spent.
        Trust::Red => Some(crate::shares::caution(t, "Arcades disagree whether these coins carry an inscription. Don't send until that is cleared up.")),
    }
}

/// The rule: known free coins go; known carriers stay; unknown ones go only when big.
pub fn free_to_spend(v: Held, value: u64) -> bool {
    free_below(v, value, POSTAGE_MAX)
}

/// [`free_to_spend`] with chain `p`'s size for an unseen inscription ([`unseen_max`]).
pub fn free_to_spend_on(p: &ChainParams, v: Held, value: u64) -> bool {
    free_below(v, value, unseen_max(p))
}

fn free_below(v: Held, value: u64, unseen: u64) -> bool {
    match v {
        Held::No => true,
        Held::Yes => false,
        Held::Unknown => value > unseen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule() {
        assert!(free_to_spend(Held::No, 1));
        assert!(!free_to_spend(Held::Yes, 100 * 100_000_000));
        assert!(!free_to_spend(Held::Unknown, 100_000));
        assert!(!free_to_spend(Held::Unknown, POSTAGE_MAX));
        assert!(free_to_spend(Held::Unknown, POSTAGE_MAX + 1));
    }

    /// The test chain with inscriptions from block 1 (the test fixture's blocks are 1 to 3).
    fn from_block_1(p: &ChainParams) -> &'static ChainParams {
        let mut q = p.clone();
        q.net = "wjk";
        Box::leak(Box::new(q))
    }

    fn mark(node: &Node, c: u16, op: &OutPoint) {
        use arcade_store::KeyBuf;
        let key = KeyBuf::new().u16(c).bytes(&op.txid.0).u32(op.vout).u64(0).bytes(&[7u8; 36]).done();
        node.chain.store(c).write(|w| w.put(ord::LOC, &key, &[])).unwrap();
    }

    /// Kotia and the others whose inscriptions no index here reads (wallet-8): small
    /// coins stay out of sends, bigger ones go with a grey caution, and this arcade vouches for
    /// none of them to others.
    #[test]
    fn chains_with_unread_inscriptions_keep_small_coins_out() {
        use arcade_chain::params::{BITCOIN_MAIN, DOGECOIN_MAIN, KOTIA_MAIN};
        let t = crate::sitesvc::tests::setup();
        let (b, bel) = (&BITCOIN_MAIN, &KOTIA_MAIN);
        // (Bitcoin has its ord index since v0.1.203: the ordinary rules there, with its own postage size.)
        assert!(!unread_by_ord(b) && unread_by_ord(bel));
        // Bellscoin, Luckycoin and Junkcoin have their ord index since 2026-12-11; Kotia (no inscriptions anyone
        // writes) keeps the rule.
        for k in ["bel", "lky", "jkc"] {
            assert!(!unread_by_ord(arcade_chain::params::by_key(k).unwrap()), "{k}");
        }
        assert!(!unread_by_ord(&DOGECOIN_MAIN), "Dogecoin has its ord index: the ordinary rules");
        let coin = |vout: u32, value: u64| Utxo { outpoint: OutPoint { txid: arcade_chain::Hash256([7; 32]), vout }, value, script: vec![0x51] };
        let (postage, big) = (coin(0, BTC_POSTAGE_MAX), coin(1, BTC_POSTAGE_MAX + 1));
        let kept: Vec<u64> = keep_free(&t.node, b, vec![postage.clone(), big.clone()]).iter().map(|u| u.value).collect();
        assert_eq!(kept, vec![BTC_POSTAGE_MAX + 1], "a coin of ord's postage stays out");
        let c = caution(&t.node, b, &[big.outpoint]).expect("a caution");
        assert_eq!(c["level"], "grey");
        let c = caution(&t.node, bel, &[big.outpoint]).expect("a caution");
        assert_eq!(c["level"], "grey");
        assert!(c["note"].as_str().unwrap().contains("can't check Kotia coins"), "{c}");
        // Kotia: coins of 0.01 or less are kept out there too.
        assert!(keep_free(&t.node, bel, vec![coin(2, POSTAGE_MAX)]).is_empty());
        assert_eq!(keep_free(&t.node, bel, vec![coin(3, POSTAGE_MAX + 1)]).len(), 1);
        // Asked by another arcade: nothing vouched free.
        let a = answer(&t.node, bel, &json!({"outpoints": [format!("{}:0", arcade_chain::Hash256([7; 32]))]})).unwrap();
        assert_eq!(a["free"], json!([]));
        // Bellscoin and Junkcoin: their ord index reads one envelope kind of two (review of #137), so small coins stay
        // out of sends and bigger ones go with a grey caution that says why; Luckycoin (Doginals only) doesn't.
        for k in ["bel", "jkc"] {
            let c = arcade_chain::params::by_key(k).unwrap();
            assert!(half_read(c), "{k}");
            assert!(keep_free(&t.node, c, vec![coin(4, POSTAGE_MAX)]).is_empty(), "{k}: a small coin stays out");
            assert_eq!(keep_free(&t.node, c, vec![coin(5, POSTAGE_MAX + 1)]).len(), 1, "{k}");
            let n = caution(&t.node, c, &[coin(5, POSTAGE_MAX + 1).outpoint]).expect("a caution");
            assert_eq!(n["level"], "grey");
            assert!(n["note"].as_str().unwrap().contains("only one of the two ways"), "{n}");
        }
        assert!(!half_read(arcade_chain::params::by_key("lky").unwrap()) && !half_read(&DOGECOIN_MAIN));
    }

    #[test]
    fn inscribed_coins_stay_out_of_sends() {
        use crate::sitesvc::tests::{p2pkh, setup, tx};
        let t = setup();
        let p = from_block_1(t.p);
        let c = p.chain_no;
        let a = p2pkh(1);
        let coin = |vout: u32, value: u64, txid| Utxo { outpoint: OutPoint { txid, vout }, value, script: a.clone() };
        // A's change from block 2 (1900, small) and a big coin of the same shape.
        let change = coin(1, 1900, t.spend.txid);
        let ops = |v: &[Utxo]| v.iter().map(|u| u.outpoint).collect::<Vec<_>>();

        // Below the chain's first inscription block: nothing can carry one.
        assert_eq!(keep_free(&t.node, t.p, vec![change.clone()]).len(), 1);

        // No ord index here and nobody to ask: the small coin stays, a big one may go.
        t.node.app.store.write(|w| w.put(arcade_app::META, b"home_indexes", br#"["addresses","messages"]"#)).unwrap();
        assert!(keep_free(&t.node, p, vec![change.clone()]).is_empty());
        let big = Utxo { value: POSTAGE_MAX + 1, ..change.clone() };
        assert_eq!(keep_free(&t.node, p, vec![big.clone()]).len(), 1);
        // ... and its send says nobody could check it (grey).
        HEARD.lock().unwrap().take();
        assert_eq!(caution(&t.node, p, &[big.outpoint]).unwrap()["level"], "grey");

        // What the mesh said, as ask_mesh keeps it. One arcade said free: spent, with a yellow caution.
        let say = |held: bool, t: Trust| note(HEARD.lock().unwrap().get_or_insert_with(HashMap::new), (c, change.outpoint), held, t, std::time::Instant::now());
        say(false, Trust::Yellow);
        assert_eq!(ops(&keep_free(&t.node, p, vec![change.clone()])), vec![change.outpoint]);
        let warn = caution(&t.node, p, &[change.outpoint]).expect("a caution on one source");
        assert_eq!(warn["level"], "yellow");
        assert!(warn["note"].as_str().unwrap().contains("Only one arcade vouched"));
        // Two independent arcades agree: free, no caution.
        say(false, Trust::Green);
        assert_eq!(keep_free(&t.node, p, vec![change.clone()]).len(), 1);
        assert!(caution(&t.node, p, &[change.outpoint]).is_none());
        // Arcades disagree: held, whatever its size.
        say(true, Trust::Red);
        assert!(keep_free(&t.node, p, vec![change.clone()]).is_empty());
        assert!(keep_free(&t.node, p, vec![big.clone()]).is_empty(), "a coin arcades disagree about stays out");
        HEARD.lock().unwrap().take();

        // The ord index kept and read past the coin's block: it is free.
        t.node.app.store.write(|w| w.put(arcade_app::META, b"home_indexes", br#"["addresses","messages","ord"]"#)).unwrap();
        // (The index's tables, as an arcade keeping it has them.)
        t.node.chain.add_indexer(c, std::sync::Arc::new(ord::OrdIndexer::new(&[]))).unwrap();
        t.node.chain.set_indexed_to(c, "ord.v1", Some(3)).unwrap();
        assert_eq!(ops(&keep_free(&t.node, p, vec![change.clone()])), vec![change.outpoint]);
        // This arcade's own index: green, no caution, whatever the mesh said before.
        note(HEARD.lock().unwrap().get_or_insert_with(HashMap::new), (c, change.outpoint), false, Trust::Yellow, std::time::Instant::now());
        assert!(caution(&t.node, p, &[change.outpoint]).is_none());
        HEARD.lock().unwrap().take();
        // Not yet read that far: unknown again.
        t.node.chain.set_indexed_to(c, "ord.v1", Some(1)).unwrap();
        assert!(keep_free(&t.node, p, vec![change.clone()]).is_empty());
        t.node.chain.set_indexed_to(c, "ord.v1", Some(3)).unwrap();

        // A waiting transaction spending the free coin: its outputs are free.
        let ours = tx(&[(t.spend.txid, 1)], &[(1500, a.clone())], 7);
        assert!(t.node.chain.mempool_add(p, &ours, 1).unwrap());
        assert_eq!(keep_free(&t.node, p, vec![coin(0, 1500, ours.txid)]).len(), 1);

        // The coin carries an inscription: left out, and so is what a waiting spend of it makes.
        mark(&t.node, c, &change.outpoint);
        HEARD.lock().unwrap().take();
        assert!(keep_free(&t.node, p, vec![change.clone()]).is_empty());
        assert!(keep_free(&t.node, p, vec![coin(0, 1500, ours.txid)]).is_empty());
        let big_carrier = Utxo { value: 50 * 100_000_000, ..change.clone() };
        assert!(keep_free(&t.node, p, vec![big_carrier]).is_empty(), "a known carrier stays whatever its size");

        // The answer another arcade gives.
        let v = answer(&t.node, p, &json!({"outpoints": [format!("{}:1", t.spend.txid.to_hex()), format!("{}:0", t.spend.txid.to_hex()), "junk"]})).unwrap();
        assert_eq!(v["held"], json!([format!("{}:1", t.spend.txid.to_hex())]));
        assert_eq!(v["free"], json!([format!("{}:0", t.spend.txid.to_hex())]));
        // And which inscriptions sit on the held coin, where: what a borrowing arcade sends one by (crate::ordsend).
        assert_eq!(v["on"], json!({format!("{}:1", t.spend.txid.to_hex()): [{"id": ord::iid_str(&[7u8; 36]), "offset": 0, "number": null}]}));
    }

    /// A waiting inscription written in a witness (Bitcoin, Litecoin) is seen as one, as the Dogecoin family's is.
    #[test]
    fn a_waiting_witness_inscription_is_seen() {
        use crate::sitesvc::tests::{p2pkh, tx};
        let p = crate::chains::find("ltc").unwrap();
        let mut t = tx(&[(arcade_chain::Hash256([7; 32]), 0)], &[(10_000, p2pkh(1))], 0);
        assert!(!makes_one(p, &t));
        t.inputs[0].witness = vec![b"\x00\x63\x03ord\x68".to_vec(), vec![0xc0; 33]];
        assert!(makes_one(p, &t));
    }

    /// What was said of a coin runs out, unless the same is said again an hour later.
    #[test]
    fn what_was_heard_runs_out() {
        let (c, op) = (u16::MAX, OutPoint { txid: arcade_chain::Hash256([9; 32]), vout: 0 });
        let now = std::time::Instant::now();
        let Some(old) = now.checked_sub(std::time::Duration::from_secs(SETTLED_SECS + SAID_SECS + 1)) else { return };
        let later = old + std::time::Duration::from_secs(SETTLED_SECS);
        // (Another test empties the list while it runs: each look is under one lock.)
        let said = |all: &[(bool, Trust, std::time::Instant)]| {
            let mut g = HEARD.lock().unwrap();
            let m = g.get_or_insert_with(HashMap::new);
            m.remove(&(c, op));
            for (yes, trust, at) in all {
                note(m, (c, op), *yes, *trust, *at);
            }
            m[&(c, op)].stands()
        };
        let (g, y) = (Trust::Green, Trust::Yellow);
        assert!(said(&[(false, g, now)]) && !said(&[(false, g, old)]));
        assert!(said(&[(false, g, old), (false, g, later)]), "the same an hour on: settled");
        assert!(!said(&[(false, g, old), (true, g, later)]), "another answer starts over");
        assert!(!said(&[(false, y, old), (false, y, later)]), "one arcade's word is never settled");
        assert!(!said(&[(false, y, old), (false, g, later)]) && !said(&[(false, g, old), (false, y, later)]));
    }

    /// docs/DUNES.md: explorer.dune_outpoints answers only where the dunes index is kept; off Dogecoin
    /// every coin is free.
    #[test]
    fn the_dune_answer() {
        use crate::sitesvc::tests::setup;
        let t = setup();
        let op = format!("{}:1", t.spend.txid.to_hex());
        let free = dune_answer(&t.node, t.p, &json!({"outpoints": [op.clone()]})).unwrap();
        assert_eq!(free["held"], json!([]), "not Dogecoin");
        let mut q = t.p.clone();
        q.net = "doge";
        let p: &'static ChainParams = Box::leak(Box::new(q));
        assert!(dune_answer(&t.node, p, &json!({"outpoints": [op.clone()]})).unwrap_err().contains("dunes index"));
        t.node.app.store.write(|w| w.put(arcade_app::META, b"home_indexes", br#"["addresses","messages","dunes"]"#)).unwrap();
        t.node.chain.add_indexer(p.chain_no, std::sync::Arc::new(arcade_ledger::dunes::DunesIndexer)).unwrap();
        t.node.chain.set_indexed_to(p.chain_no, arcade_ledger::dunes::INDEX, Some(3)).unwrap();
        // Below the dunes' first block: free.
        assert_eq!(dune_answer(&t.node, p, &json!({"outpoints": [op.clone()]})).unwrap()["free"], json!([op]));
    }

    #[test]
    fn verdicts_combine_worst_first() {
        assert_eq!(both(Held::No, Held::No), Held::No);
        assert_eq!(both(Held::No, Held::Unknown), Held::Unknown);
        assert_eq!(both(Held::Unknown, Held::Yes), Held::Yes);
        assert_eq!(both(Held::Yes, Held::No), Held::Yes);
    }

    /// Dunes (docs/DUNES.md): a coin holding dunes never goes in a plain send, whatever its size; with the
    /// dunes index kept but behind, coins it hasn't read stay out too; off Dogecoin nothing is asked.
    #[test]
    fn dune_coins_stay_out_of_sends() {
        use crate::sitesvc::tests::{p2pkh, setup};
        let t = setup();
        let a = p2pkh(1);
        // The test chain as Dogecoin with dunes from block 1 (its blocks are 1 to 3).
        let mut q = t.p.clone();
        q.net = "doge";
        let p: &'static ChainParams = Box::leak(Box::new(q));
        let c = p.chain_no;
        let big = Utxo { outpoint: OutPoint { txid: t.spend.txid, vout: 1 }, value: 50 * 100_000_000, script: a.clone() };
        // The coins are below block 5,084,000: no dunes can be on them.
        assert_eq!(dune_verdicts(&t.node, p, &[big.clone()]), vec![Held::No]);
        assert_eq!(dune_verdicts(&t.node, t.p, &[big.clone()]), vec![Held::No], "not Dogecoin");
        // A coin holding dunes, with the index kept and read past it (the check made at any height).
        t.node.app.store.write(|w| w.put(arcade_app::META, b"home_indexes", br#"["addresses","messages","dunes"]"#)).unwrap();
        t.node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::dunes::DunesIndexer)).unwrap();
        let mut bal = std::collections::BTreeMap::new();
        bal.insert(1u128 << 16, 5u128);
        t.node.chain.store(c).write(|w| w.put(arcade_ledger::dunes::OUT, &arcade_ledger::dunes::out_key(c, &big.outpoint), &arcade_ledger::dunes::balance_encode(&bal))).unwrap();
        t.node.chain.set_indexed_to(c, arcade_ledger::dunes::INDEX, Some(3)).unwrap();
        let read = local_dunes(&t.node, p);
        assert_eq!(read, Some(Some(3)));
        assert_eq!(dune_here(&t.node, p, read, &big.outpoint, 0, &mut Walk::new()), Held::No, "below the dunes' first block it is never asked");
        assert!(arcade_ledger::dunes::carries(&t.node.chain, c, &big.outpoint).unwrap());
        // A waiting transaction carrying a dunestone: its coins hold dunes, kept out whatever their size.
        let mut stone = vec![0x6a, 1, b'D', 2];
        stone.extend_from_slice(&[12, 1]);
        let ours = crate::sitesvc::tests::tx(&[(t.spend.txid, 1)], &[(0, stone), (1500, a.clone())], 9);
        assert!(t.node.chain.mempool_add(p, &ours, 1).unwrap());
        let change = Utxo { outpoint: OutPoint { txid: ours.txid, vout: 1 }, value: 40 * 100_000_000, script: a.clone() };
        assert_eq!(dune_verdicts(&t.node, p, &[change.clone()]), vec![Held::Yes]);
        assert!(keep_free(&t.node, p, vec![change]).is_empty(), "a dune send's change stays out of plain sends");
    }

    /// The test chain as Dogecoin (dunes are asked about), with the home index list given.
    fn as_doge(t: &crate::sitesvc::tests::T, indexes: &str) -> &'static ChainParams {
        let mut q = t.p.clone();
        q.net = "doge";
        t.node.app.store.write(|w| w.put(arcade_app::META, b"home_indexes", indexes.as_bytes())).unwrap();
        Box::leak(Box::new(q))
    }

    /// A coin of a transaction this arcade has never seen (so its own index and pool can't tell), named by `tag`.
    fn unseen(tag: u8, value: u64) -> Utxo {
        Utxo { outpoint: OutPoint { txid: arcade_chain::Hash256([tag; 32]), vout: 0 }, value, script: vec![0x51] }
    }

    /// What the mesh said of a coin's dunes, as the ask keeps it.
    fn say(c: u16, u: &Utxo, dunes: Option<(bool, Trust)>) {
        dune_heard_put(c, [(u.outpoint, dunes)]);
    }

    /// Whether the dunes side lets a send spend the coin (inscriptions are the other tests').
    fn dunes_let_go(t: &crate::sitesvc::tests::T, p: &'static ChainParams, u: &Utxo) -> bool {
        free_to_spend_on(p, dune_verdicts(&t.node, p, std::slice::from_ref(u))[0], u.value)
    }

    #[test]
    fn the_dune_rule() {
        let v = |held, trust| DuneView { held, trust };
        for kept in [true, false] {
            // This arcade's own word stands, whatever the mesh said.
            assert_eq!(dune_view(Held::Yes, kept, Some((false, Trust::Green))), v(Held::Yes, Trust::Green));
            assert_eq!(dune_view(Held::No, kept, Some((true, Trust::Green))), v(Held::No, Trust::Green));
            // "Holds dunes" from anyone keeps the coin out.
            assert_eq!(dune_view(Held::Unknown, kept, Some((true, Trust::Yellow))).held, Held::Yes);
            assert_eq!(dune_view(Held::Unknown, kept, Some((true, Trust::Red))).held, Held::Yes);
            assert_eq!(dune_view(Held::Unknown, kept, None), v(Held::Unknown, Trust::Grey));
        }
        // The index kept here: "holds none" is never taken from the mesh, from one arcade or from three.
        assert_eq!(dune_view(Held::Unknown, true, Some((false, Trust::Yellow))), v(Held::Unknown, Trust::Grey));
        assert_eq!(dune_view(Held::Unknown, true, Some((false, Trust::Green))), v(Held::Unknown, Trust::Grey));
        // Not kept: two arcades that agree free a coin; one alone doesn't.
        assert_eq!(dune_view(Held::Unknown, false, Some((false, Trust::Green))), v(Held::No, Trust::Green));
        assert_eq!(dune_view(Held::Unknown, false, Some((false, Trust::Yellow))), v(Held::Unknown, Trust::Yellow));
        // Nobody is asked about a small coin where the index is kept: no answer could free it.
        assert!(!dune_worth_asking(true, POSTAGE_MAX));
        assert!(dune_worth_asking(true, POSTAGE_MAX + 1));
        assert!(dune_worth_asking(false, 100_000));
    }

    /// Review of PR 105 (2026-12-07), finding 1: with the Dunes index here still building, one arcade answering
    /// "free" for a 0.001 coin holding dunes let wallet.send spend it, and the dunes went to the payee.
    #[test]
    fn a_free_from_the_mesh_never_unlocks_a_coin_while_the_index_here_is_behind() {
        let t = crate::sitesvc::tests::setup();
        let p = as_doge(&t, r#"["addresses","messages","dunes"]"#);
        let c = p.chain_no;
        t.node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::dunes::DunesIndexer)).unwrap();
        t.node.chain.set_indexed_to(c, arcade_ledger::dunes::INDEX, Some(1)).unwrap();
        let (small, big) = (unseen(0xd1, 100_000), unseen(0xd2, 5 * 100_000_000));
        for said in [Some((false, Trust::Yellow)), Some((false, Trust::Green)), None] {
            say(c, &small, said);
            say(c, &big, said);
            assert_eq!(dune_verdicts(&t.node, p, &[small.clone(), big.clone()]), vec![Held::Unknown, Held::Unknown], "{said:?}");
            let kept: Vec<u64> = keep_free(&t.node, p, vec![small.clone(), big.clone()]).iter().map(|u| u.value).collect();
            assert_eq!(kept, vec![big.value], "{said:?}: the dune-sized coin stays out; the big one may go");
            assert!(!dunes_let_go(&t, p, &small) && dunes_let_go(&t, p, &big));
            // ... and the big one's send says its dunes couldn't be checked, and where the index stands.
            let warn = dune_caution(&t.node, p, &[big.outpoint]).expect("a caution");
            assert_eq!(warn["level"], "grey", "{said:?}");
            assert!(warn["note"].as_str().unwrap().contains("the Dunes index here has read to block 1 of 2"), "{warn}");
            assert!(caution(&t.node, p, &[big.outpoint]).unwrap()["note"].as_str().unwrap().contains("checked for dunes"), "the send's caution carries it");
        }
        // "Holds dunes" from one arcade is enough to keep a coin of any size out.
        say(c, &big, Some((true, Trust::Yellow)));
        assert!(keep_free(&t.node, p, vec![big.clone()]).is_empty());
        // The send that comes up short is told why, with the index's progress.
        say(c, &big, None);
        let note = dunes_held_note(&t.node, p, &[small.clone(), big.clone()]).expect("a note");
        assert!(note.contains("1 coin(s) of 0.01") && note.contains("may hold dunes") && note.contains("read to block 1 of 2"), "{note}");
        assert!(!note.contains("inscription"), "{note}");
    }

    /// Finding 1, where the Dunes index isn't kept: "holds none" frees a coin only from two arcades that agree; one
    /// arcade's word leaves a small coin out and puts a yellow caution on a big one. Finding 2: a coin nobody could
    /// check is spendable when it is bigger than the coins dunes sit on, with a grey caution.
    #[test]
    fn without_the_dunes_index_a_coin_is_freed_by_two_arcades_only() {
        let t = crate::sitesvc::tests::setup();
        let p = as_doge(&t, r#"["addresses","messages"]"#);
        let c = p.chain_no;
        assert_eq!(local_dunes(&t.node, p), None);
        let (small, big) = (unseen(0xd3, 100_000), unseen(0xd4, 5 * 100_000_000));
        let free = |u: &Utxo| dunes_let_go(&t, p, u);
        // Nobody could tell.
        say(c, &small, None);
        say(c, &big, None);
        assert!(!free(&small) && free(&big));
        assert!(keep_free(&t.node, p, vec![small.clone()]).is_empty());
        let warn = dune_caution(&t.node, p, &[big.outpoint]).expect("a caution");
        assert_eq!(warn["level"], "grey");
        assert!(warn["note"].as_str().unwrap().contains("couldn't be checked for dunes"), "{warn}");
        let note = dunes_held_note(&t.node, p, &[small.clone(), big.clone()]).expect("a note");
        assert!(note.contains("may hold dunes") && note.contains("keeps no Dunes index"), "{note}");
        // One arcade says free.
        say(c, &small, Some((false, Trust::Yellow)));
        say(c, &big, Some((false, Trust::Yellow)));
        assert!(!free(&small) && free(&big));
        assert!(keep_free(&t.node, p, vec![small.clone()]).is_empty(), "one arcade's word doesn't free a dune-sized coin");
        assert_eq!(dune_caution(&t.node, p, &[big.outpoint]).unwrap()["level"], "yellow");
        // Two agree: free, nothing to caution.
        say(c, &small, Some((false, Trust::Green)));
        say(c, &big, Some((false, Trust::Green)));
        assert!(free(&small) && free(&big));
        assert!(dune_caution(&t.node, p, &[small.outpoint, big.outpoint]).is_none());
        assert!(dunes_held_note(&t.node, p, &[small.clone(), big.clone()]).is_none());
        // They disagree, or one says it holds dunes: out, whatever its size.
        say(c, &big, Some((true, Trust::Red)));
        assert!(!free(&big) && keep_free(&t.node, p, vec![big.clone()]).is_empty());
    }

    /// Finding 2: what the mesh said of a coin, "nobody could tell" included, is kept a few minutes, so a send's
    /// preview and the send itself don't each wait for the same coins; and off Dogecoin nothing changes.
    #[test]
    fn a_coin_nobody_could_tell_about_is_not_asked_about_again_at_once() {
        let t = crate::sitesvc::tests::setup();
        let p = as_doge(&t, r#"["addresses","messages"]"#);
        let c = p.chain_no;
        let coin = unseen(0xd5, 5 * 100_000_000);
        assert_eq!(dune_heard(c, &coin.outpoint), None, "never asked");
        dune_heard_put(c, [(coin.outpoint, None)]);
        assert_eq!(dune_heard(c, &coin.outpoint), Some(None), "asked, and nobody could tell: not asked again for now");
        // An answer older than DUNE_HEARD_SECS is forgotten (where this machine has been up that long).
        if let Some(old) = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(DUNE_HEARD_SECS + 1)) {
            DUNE_HEARD.lock().unwrap().as_mut().unwrap().insert((c, coin.outpoint), (Some((false, Trust::Green)), old));
            assert_eq!(dune_heard(c, &coin.outpoint), None);
        }
        // Not Dogecoin: every coin holds none, and the verdicts are the inscriptions' own.
        let coins = [unseen(0xd6, 100_000), unseen(0xd7, 5 * 100_000_000)];
        assert!(dune_views(&t.node, t.p, &coins).iter().all(|v| *v == DuneView { held: Held::No, trust: Trust::Green }));
        assert_eq!(verdicts(&t.node, t.p, &coins), ord_verdicts(&t.node, t.p, &coins));
        assert!(dunes_held_note(&t.node, t.p, &coins).is_none());
    }

    /// Finding 6: a diamond-shaped chain of waiting transactions (each spending two coins of the one before) is
    /// walked once a transaction, not once a path (2^24 here), for dunes and for inscriptions; and a walk that has
    /// read its share answers Unknown.
    #[test]
    fn a_diamond_of_waiting_transactions_is_walked_once() {
        use crate::sitesvc::tests::{p2pkh, setup, tx};
        let t = setup();
        let p = as_doge(&t, r#"["addresses","messages","dunes"]"#);
        let a = p2pkh(1);
        // The first spends a confirmed coin from before any dune; 23 more each spend both coins of the one before.
        let mut last = tx(&[(t.spend.txid, 1)], &[(900, a.clone()), (900, a.clone())], 100);
        assert!(t.node.chain.mempool_add(p, &last, 1).unwrap());
        for n in 1..24u32 {
            last = tx(&[(last.txid, 0), (last.txid, 1)], &[(900 - n as u64, a.clone()), (900 - n as u64, a.clone())], 100 + n);
            assert!(t.node.chain.mempool_add(p, &last, 1).unwrap());
        }
        let top = OutPoint { txid: last.txid, vout: 0 };
        let read = local_dunes(&t.node, p);
        let mut w = Walk::new();
        assert_eq!(dune_here(&t.node, p, read, &top, 0, &mut w), Held::No);
        assert_eq!(WALK_MOST - w.left, 24, "each waiting transaction read once");
        // The other coin of the same transaction: already known, nothing read.
        assert_eq!(dune_here(&t.node, p, read, &OutPoint { txid: last.txid, vout: 1 }, 0, &mut w), Held::No);
        assert_eq!(WALK_MOST - w.left, 24);
        // Inscriptions, the same walk (no inscription could be made before block `start`).
        let mut w = Walk::new();
        assert_eq!(here_at(&t.node, p, u32::MAX, None, &top, 0, &mut w), Held::No);
        assert_eq!(WALK_MOST - w.left, 24);
        // A walk that has read its share: Unknown, so a small coin stays out and nothing is vouched for.
        let mut w = Walk { seen: HashMap::new(), left: 5 };
        assert_eq!(dune_here(&t.node, p, read, &top, 0, &mut w), Held::Unknown);
        let mut w = Walk { seen: HashMap::new(), left: 5 };
        assert_eq!(here_at(&t.node, p, u32::MAX, None, &top, 0, &mut w), Held::Unknown);
        // An Unknown that only the depth limit made is worked out again from nearer the coin.
        let mut w = Walk::new();
        w.keep(top.txid, 20, Held::Unknown);
        assert_eq!(w.known(&top.txid, 25), Some(Held::Unknown));
        assert_eq!(w.known(&top.txid, 3), None);
        assert_eq!(dune_here(&t.node, p, read, &top, 0, &mut w), Held::No);
    }

    #[test]
    fn the_mesh_verdict() {
        // Nobody could tell.
        assert_eq!(mesh_verdict(0, 0), None);
        // Free: green from two independent arcades, yellow from one.
        assert_eq!(mesh_verdict(0, 2), Some((Held::No, Trust::Green)));
        assert_eq!(mesh_verdict(0, 3), Some((Held::No, Trust::Green)));
        assert_eq!(mesh_verdict(0, 1), Some((Held::No, Trust::Yellow)));
        // Held: kept out either way.
        assert_eq!(mesh_verdict(1, 0), Some((Held::Yes, Trust::Yellow)));
        assert_eq!(mesh_verdict(2, 0), Some((Held::Yes, Trust::Green)));
        // They disagree: red, and held.
        assert_eq!(mesh_verdict(1, 1), Some((Held::Yes, Trust::Red)));
        assert_eq!(mesh_verdict(1, 5), Some((Held::Yes, Trust::Red)));
        assert!(!free_to_spend(mesh_verdict(1, 5).unwrap().0, 50 * 100_000_000));
    }

    #[test]
    fn answers_are_counted_once_per_arcade() {
        let t = "ab".repeat(32);
        let (a, b, z) = (format!("{t}:0"), format!("{t}:1"), format!("{}:0", "cd".repeat(32)));
        let ops: Vec<OutPoint> = [&a, &b].iter().map(|s| parse_op(s).unwrap()).collect();
        let answers = vec![
            (json!({"held": [], "free": [a, b]}), "n1".to_string()),
            // The same arcade again: not a second source.
            (json!({"held": [], "free": [a, b]}), "n1".to_string()),
            // Another one: agrees on a, names b both held and free (held), and a coin not asked about.
            (json!({"held": [b, z], "free": [a, b]}), "n2".to_string()),
        ];
        let n = tally(&answers, &ops);
        assert_eq!(n[&ops[0]], (0, 2));
        assert_eq!(n[&ops[1]], (1, 1));
        assert_eq!(n.len(), 2);
        assert_eq!(mesh_verdict(n[&ops[0]].0, n[&ops[0]].1), Some((Held::No, Trust::Green)));
        assert_eq!(mesh_verdict(n[&ops[1]].0, n[&ops[1]].1), Some((Held::Yes, Trust::Red)));
        // One arcade only: yellow.
        let n = tally(&answers[..2], &ops);
        assert_eq!(mesh_verdict(n[&ops[0]].0, n[&ops[0]].1), Some((Held::No, Trust::Yellow)));
    }

    #[test]
    fn cautions_by_colour() {
        assert!(caution_for(Trust::Green).is_none());
        for (t, level) in [(Trust::Yellow, "yellow"), (Trust::Grey, "grey"), (Trust::Red, "red")] {
            let c = caution_for(t).unwrap();
            assert_eq!(c["level"], level);
            assert!(c["note"].as_str().is_some_and(|n| !n.is_empty()));
        }
    }

    #[test]
    fn outpoints_parse() {
        let t = "ab".repeat(32);
        assert_eq!(parse_op(&format!("{t}:3")).map(|o| o.vout), Some(3));
        assert!(parse_op("nope").is_none());
        assert!(parse_op(&format!("{t}:x")).is_none());
    }
}
