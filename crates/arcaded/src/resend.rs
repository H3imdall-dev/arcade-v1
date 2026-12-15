//! This arcade's own transactions are sent again until a block has them, as a coin node's wallet
//! does: on its home chain into the outbox for its coin peer, on another installed coin chain to a
//! few of that chain's own P2P peers (mempoolshare::to_peers). (2026-12-15: a 1,779-piece Dogecoin
//! inscription stopped at piece 97 for 45 blocks: pieces 97 to 121 were in this pool only, the
//! coin's peers had dropped them, and only the home chain's were ever sent again.) A coin peer may drop one without a word: sent before its parent was in
//! a block (an orphan to that peer), or over a link that broke just then. It would otherwise wait in
//! our pool for good, shown as sent, its coins held behind it. (2026-11-14: the fourth of four
//! inscriptions sent in a row stayed unconfirmed for an hour; the coin's own nodes had never seen it.)
//!
//! Kept in the arcade's META under OWN, so a restart doesn't forget them: txid -> {first, last, chain?}
//! (no chain: the home chain, as rows written before 2026-12-15 are).
//! A transaction leaves the list once a block has it, once our pool no longer holds it (replaced,
//! or its coins spent otherwise), or after GIVE_UP.

use crate::node::Node;
use arcade_chain::{params::ChainParams, Hash256, Tx};
use serde_json::{json, Map, Value};

const OWN: &str = "own_unconfirmed";
/// First sent again this long after it went out, then every EVERY.
const FIRST: u64 = 5 * 60;
const EVERY: u64 = 15 * 60;
const GIVE_UP: u64 = 3 * 86_400;

/// One load-change-save of the rows at a time: send() runs on whichever thread sends (an inscription's
/// pieces from crate::doginals' loop), due() on the home chain's sync loop, and either saving a map read
/// before the other's save would drop a row (a piece never sent again).
static ROWS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn load(node: &Node) -> Map<String, Value> {
    node.app.store.read(|r| r.get(arcade_app::META, OWN.as_bytes())).ok().flatten()
        .and_then(|v| serde_json::from_slice::<Value>(&v).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn save(node: &Node, m: &Map<String, Value>) {
    let v = Value::Object(m.clone()).to_string();
    let _ = node.app.store.write(|w| w.put(arcade_app::META, OWN.as_bytes(), v.as_bytes()));
}

/// Send one of this arcade's own transactions on chain `p`: into the outbox for the coin peer now,
/// and remembered so it goes again until a block has it: on the home chain, and on another coin
/// chain installed here (a borrowed one's lenders are asked again by crate::ownwait instead).
pub fn send(node: &Node, p: &ChainParams, tx: &Tx) {
    node.tx_outbox.lock().unwrap().push(tx.raw.clone());
    let home = p.chain_no == node.params.chain_no;
    if !home && (crate::borrow::is_borrowed(p.key) || crate::chains::find(p.key).is_none()) {
        return;
    }
    if home {
        crate::ownwait::note(node, node.params, tx);
    }
    let now = arcade_app::now();
    let _rows = ROWS.lock().unwrap_or_else(|e| e.into_inner());
    let mut m = load(node);
    // In the order sent, within one second too ("n"): a parent goes again before its child.
    let n = m.values().filter_map(|v| v["n"].as_u64()).max().map_or(0, |n| n + 1);
    m.entry(tx.txid.to_hex()).or_insert_with(|| if home { json!({"first": now, "last": now, "n": n}) } else { json!({"first": now, "last": now, "n": n, "chain": p.key}) });
    save(node, &m);
}

/// The same transaction asked to be sent again (a resubmitted sendrawtransaction): out now.
pub fn again(node: &Node, raw: &[u8]) {
    node.tx_outbox.lock().unwrap().push(raw.to_vec());
}

/// Out again: every remembered transaction that is due, oldest first (a parent before its child),
/// the home chain's into the outbox, another chain's to its own peers. Called by the home chain's
/// sync loop each round. Returns how many went.
pub fn due(node: &Node, now: u64) -> usize {
    due_at_most(node, now, PER_PASS)
}

/// How many remembered transactions go again in one round at most (a few inscriptions' pools, each held to the
/// chain's 25-deep mempool chain).
const PER_PASS: usize = 100;

fn due_at_most(node: &Node, now: u64, most: usize) -> usize {
    let _rows = ROWS.lock().unwrap_or_else(|e| e.into_inner());
    let mut m = load(node);
    if m.is_empty() {
        return 0;
    }
    let mut rows: Vec<(String, u64, u64, Value, u64)> = m.iter()
        .map(|(k, v)| (k.clone(), v["first"].as_u64().unwrap_or(now), v["last"].as_u64().unwrap_or(now), v["chain"].clone(), v["n"].as_u64().unwrap_or(0)))
        .collect();
    // Oldest first, and in the order sent within one second (the rows are kept by txid).
    rows.sort_by_key(|r| (r.1, r.4));
    let (mut sent, mut changed) = (0, false);
    for (id, first, last, chain, n) in rows {
        // The chain it is on: none written, the home chain; one no longer found here (removed), forgotten.
        let p: Option<&'static ChainParams> = match chain.as_str() {
            None => Some(node.params),
            Some(k) => crate::chains::find(k),
        };
        let (Ok(txid), Some(p)) = (Hash256::from_hex(&id), p) else {
            m.remove(&id);
            changed = true;
            continue;
        };
        let home = p.chain_no == node.params.chain_no;
        // The pool first: a row it no longer holds is forgotten without a block lookup. Then the tx index tables
        // only (never the index files), as the mempool's own "in a block yet" checks do: asked every round, for
        // every row, on a Dogecoin-sized chain too.
        let pooled = node.chain.mempool_tx(p.chain_no, &txid).ok().flatten();
        let in_block = pooled.is_some() && node.chain.tx_raw_tables(p, &txid).ok().flatten().is_some();
        if in_block || pooled.is_none() || now.saturating_sub(first) > GIVE_UP || (!home && crate::borrow::is_borrowed(p.key)) {
            m.remove(&id);
            changed = true;
            continue;
        }
        let wait = if last == first { FIRST } else { EVERY };
        // At most `most` a pass, oldest first: the rest are still due next round (seconds later), after their parents.
        if sent < most && now.saturating_sub(last) >= wait {
            let raw = pooled.unwrap();
            if home {
                node.tx_outbox.lock().unwrap().push(raw);
            } else {
                crate::mempoolshare::to_peers(node, p, raw);
            }
            let mut row = json!({"first": first, "last": now, "n": n});
            if !home {
                row["chain"] = json!(p.key);
            }
            m.insert(id.clone(), row);
            changed = true;
            sent += 1;
        }
    }
    if changed {
        save(node, &m);
    }
    if sent > 0 {
        let _ = node.app.event("wallet", &format!("sent {sent} of this arcade's unconfirmed transaction{} again", if sent == 1 { "" } else { "s" }));
    }
    sent
}

/// How many of this arcade's own transactions are waiting for a block (for tests).
#[cfg(test)]
pub fn waiting(node: &Node) -> usize {
    load(node).len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sitesvc::tests::p2pkh;
    use arcade_wallet::tx::{sign_keyhash, TxOutSpec};

    /// A signed spend of the funded test key's P2PKH coin, pooled as a send would.
    fn pooled_spend() -> (crate::sitesvc::tests::T, Tx) {
        let (t, coins) = crate::mempoolshare::tests::funded();
        let key = crate::mempoolshare::tests::key();
        let tx = sign_keyhash(t.p, 1, &coins[1..], &[TxOutSpec { value: 1300, script: p2pkh(4) }], &key, 0).unwrap();
        assert_eq!(t.p.chain_no, t.node.params.chain_no, "the test chain is the home chain");
        (t, tx)
    }

    #[test]
    fn an_own_transaction_goes_again_until_a_block_has_it() {
        let (t, tx) = pooled_spend();
        assert!(crate::mempoolshare::add(&t.node, t.p, &tx));
        send(&t.node, t.p, &tx);
        // The time send() wrote down, not a clock read beside it: on a slow runner the second could turn over in
        // between, and "due at now + FIRST" came out as not yet due (Windows CI, 2026-11-26).
        let now = load(&t.node)[&tx.txid.to_hex()]["first"].as_u64().unwrap();
        assert_eq!(t.node.tx_outbox.lock().unwrap().as_slice(), &[tx.raw.clone()], "sent at once");
        t.node.tx_outbox.lock().unwrap().clear();
        // Not yet due: nothing goes.
        assert_eq!(due(&t.node, now + FIRST - 1), 0);
        // Due: it goes again (the coin peer may have dropped it) and stays remembered, in META,
        // which is what a restart reads back.
        assert_eq!(due(&t.node, now + FIRST), 1);
        assert_eq!(t.node.tx_outbox.lock().unwrap().as_slice(), &[tx.raw.clone()]);
        assert_eq!(waiting(&t.node), 1);
        assert!(load(&t.node).contains_key(&tx.txid.to_hex()));
        // Then every EVERY, not every round.
        t.node.tx_outbox.lock().unwrap().clear();
        assert_eq!(due(&t.node, now + FIRST + EVERY - 1), 0);
        assert_eq!(due(&t.node, now + FIRST + EVERY), 1);
        // A block has it: forgotten, not sent again.
        let tip = t.node.chain.tip(t.p.chain_no).unwrap().unwrap();
        let cb = crate::sitesvc::tests::tx(&[], &[(5000, p2pkh(3))], 9);
        t.node.chain.connect_blocks(t.p, &[crate::sitesvc::tests::block(tip.hash, vec![cb, tx.clone()], 9)]).unwrap();
        t.node.tx_outbox.lock().unwrap().clear();
        assert_eq!(due(&t.node, now + 10 * EVERY), 0);
        assert_eq!(waiting(&t.node), 0);
    }

    /// 2026-12-15: a Dogecoin inscription's pieces dropped by the coin's peers were never sent again: only the home
    /// chain's own transactions were remembered. Another coin chain's are now, by chain; a borrowed or unknown
    /// chain's are not (crate::ownwait asks a borrowed chain's lenders again).
    #[test]
    fn another_chains_own_transaction_is_remembered_with_its_chain() {
        let (t, tx) = pooled_spend();
        let doge = crate::chains::find("doge").unwrap();
        assert_ne!(doge.chain_no, t.node.params.chain_no);
        send(&t.node, doge, &tx);
        let row = load(&t.node)[&tx.txid.to_hex()].clone();
        assert_eq!(row["chain"], "doge", "{row}");
        // Rows written before carry no chain: the home chain's, as before.
        let (t2, tx2) = pooled_spend();
        send(&t2.node, t2.p, &tx2);
        assert!(load(&t2.node)[&tx2.txid.to_hex()].get("chain").is_none());
        // Not in that chain's pool here (no Dogecoin pool in this test): forgotten when due, not sent anywhere.
        t.node.tx_outbox.lock().unwrap().clear();
        let first = row["first"].as_u64().unwrap();
        assert_eq!(due(&t.node, first + FIRST), 0);
        assert_eq!(waiting(&t.node), 0);
        assert!(t.node.tx_outbox.lock().unwrap().is_empty(), "another chain's transaction never goes to the home chain's outbox from here");
    }

    /// Sent within one second: due in the order sent, not by txid (a child before its parent is an orphan to a peer).
    #[test]
    fn rows_sent_in_one_second_go_again_in_the_order_sent() {
        let (t, a) = pooled_spend();
        let (_, coins) = crate::mempoolshare::tests::funded();
        let key = crate::mempoolshare::tests::key();
        let mut m = Map::new();
        // Two rows of one second, the later-sent one with the smaller txid.
        let b = sign_keyhash(t.p, 1, &coins[1..], &[TxOutSpec { value: 1100, script: p2pkh(6) }], &key, 0).unwrap();
        let (first, second) = if a.txid.to_hex() > b.txid.to_hex() { (a, b) } else { (b, a) };
        assert!(crate::mempoolshare::add(&t.node, t.p, &first));
        m.insert(first.txid.to_hex(), json!({"first": 5, "last": 5, "n": 0}));
        m.insert(second.txid.to_hex(), json!({"first": 5, "last": 5, "n": 1}));
        save(&t.node, &m);
        send(&t.node, t.p, &second);
        assert_eq!(load(&t.node)[&second.txid.to_hex()]["n"], 1, "a row already kept keeps its place");
        let (t2, c) = pooled_spend();
        send(&t2.node, t2.p, &c);
        assert_eq!(load(&t2.node)[&c.txid.to_hex()]["n"], 0);
        // The sort due() uses.
        let mut rows: Vec<(String, u64, u64)> = load(&t.node).iter().map(|(k, v)| (k.clone(), v["first"].as_u64().unwrap(), v["n"].as_u64().unwrap())).collect();
        rows.sort_by_key(|r| (r.1, r.2));
        assert_eq!(rows.iter().map(|r| r.0.clone()).collect::<Vec<_>>(), vec![first.txid.to_hex(), second.txid.to_hex()]);
    }

    /// Past the most a pass, a due row waits for the next round, kept and still due.
    #[test]
    fn a_pass_sends_at_most_its_share() {
        let (t, tx) = pooled_spend();
        assert!(crate::mempoolshare::add(&t.node, t.p, &tx));
        send(&t.node, t.p, &tx);
        let first = load(&t.node)[&tx.txid.to_hex()]["first"].as_u64().unwrap();
        t.node.tx_outbox.lock().unwrap().clear();
        assert_eq!(due_at_most(&t.node, first + FIRST, 0), 0);
        assert!(t.node.tx_outbox.lock().unwrap().is_empty());
        assert_eq!(waiting(&t.node), 1, "kept");
        assert_eq!(due(&t.node, first + FIRST), 1, "and due the next round");
    }

    #[test]
    fn a_row_on_a_chain_not_known_here_is_forgotten() {
        let (t, tx) = pooled_spend();
        assert!(crate::mempoolshare::add(&t.node, t.p, &tx));
        let mut m = Map::new();
        m.insert(tx.txid.to_hex(), json!({"first": 1, "last": 1, "chain": "nochain"}));
        save(&t.node, &m);
        assert_eq!(due(&t.node, 1 + FIRST), 0);
        assert_eq!(waiting(&t.node), 0);
    }

    /// A transaction already in this pool, asked to go out again (crate::doginals' heal of a stalled inscription):
    /// sent again, not refused. Before 2026-12-15 relay_tx answered "refused" and the heal never reached a peer.
    #[test]
    fn relaying_a_pooled_transaction_again_sends_it_again() {
        let (t, tx) = pooled_spend();
        assert_eq!(crate::msgsvc::relay_tx(&t.node, t.p, &tx), Ok(0));
        t.node.tx_outbox.lock().unwrap().clear();
        assert_eq!(crate::msgsvc::relay_tx(&t.node, t.p, &tx), Ok(0), "already pooled: out again, not refused");
        assert_eq!(t.node.tx_outbox.lock().unwrap().as_slice(), &[tx.raw.clone()]);
        // Another transaction spending the same coin is still refused.
        let (_, coins) = crate::mempoolshare::tests::funded();
        let other = sign_keyhash(t.p, 1, &coins[1..], &[TxOutSpec { value: 1200, script: p2pkh(5) }], &crate::mempoolshare::tests::key(), 0).unwrap();
        assert_ne!(other.txid, tx.txid);
        assert!(crate::msgsvc::relay_tx(&t.node, t.p, &other).is_err());
    }

    #[test]
    fn a_transaction_our_pool_no_longer_holds_is_forgotten() {
        let (t, tx) = pooled_spend();
        // Never pooled (or dropped from the pool since): nothing to send again.
        send(&t.node, t.p, &tx);
        t.node.tx_outbox.lock().unwrap().clear();
        assert_eq!(due(&t.node, arcade_app::now() + FIRST), 0);
        assert_eq!(waiting(&t.node), 0);
        assert!(t.node.tx_outbox.lock().unwrap().is_empty());
    }
}
