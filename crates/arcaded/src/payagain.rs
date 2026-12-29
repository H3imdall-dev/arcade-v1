//! A payment on a borrowed chain that was answered with an error, and the same payment asked again.
//!
//! An error from the lenders, or no answer at all, doesn't settle whether a payment went out. So a payment that got no
//! "taken" is written down with its coins, and the same one (the same amount to the same address) asked again spends
//! those coins again: a chain takes only one of
//! two transactions that share a coin, so it can't be paid twice. When the first one has turned up meanwhile (or, its
//! txid changed on the way, another that spends its coin and pays the same), nothing is sent and the owner is told once;
//! asked after that, it is a second payment. A try that can neither be repeated nor ruled out holds the payment back for
//! a day at most: then the owner is told that too, once.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_chain::{OutPoint, Tx};
use arcade_wallet::tx::{CoinControl, Utxo};
use serde_json::{json, Value};

const KEY: &[u8] = b"pay_unsure";
/// How long a try that can neither be repeated nor ruled out holds the same payment back. (Any other is kept until a
/// block shows its coin spent.)
const HOLD: u64 = 86_400;
/// Tries kept in all; past this the oldest go.
const MOST: usize = 500;

fn load(node: &Node) -> Vec<Value> {
    node.app.store.read(|r| r.get(arcade_app::META, KEY)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

/// The list read, changed and written in one go: sends run side by side, and neither may lose the other's note.
fn edit(node: &Node, change: impl FnOnce(&mut Vec<Value>)) {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let was = load(node);
    let mut l = was.clone();
    change(&mut l);
    if l != was {
        let _ = node.app.store.write(|w| w.put(arcade_app::META, KEY, json!(l).to_string().as_bytes()));
    }
}

fn same(v: &Value, p: &ChainParams, to: &[u8], amount: u64) -> bool {
    v["chain"] == p.key && v["to"] == hex::encode(to).as_str() && v["amount"] == amount
}

/// `tx`, paying `amount` to script `to`, is about to go out: written down before anybody hears it, until somebody says
/// they took it ([`settled`]).
pub fn note(node: &Node, p: &ChainParams, tx: &Tx, to: &[u8], amount: u64) {
    let now = arcade_app::now();
    let raw = hex::encode(&tx.raw);
    edit(node, |l| {
        let first = l.iter().filter(|v| same(v, p, to, amount)).filter_map(|v| v["first"].as_u64()).min().unwrap_or(now);
        l.retain(|v| v["raw"] != raw.as_str());
        l.push(json!({"chain": p.key, "to": hex::encode(to), "amount": amount, "raw": raw, "at": now, "first": first}));
        let over = l.len().saturating_sub(MOST);
        l.drain(..over);
    });
}

/// Nobody took that payment; `answers` as the lenders gave them. Whether each one that answered says a coin of it is
/// missing or spent is kept with its tries (a coin that is really gone must not hold the payment back for good).
pub fn answered(node: &Node, p: &ChainParams, to: &[u8], amount: u64, answers: &Value) {
    let mut codes = answers.as_array().into_iter().flatten().filter_map(|a| a["code"].as_str()).filter(|c| *c != "unreachable").peekable();
    if codes.peek().is_none() {
        return;
    }
    let gone = codes.all(|c| c == "missing_coin");
    edit(node, |l| l.iter_mut().filter(|v| same(v, p, to, amount)).for_each(|v| v["gone"] = json!(gone)));
}

/// That payment was taken now: nothing is unsure about it any more.
pub fn settled(node: &Node, p: &ChainParams, to: &[u8], amount: u64) {
    edit(node, |l| l.retain(|v| !same(v, p, to, amount)));
}

/// Where an earlier try stands, by the coins it spends.
#[derive(Debug, PartialEq)]
enum Coins {
    /// All still there for this wallet to spend.
    Free,
    /// A block has another transaction (its txid) that spends one and pays the same: the payment went out.
    Paid(String),
    /// A block has another transaction that spends one and doesn't pay this: the earlier try can't go through any more.
    Taken,
    /// None of those can be said now.
    Untold,
}

fn coins_of(node: &Node, p: &ChainParams, tx: &Tx, to: &[u8], amount: u64) -> Coins {
    let id = tx.txid.to_hex();
    let mut taken = false;
    let mut unread = false;
    // (Lenders' "ahead" names no transaction: not told.)
    for s in tx.inputs.iter().filter_map(|i| crate::borrow::spent_by(node, p, &i.prevout)).filter(|s| s.len() == 64 && *s != id) {
        // Only this wallet signs for the coin: a spender not known here is this try with its txid changed on the way,
        // until its outputs say otherwise.
        let spender = arcade_chain::Hash256::from_hex(&s).ok().and_then(|h| crate::swaps::tx_of(node, p, &h));
        match spender {
            Some(t) if t.outputs.iter().any(|o| o.value == amount && o.script_pubkey == to) => return Coins::Paid(s),
            Some(_) => taken = true,
            None if crate::receipts::receipt(node, p.key, &s).is_some() => taken = true,
            None => unread = true,
        }
    }
    if unread {
        return Coins::Untold;
    }
    if taken {
        return Coins::Taken;
    }
    let waiting = crate::borrow::waiting_spent(p.key);
    let made: Vec<Tx> = crate::borrow::pool_txs(p);
    let there = |o: &OutPoint| crate::borrow::unspent_coin(node, p, o).is_some() || made.iter().any(|t| t.txid == o.txid && (o.vout as usize) < t.outputs.len());
    if tx.inputs.iter().all(|i| !waiting.contains(&i.prevout) && there(&i.prevout)) {
        Coins::Free
    } else {
        Coins::Untold
    }
}

/// The earlier tries of a payment that can still go through: the coins of each.
pub struct Tries<'a> {
    node: &'a Node,
    p: &'static ChainParams,
    to: Vec<u8>,
    amount: u64,
    coins: Vec<Vec<OutPoint>>,
    /// The first of them is [`HOLD`] old.
    old: bool,
}

impl Tries<'_> {
    pub fn is_empty(&self) -> bool {
        self.coins.is_empty()
    }

    /// Whether one of them spends `coin`.
    pub fn spend(&self, coin: &OutPoint) -> bool {
        self.coins.iter().flatten().any(|o| o == coin)
    }

    /// Held back long enough: forgotten, and said.
    fn let_go(&self) -> String {
        settled(self.node, self.p, &self.to, self.amount);
        let_go_text(self.coins.first().and_then(|c| c.first()).map(|o| format!("the coin {}:{}", o.txid.to_hex(), o.vout)).unwrap_or_default().as_str())
    }
}

fn let_go_text(what: &str) -> String {
    format!("the payment of this amount to this address you tried before can't be settled from here ({what}): for a day it could neither be sent again nor shown to have gone through. Ask the receiver whether it arrived. Nothing was sent. Look at it again: asked again, it is a new payment from other coins")
}

/// Before `amount` is paid to script `to`: the earlier tries that can still go through (none: no such try). Err when an
/// earlier one turned up, or when it can't be told yet.
pub fn before<'a>(node: &'a Node, p: &'static ChainParams, to: &[u8], amount: u64) -> Result<Tries<'a>, String> {
    let now = arcade_app::now();
    let mut tries = Tries { node, p, to: to.to_vec(), amount, coins: Vec::new(), old: false };
    let (mut out, mut untold, mut gone) = (None, None, None);
    // (Lenders may be asked meanwhile: the list isn't held for that, only for taking the tries that are over out of it.)
    let tried: Vec<Value> = load(node).into_iter().filter(|v| same(v, p, to, amount)).collect();
    let mut over: Vec<Value> = Vec::new();
    for v in &tried {
        let Some(tx) = v["raw"].as_str().and_then(|h| hex::decode(h).ok()).and_then(|b| Tx::parse_with(&b, &p.format).ok()) else {
            over.push(v["raw"].clone());
            continue;
        };
        if crate::ownwait::where_is(node, p, &tx) != crate::ownwait::Where::Neither {
            out = Some(tx.txid.to_hex());
            continue;
        }
        match coins_of(node, p, &tx, to, amount) {
            Coins::Paid(id) => out = Some(id),
            Coins::Taken => {
                over.push(v["raw"].clone());
                continue;
            }
            Coins::Free => {
                tries.coins.push(tx.inputs.iter().map(|i| i.prevout).collect());
                gone = gone.take().or((v["gone"] == true).then(|| tx.txid.to_hex()));
            }
            Coins::Untold => untold = Some(tx.txid.to_hex()),
        }
        tries.old |= v["first"].as_u64().unwrap_or(0) + HOLD <= now;
    }
    // Neither to be repeated (its coins are spoken for, or every lender says they are gone) nor ruled out, for a day.
    let stuck = untold.clone().or(gone).filter(|_| tries.old && out.is_none());
    if out.is_some() || stuck.is_some() {
        // (The other tries of it share its coins.)
        over = tried.iter().map(|v| v["raw"].clone()).collect();
    }
    if !over.is_empty() {
        edit(node, |l| l.retain(|v| !same(v, p, to, amount) || !over.contains(&v["raw"])));
    }
    if let Some(id) = out {
        return Err(format!("the payment of this amount to this address you tried before did go out ({id}), so nothing was sent. Look at it again before you pay a second time"));
    }
    if let Some(id) = stuck {
        return Err(let_go_text(&id));
    }
    if let Some(id) = untold {
        return Err(format!("the payment of this amount to this address you tried before {} ({id}): its coins are spoken for and no block shows yet by what. Wait for the next blocks; nothing was sent. Look at it again then", crate::receipts::MAYBE_OUT));
    }
    Ok(tries)
}

/// Build beside those earlier tries: with coins the owner picked, only when they share one with each try; else with the
/// tries' coins, and the wallet's others, largest first, only while those don't pay for it (the fee rose since).
pub fn build(tries: &Tries, free: &[Utxo], cc: &CoinControl, make: impl Fn(&CoinControl) -> Result<Tx, String>) -> Result<Tx, String> {
    let beside = "the payment of this amount to this address you tried before can still go through, so this one must spend the same coins (then only one of them can)";
    if !cc.picked.is_empty() {
        return if tries.coins.iter().all(|t| t.iter().any(|o| cc.picked.contains(o))) {
            make(cc)
        } else {
            Err(format!("{beside}: let the wallet pick them. Nothing was sent. Look at it again"))
        };
    }
    let mut picked: Vec<OutPoint> = Vec::new();
    for o in tries.coins.iter().flatten() {
        if !free.iter().any(|c| c.outpoint == *o) {
            // (Another account in use, or a coin kept back now.)
            let at = crate::borrow::unspent_coin(tries.node, tries.p, o).and_then(|(s, _)| arcade_ledger::address::wallet_address_of(&s, tries.p));
            let from = at.map_or("the same address as before".into(), |a| format!("{a}, the address they are at"));
            return Err(if tries.old { tries.let_go() } else { format!("{beside}: send it from {from}. Nothing was sent. Look at it again") });
        }
        if !picked.contains(o) {
            picked.push(*o);
        }
    }
    let mut others: Vec<&Utxo> = free.iter().filter(|c| !picked.contains(&c.outpoint) && !cc.frozen.contains(&c.outpoint)).collect();
    others.sort_by_key(|c| std::cmp::Reverse(c.value));
    let mut others = others.into_iter();
    loop {
        match make(&CoinControl { picked: picked.clone(), frozen: cc.frozen.clone() }) {
            Err(e) if e.contains("not enough") => match others.next() {
                Some(c) => picked.push(c.outpoint),
                None => return Err(e),
            },
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::Hash256;

    const TO: &str = "76a914000000000000000000000000000000000000000088ac";

    fn coin(n: u8, value: u64, own: &[u8]) -> Utxo {
        Utxo { outpoint: OutPoint { txid: Hash256([n; 32]), vout: 0 }, value, script: own.to_vec() }
    }

    /// Notes written side by side are all kept.
    #[test]
    fn payments_noted_side_by_side_are_all_kept() {
        let t = crate::sitesvc::tests::setup();
        let p = crate::chains::find("jkc").unwrap();
        let tx = |n: u8| crate::sitesvc::tests::tx(&[(Hash256([n; 32]), 0)], &[(1_000, vec![0x51])], n as u32);
        std::thread::scope(|s| {
            for n in 0..8u8 {
                let (t, tx) = (&t, &tx);
                s.spawn(move || (0..10u8).for_each(|m| note(&t.node, p, &tx(n * 10 + m), &[0x51], (n * 10 + m) as u64 + 1)));
            }
        });
        assert_eq!(load(&t.node).len(), 80);
    }

    /// A payment nobody said they took, asked again: the second shares the first one's coins whatever the wallet got
    /// since, so a chain takes one of them. Once the first shows up here, nothing more is signed for it.
    #[test]
    fn a_payment_maybe_out_is_not_paid_twice() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        node.app.create_wallet(None).unwrap();
        // (Which chains are borrowed is one list for all tests: one no other test uses.)
        let p = crate::chains::find("jkc").unwrap();
        let (sk, pk) = crate::swaps::wallet_key(node, p).unwrap();
        let own = crate::swaps::p2pkh_of(&pk);
        let to = hex::decode(TO).unwrap();
        crate::borrow::mark_for_test(p.key, true);
        let (a, b) = (coin(1, 500_000_000, &own), coin(2, 900_000_000, &own));
        for c in [&a, &b] {
            crate::borrow::put_coin_for_test(node, p, &c.outpoint, c.value, &own);
        }
        let amount = 300_000_000;
        let make = |free: Vec<Utxo>| {
            let (sk, own, to) = (sk, own.clone(), to.clone());
            move |cc: &CoinControl| arcade_wallet::tx::build_send_controlled(p, &[(to.as_slice(), amount)], &[sk], &free, cc, &own, 1_000_000, 1_000_000, 0)
        };
        assert!(before(node, p, &to, amount).unwrap().is_empty());
        // The first try had only coin `a`; `b` came since and is larger, so a fresh send would take it.
        let first = make(vec![a.clone()])(&CoinControl::default()).unwrap();
        note(node, p, &first, &to, amount);
        let free = vec![a.clone(), b.clone()];
        assert_eq!(make(free.clone())(&CoinControl::default()).unwrap().inputs[0].prevout, b.outpoint);
        let tries = before(node, p, &to, amount).unwrap();
        let again = build(&tries, &free, &CoinControl::default(), make(free.clone())).unwrap();
        assert!(again.inputs.iter().any(|i| i.prevout == a.outpoint), "shares the first one's coin");
        // Another amount, or another address, is another payment.
        assert!(before(node, p, &to, amount + 1).unwrap().is_empty() && before(node, p, &own, amount).unwrap().is_empty());
        // Coins picked by hand that don't share one: refused. From another address: too.
        let by_hand = CoinControl { picked: vec![b.outpoint], ..Default::default() };
        assert!(build(&tries, &free, &by_hand, make(free.clone())).is_err());
        let why = build(&tries, &[b.clone()], &CoinControl::default(), make(vec![b.clone()])).unwrap_err();
        assert!(why.contains(&arcade_ledger::address::wallet_address_of(&own, p).unwrap()), "{why}");
        // It turns up at a lender: said once, nothing sent; asked again after that it is a second payment.
        crate::borrow::keep_waiting(p, &first);
        assert!(before(node, p, &to, amount).err().unwrap().contains("did go out"));
        assert!(before(node, p, &to, amount).unwrap().is_empty());
        crate::borrow::forget_waiting_for_test(p, &first.txid);
        // Taken now: nothing is unsure any more.
        note(node, p, &first, &to, amount);
        assert!(!before(node, p, &to, amount).unwrap().is_empty());
        settled(node, p, &to, amount);
        assert!(before(node, p, &to, amount).unwrap().is_empty());
        // Kept until a block shows its coin spent, not for a day.
        let age = |by: u64| edit(node, |l| l.iter_mut().for_each(|v| v["first"] = json!(arcade_app::now() - by)));
        let spent_by = |t: &Tx| {
            crate::borrow::spend_coin_for_test(node, p, &a.outpoint, &t.txid);
            crate::borrow::keep_waiting(p, t); // (where this arcade reads it from)
        };
        note(node, p, &first, &to, amount);
        age(30 * HOLD);
        let tries = before(node, p, &to, amount).unwrap();
        assert!(build(&tries, &free, &CoinControl::default(), make(free.clone())).unwrap().inputs.iter().any(|i| i.prevout == a.outpoint));
        // A block has it under another txid (its signature written another way): it did go out.
        let mut other = first.raw.clone();
        *other.last_mut().unwrap() ^= 1;
        let other = Tx::parse_with(&other, &p.format).unwrap();
        assert_ne!(other.txid, first.txid);
        spent_by(&other);
        assert!(before(node, p, &to, amount).err().unwrap().contains(&other.txid.to_hex()), "said once");
        assert!(before(node, p, &to, amount).unwrap().is_empty());
        crate::borrow::forget_waiting_for_test(p, &other.txid);
        // Its spender can't be read: held back for a day, then said once.
        note(node, p, &first, &to, amount);
        assert!(before(node, p, &to, amount).err().unwrap().contains("may have gone out"));
        age(HOLD);
        assert!(before(node, p, &to, amount).err().unwrap().contains("can't be settled"));
        assert!(before(node, p, &to, amount).unwrap().is_empty());
        // A spender that pays somebody else: the earlier try can't go through any more.
        let elsewhere = arcade_wallet::tx::build_send_controlled(p, &[(own.as_slice(), 1_000_000)], &[sk], &[a.clone()], &CoinControl::default(), &own, 1_000_000, 1_000_000, 0).unwrap();
        note(node, p, &first, &to, amount);
        spent_by(&elsewhere);
        assert!(before(node, p, &to, amount).unwrap().is_empty());
        crate::borrow::forget_waiting_for_test(p, &elsewhere.txid);
        // A coin every lender calls gone while it looks free here (a stale one) holds the payment back for a day at most.
        crate::borrow::put_coin_for_test(node, p, &a.outpoint, a.value, &own);
        note(node, p, &first, &to, amount);
        answered(node, p, &to, amount, &json!([{"code": "missing_coin"}, {"code": "unreachable"}]));
        assert!(!before(node, p, &to, amount).unwrap().is_empty());
        age(HOLD);
        assert!(before(node, p, &to, amount).err().unwrap().contains("new payment"));
        assert!(before(node, p, &to, amount).unwrap().is_empty());
        // So does one this account can't spend now (another account is in use).
        note(node, p, &first, &to, amount);
        age(HOLD);
        let tries = before(node, p, &to, amount).unwrap();
        assert!(build(&tries, &[b.clone()], &CoinControl::default(), make(vec![b.clone()])).unwrap_err().contains("new payment"));
        assert!(before(node, p, &to, amount).unwrap().is_empty());
        // The whole way: a send nobody took leaves its try behind, and the same one asked again spends its coin.
        crate::borrow::put_state_for_test(node, p.key, &json!({"floor": 1, "tip": 1_000}));
        let to_addr = arcade_ledger::address::wallet_address_of(&to, p).unwrap();
        assert!(crate::borrow::send(node, p.key, &to_addr, amount, None, None, false, true).unwrap_err().contains("no lender took"));
        let tried = load(node);
        assert_eq!(tried.len(), 1, "one try written down");
        crate::borrow::put_coin_for_test(node, p, &coin(3, 0, &own).outpoint, 5_000_000_000, &own);
        let again = before(node, p, &to, amount).unwrap();
        assert!(!again.is_empty());
        let q = crate::borrow::send(node, p.key, &to_addr, amount, None, None, false, false).unwrap();
        assert_ne!(q["fee"], json!(null));
        assert!(again.coins[0].contains(&b.outpoint), "the largest coin then");
        // Lenders disagree about that coin since: the payment asked again still spends it, and says so; another one doesn't.
        let split = json!({"v": b.value, "s": hex::encode(&own), "a": "", "h": 1, "cb": false, "sp": null, "src": "scan", "w": "split"});
        crate::borrow::put_row_for_test(node, p.key, &b.outpoint, &split);
        let quote = |amount: u64| crate::borrow::send(node, p.key, &to_addr, amount, None, None, false, false).unwrap()["caution"]["level"].clone();
        assert_eq!(quote(amount), "red");
        assert_ne!(quote(amount + 1), "red");
        crate::borrow::mark_for_test(p.key, false);
    }
}
