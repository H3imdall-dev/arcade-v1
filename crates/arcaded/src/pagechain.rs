//! The chain an app page's reads are on (an app inscribed on a chain other than the home chain).
//!
//! An app frame's address names its chain (`/app/<chain>/<txid>`), and its requests carry that
//! address as their Referer. The HTTP server answers a page's reads on that chain: it sets the
//! chain here for the request's own thread while it runs the read, and the read routes ask
//! `params` instead of the home chain. Writes (the wallet's sends) stay on the home chain.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use std::cell::Cell;

thread_local! {
    static CHAIN: Cell<Option<&'static ChainParams>> = const { Cell::new(None) };
}

/// The chain a page read is on: the one set for this request, else the home chain.
pub fn params(node: &Node) -> &'static ChainParams {
    CHAIN.with(|c| c.get()).unwrap_or(node.params)
}

/// The chain set for this request, when it is a page's.
pub fn set() -> Option<&'static ChainParams> {
    CHAIN.with(|c| c.get())
}

/// Run `f` with page reads on chain `p`.
pub fn with<R>(p: &'static ChainParams, f: impl FnOnce() -> R) -> R {
    let before = CHAIN.with(|c| c.replace(Some(p)));
    let r = f();
    CHAIN.with(|c| c.set(before));
    r
}

/// The chain an app frame's address names (a Referer like http://127.0.0.1:8420/app/pep/<txid>).
pub fn of_referer(referer: &str) -> Option<&'static ChainParams> {
    let path = referer.split('?').next()?;
    let at = path.find("/app/")?;
    let mut parts = path[at + 5..].split('/');
    let (chain, txid) = (parts.next()?, parts.next()?);
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // The ARCADE chain too: apps are inscribed there as on any coin.
    crate::chains::find(chain)
}

/// Whether this arcade keeps chain `p`'s arcade ledger itself (else its reads come from the mesh).
pub fn keeps_ledger(node: &Node, p: &ChainParams) -> bool {
    // (An installed ARCADE chain borrowed meanwhile, still catching up: from the mesh, as any borrowed chain.)
    // The home chain is kept here only once installed: a home chain still borrowed (a fresh Kiko on Pepecoin testnet) has
    // an empty ledger here, so its apps come from the mesh like any borrowed chain's (ASHVALE 404'd, 2026-12-01).
    if (p.chain_no == node.params.chain_no && !crate::borrow::is_borrowed(p.key)) || crate::arcsvc::own(p) {
        return true;
    }
    node.extra.lock().unwrap().get(p.key).is_some_and(|r| r.indexes.iter().any(|i| i == "ledger")) && !crate::borrow::is_borrowed(p.key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frames_address_names_its_chain() {
        let t = "a".repeat(64);
        assert_eq!(of_referer(&format!("http://127.0.0.1:8420/app/pep/{t}")).map(|p| p.key), Some("pep"));
        assert_eq!(of_referer(&format!("http://127.0.0.1:8420/app/peptest/{t}?x=1")).map(|p| p.key), Some("peptest"));
        assert!(of_referer("http://127.0.0.1:8420/app/pep/short").is_none());
        assert!(of_referer(&format!("http://127.0.0.1:8420/app/nosuchchain/{t}")).is_none());
        assert!(of_referer("http://127.0.0.1:8420/index.html").is_none());
    }

    /// A card is its creator's only when the creator signed it: a transaction that spends the creator's coin on paper
    /// says nothing.
    #[test]
    fn a_card_is_its_creators_only_when_signed() {
        use crate::sitesvc::tests::{block, setup, tx};
        use arcade_wallet::tx::{sign_keyhash, TxOutSpec};
        let t = setup();
        let key = arcade_wallet::SecretKey::from_slice(&[7; 32]).unwrap();
        let hash = arcade_ledger::address::hash160(&key.public_key(secp256k1::SECP256K1).serialize());
        let mine = [&[0x76, 0xa9, 0x14][..], &hash, &[0x88, 0xac]].concat();
        let creator = arcade_ledger::address::address_of(&mine, t.p).unwrap();
        let json = r#"{"app":{"name":"Frog Pond","transfer_to":"M"}}"#;
        // An inscription's first piece: 4 bytes, 16 more, the piece's length, then the manifest head and the JSON.
        let mut body = 1u32.to_be_bytes().to_vec();
        body.extend_from_slice(&[0; 32]);
        body.extend_from_slice(&[1, b't']);
        body.extend_from_slice(&(json.len() as u16).to_be_bytes());
        body.extend_from_slice(json.as_bytes());
        let mut data = arcade_ledger::extract::MARKER.to_vec();
        data.extend_from_slice(&[0; 20]);
        data.extend_from_slice(&(body.len() as u16).to_be_bytes());
        data.extend_from_slice(&body);
        let mut opret = vec![0x6a, 0x4c, data.len() as u8];
        opret.extend_from_slice(&data);
        let fund = tx(&[], &[(5000, mine.clone()), (5000, mine.clone())], 3);
        let coin = Utxo { outpoint: arcade_chain::OutPoint { txid: fund.txid, vout: 0 }, value: 5000, script: mine.clone() };
        let real = sign_keyhash(t.p, 1, &[coin], &[TxOutSpec { value: 0, script: opret.clone() }, TxOutSpec { value: 4000, script: mine.clone() }], &key, 0).unwrap();
        let forged = tx(&[(fund.txid, 1)], &[(0, opret), (4000, mine)], 0);
        let b3 = block(t.node.chain.tip(t.p.chain_no).unwrap().unwrap().hash, vec![fund], 4);
        let b4 = block(b3.hash(), vec![tx(&[], &[(1, vec![0x51])], 4), real.clone(), forged.clone()], 5);
        t.node.chain.connect_blocks(t.p, &[b3, b4]).unwrap();
        assert_eq!(card_matches(&t.node, t.p, &real.txid.to_hex(), &creator, json), Ok(true));
        assert_eq!(card_matches(&t.node, t.p, &real.txid.to_hex(), "someone else", json), Ok(false));
        assert_eq!(card_matches(&t.node, t.p, &forged.txid.to_hex(), &creator, json), Ok(false));
    }

    #[test]
    fn a_number_is_only_what_no_arcade_disputes() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let v = |n: u64, t: &str, who: &str| (json!({"number": n, "txid": t}), who.to_string());
        assert_eq!(agreed_number(&[v(5, &a, "n1"), v(5, &a, "n2")], 5).unwrap(), (a.clone(), false));
        // One arcade's word is taken, for a while.
        assert_eq!(agreed_number(&[v(5, &a, "n1")], 5).unwrap(), (a.clone(), true));
        assert!(agreed_number(&[v(5, &a, "n1"), v(5, &b, "n2")], 5).unwrap_err().contains("disagree"));
        // Another inscription than the one asked for, or no txid at all, is no answer.
        assert!(agreed_number(&[v(9, &b, "n1"), v(5, "zz", "n2")], 5).is_err());
    }
}

// ---------------- an inscription's bytes on a chain ----------------

use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};
use std::sync::Mutex;

/// What an app page loads, by (chain, txid): kept in memory, since inscriptions do not change (up to 64 MB, the oldest
/// let go first). Never by number: which inscription a number is, is other arcades' word (`numbered`).
static KEPT: Mutex<Vec<(String, String, std::sync::Arc<(String, String, Vec<u8>)>)>> = Mutex::new(Vec::new());
const KEPT_MOST: usize = 64 << 20;

/// A page kept as if an arcade on the mesh had sent it (for tests of how it is served).
#[cfg(test)]
pub(crate) fn keep_for_test(p: &ChainParams, id: &str, content_type: &str, bytes: &[u8]) {
    KEPT.lock().unwrap().push((p.key.to_string(), id.to_string(), std::sync::Arc::new((content_type.to_string(), String::new(), bytes.to_vec()))));
}

/// Which inscription a number is on a chain whose ledger isn't kept here: (chain, number) -> (txid, when one arcade alone
/// said so).
type Numbers = std::collections::HashMap<(String, u64), (String, Option<std::time::Instant>)>;
static NUMBERS: Mutex<Option<Numbers>> = Mutex::new(None);
/// How long one arcade's word for a number stands before it is asked again.
const ONE_WORD_S: u64 = 600;

/// The txid of inscription number `n` of chain `p`, as arcades that keep its ledger say: up to three independent ones
/// are asked, and none may say another. A number can't be checked against the chain here, and what is loaded by it runs
/// in the app's page, so it must not be whichever inscription the arcade that answers likes.
fn numbered(node: &Node, p: &'static ChainParams, n: u64) -> Result<String, String> {
    let key = (p.key.to_string(), n);
    if let Some((t, one)) = NUMBERS.lock().unwrap().as_ref().and_then(|m| m.get(&key)) {
        if one.is_none_or(|at| at.elapsed().as_secs() < ONE_WORD_S) {
            return Ok(t.clone());
        }
    }
    let q = json!({"chain": p.key, "id": n.to_string()});
    let mut answers = crate::vouch::ask_each(node, p, "ledger", "explorer.ledger_inscription", &q, 3, 8_000);
    if answers.is_empty() {
        let v = crate::explorer::handle(node, "explorer.ledger_inscription", &q)?;
        let who = v["_mesh"]["node"].as_str().unwrap_or("").to_string();
        answers.push((v, who));
    }
    let (txid, one) = agreed_number(&answers, n)?;
    let mut g = NUMBERS.lock().unwrap();
    let m = g.get_or_insert_with(Default::default);
    if m.len() > 20_000 {
        m.clear();
    }
    m.insert(key, (txid.clone(), one.then(std::time::Instant::now)));
    Ok(txid)
}

/// The txid the arcades' answers for number `n` name, and whether only one of them did. An error when two differ.
fn agreed_number(answers: &[(Value, String)], n: u64) -> Result<(String, bool), String> {
    let said: Vec<(Option<String>, String)> = answers
        .iter()
        .map(|(v, who)| {
            let t = v["txid"].as_str().unwrap_or("").to_lowercase();
            ((v["number"].as_u64() == Some(n) && t.len() == 64 && t.bytes().all(|c| c.is_ascii_hexdigit())).then_some(t), who.clone())
        })
        .collect();
    let groups = crate::vouch::tally(&said);
    match groups.as_slice() {
        [] => Err(format!("no arcade on the mesh knows inscription {n}")),
        [(t, who)] => Ok((t.clone(), who.len() < 2)),
        _ => Err(format!("arcades on the mesh disagree on which inscription number {n} is")),
    }
}

/// An arcade inscription's (content type, sha256, bytes) on chain `p`: from this arcade's ledger
/// when it keeps it, else from an arcade on the mesh that does (checked against its sha256).
pub fn content(node: &Node, p: &'static ChainParams, id: &str) -> Result<std::sync::Arc<(String, String, Vec<u8>)>, String> {
    let id = id.trim().trim_start_matches('#').to_lowercase();
    if keeps_ledger(node, p) {
        let c = arcade_ledger::content::content(&node.chain, p, &id)?;
        return Ok(std::sync::Arc::new((c.content_type, c.sha256, c.bytes)));
    }
    // By its txid from here on.
    let id = match id.parse::<u64>() {
        Ok(n) if id.len() < 20 => numbered(node, p, n)?,
        _ if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) => id,
        _ => return Err("not an inscription's txid or number".into()),
    };
    if let Some(hit) = KEPT.lock().unwrap().iter().find(|(k, i, _)| k == p.key && *i == id).map(|x| x.2.clone()) {
        return Ok(hit);
    }
    let got = crate::explorer::handle(node, "explorer.ledger_bytes", &json!({"chain": p.key, "id": id}))?;
    let bytes = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode(got["b64"].as_str().unwrap_or("")).map_err(|_| "the arcade that keeps it sent no bytes")?
    };
    let sha = got["sha256"].as_str().unwrap_or("").to_string();
    {
        use sha2::{Digest, Sha256};
        if hex::encode(Sha256::digest(&bytes)) != sha {
            return Err("the bytes another arcade sent do not match their hash".into());
        }
    }
    // The hash above is the sending arcade's own word. The inscription's first transaction (its id: a txid can't be
    // forged) holds the real hash, length and type: the bytes must be those, or another arcade could serve its own
    // page under an app's id.
    let itx = got["txid"].as_str().unwrap_or("").to_lowercase();
    if itx != id {
        return Err("the arcade that keeps it answered with another inscription".into());
    }
    let (total, digest, ctype) = first_chunk(node, p, &itx)?;
    if bytes.len() as u64 != total || hex::encode(digest) != sha {
        return Err("the bytes another arcade sent are not this inscription's".into());
    }
    let item = std::sync::Arc::new((ctype, sha, bytes));
    let mut k = KEPT.lock().unwrap();
    k.push((p.key.to_string(), id, item.clone()));
    while k.iter().map(|x| x.2 .2.len()).sum::<usize>() > KEPT_MOST && k.len() > 1 {
        k.remove(0);
    }
    Ok(item)
}

/// A transaction by txid: this arcade's copy, else a lender's (borrow::raw_tx checks it has that txid).
pub(crate) fn tx_by_id(node: &Node, p: &'static ChainParams, txid: &arcade_chain::Hash256) -> Result<arcade_chain::Tx, String> {
    if let Ok(Some((raw, _))) = node.chain.tx_raw(p, txid) {
        let t = arcade_chain::Tx::parse_with(&raw, &p.format).map_err(|e| e.to_string())?;
        if t.txid == *txid {
            return Ok(t);
        }
    }
    crate::borrow::raw_tx(node, p, txid)
}

/// What an inscription's first transaction says of it (the head of its manifest, engine::manifest):
/// (content length, SHA-256, content type). Read from transactions checked against their txids.
pub fn first_chunk(node: &Node, p: &'static ChainParams, itx: &str) -> Result<(u64, [u8; 32], String), String> {
    arcade_ledger::content::first_piece_head(&first_tx(node, p, itx)?.0.payload)
}

/// An inscription's first transaction read as the arcade ledger reads it (its sender and payload), with the transaction
/// and the coins it spends, all from transactions checked against their txids.
fn first_tx(node: &Node, p: &'static ChainParams, itx: &str) -> Result<(arcade_ledger::extract::ArcadeTx, arcade_chain::Tx, Vec<Utxo>), String> {
    let h = arcade_chain::Hash256::from_hex(itx).map_err(|_| "no inscription txid to check the bytes against".to_string())?;
    let tx = tx_by_id(node, p, &h)?;
    let mut prev = Vec::new();
    for i in &tx.inputs {
        let pt = tx_by_id(node, p, &i.prevout.txid)?;
        let o = pt.outputs.get(i.prevout.vout as usize).ok_or("bad prevout")?;
        prev.push(arcade_ledger::extract::Prevout { value: o.value, script: o.script_pubkey.clone() });
    }
    match arcade_ledger::extract::extract(&tx, &prev, p) {
        Some(Ok(a)) => {
            let spent = tx.inputs.iter().zip(prev).map(|(i, o)| Utxo { outpoint: i.prevout, value: o.value, script: o.script }).collect();
            Ok((a, tx, spent))
        }
        _ => Err("the inscription's transaction is not a readable arcade transaction".into()),
    }
}

/// Whether an app card another arcade sends is what the chain says of its inscription: the card's
/// first transaction was sent by `creator` (the ledger's creator: every piece of an inscription comes
/// from one sender), whose signatures are on it (its txid alone shows only that it was written, and anyone can write one
/// that names another's coin), and its manifest JSON is `json` (as far as the first piece holds it). Err when
/// the transactions can't be read here (no lender answers, or the chain isn't borrowed or kept) or its coins are of a
/// kind whose signatures aren't checked here; a transaction that is read but isn't an inscription's first piece is not
/// the card's (false).
pub fn card_matches(node: &Node, p: &'static ChainParams, itx: &str, creator: &str, json: &str) -> Result<bool, String> {
    let h = arcade_chain::Hash256::from_hex(itx).map_err(|_| "not a txid".to_string())?;
    // Read first, so a transaction that can't be had is "not checked", never "not the card's".
    tx_by_id(node, p, &h)?;
    Ok(match first_tx(node, p, itx) {
        Ok((a, tx, spent)) => {
            a.sender == creator
                && arcade_ledger::content::first_piece_json_matches(&a.payload, json).unwrap_or(false)
                && match arcade_wallet::verify::each(p, &tx, &spent) {
                    Ok(None) => true,
                    Ok(Some((i, e))) => return Err(format!("input {i}: {e}")),
                    Err(_) => false,
                }
        }
        Err(e) if e.contains("not a readable arcade transaction") => false,
        Err(e) => return Err(e),
    })
}

/// A page read (GET /r/...) on chain `p`: this arcade's own when it keeps the chain's ledger,
/// else answered by an arcade on the mesh that does. (status, JSON text).
pub fn page_read(node: &Node, p: &'static ChainParams, path: &str, query: &serde_json::Map<String, Value>) -> (u16, String) {
    if keeps_ledger(node, p) {
        return with(p, || crate::walletsvc::route(node, path, query));
    }
    match crate::explorer::handle(node, "explorer.page", &json!({"chain": p.key, "path": path, "query": query})) {
        Ok(v) => (v["status"].as_u64().unwrap_or(200) as u16, v["body"].as_str().unwrap_or("null").to_string()),
        Err(e) => (503, json!({"error": format!("this app is on {}, which this arcade borrows: {e}", p.name)}).to_string()),
    }
}
