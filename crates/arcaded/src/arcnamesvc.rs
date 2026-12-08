//! .arcade names from this wallet (ARCADE testnet only while they are tried; the rules are arcade_ledger::arcnames,
//! docs/ARCADENAMES.md). Each call answers {txid, fee, id, ...} once sent; without `send`, what it would do.
//!
//!   arcade.inscribe     {content_type, text | hex, send?}   an inline item (at most 1,000 bytes) on a new coin of this wallet
//!   arcade.name_claim   {name, send?}                       {"p":"dns","op":"reg","name"}: refused when the name is taken
//!   arcade.site_publish {name, pages, chains?, collections?, launch?, send?}  a {"p":"mesh"} record: refused unless this wallet holds the name
//!   arcade.name_send    {name, to, send?}                   the name's coin, and whatever rides on it, to an ARCADE address
//!   arcade.names        {address?}                          the names this wallet's address (or `address`) holds
//!   arcade.item         {id}                                one item: content type, kind, holder, height
//!   arcade.launch       {manifest, items, supply, price, pay?, per?, start?, end?, slots?, send?}
//!                                                           open minting of a matrix collection this wallet made;
//!                                                           `slots: true`: one pre-signed slot coin per item, so a late mint
//!                                                           is a double spend that never pays (arcade_wallet::slots)
//!   arcade.mint         {launch, send?}                     mint one item: pays the price to the launch's `pay`; which item
//!                                                           is the block's pick from those left (arcade_ledger::launchpad)
//!   arcade.launch_info  {launch | manifest, from?, chain?}  a launch's terms, how many are minted, and who holds them;
//!                                                           `chain` peptest/dgbtest/ltctest/dogetest reads ord inscriptions
//!                                                           (arcade_ledger::ordlaunch)
//!   arcade.item_send    {id, to, send?}                     send one item this wallet holds (a mint), alone on its DUST coin
//!
//! A new item sits on a coin of DUST at this wallet's ARCADE address (output 0). No send that gathers coins on its
//! own spends such a coin (crate::ordsafe::item_verdicts, behind every coin list: wallet.send, blob publishes, swaps,
//! coin control, crate::claims::arc_coins; crate::arcsvc::waiting_outputs for waiting ones); only arcade.name_send
//! does (and arcade.item_send, the same way for one item), and it moves exactly the name: its coin as input 0, that
//! coin's value to output 0, and it refuses a coin worth more than DUST or carrying anything besides the name's claim
//! (review of PR 98, 2026-12-06).
//!
//! The commands that sign (all but names, item, launch_info, mint_of) take `client_ref` (crate::receipts): a retry with the same one answers with the first
//! send instead of signing again.
use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_ledger::arcnames;
use arcade_ledger::inscnames as ins;
use arcade_wallet::tx::{TxOutSpec, Utxo};
use serde_json::{json, Value};

fn chain() -> Result<&'static ChainParams, String> {
    crate::namesites::arc_names_chain().ok_or_else(|| {
        if crate::arcsvc::defined().is_some_and(|p| arcade_ledger::arcnames::runs_on(p) && !arcade_ledger::arcnames::shown(p)) {
            return ".arcade names are off while they move onto Arcade inscriptions (one kind of inscription per chain); nothing is written in the old item format".to_string();
        }
        ".arcade names are on ARCADE testnet only for now, and need the ARCADE chain installed here (not borrowed)".to_string()
    })
}

/// The chain the read-only commands answer from: this arcade's own copy of ARCADE testnet, its names read over Arcade
/// inscriptions.
fn read_chain() -> Result<&'static ChainParams, String> {
    crate::namesites::insc_names_chain().ok_or_else(|| ".arcade names are on ARCADE testnet only for now, and need the ARCADE chain installed here (not borrowed)".to_string())
}

/// An answer about something in the retired item format (.arcade items of before 2026-12-07: one kind of inscription
/// per chain now): still read, marked so, never written or counted anew.
fn retired(mut v: Value) -> Value {
    v["retired"] = json!(true);
    v["note"] = json!("this is in the retired .arcade item format: names, sites, launches and mints are read from Arcade inscriptions now, and nothing new is written or minted in the old format");
    v
}

struct Me {
    p: &'static ChainParams,
    sk: arcade_wallet::SecretKey,
    pk: arcade_wallet::secp256k1::PublicKey,
    script: Vec<u8>,
    address: String,
}

fn me(node: &Node) -> Result<Me, String> {
    let p = chain()?;
    if crate::arcsvc::borrowed(p) {
        return Err("the ARCADE chain is catching up here (a borrowed copy answers meanwhile): try again in a minute".into());
    }
    let (address, _, sk) = crate::arcledger::sender(node, p)?;
    let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk);
    let script = arcade_wallet::keys::p2pkh_script_for(&pk);
    Ok(Me { p, sk, pk, script, address })
}

const FEE_PER_KB: u64 = 2 * arcade_arc::params::MIN_FEE_PER_KB;

/// The fee `tx`'s size costs at this wallet's rate (what a review shows before sending).
pub(crate) fn fee_of(tx: &arcade_chain::Tx) -> u64 {
    arcade_wallet::tx::fee_for_size(crate::namesites::arc_names_chain().unwrap_or(&arcade_chain::params::PEPECOIN_TEST), tx.raw.len() as u64, FEE_PER_KB)
}

/// Send (or only quote) `tx`.
pub(crate) fn finish(node: &Node, tx: arcade_chain::Tx, send: bool, mut out: Value) -> Result<Value, String> {
    out["txid"] = json!(tx.txid.to_hex());
    out["size"] = json!(tx.raw.len());
    out["sent"] = json!(false);
    // Before sending: the fee its size costs at this wallet's rate (what the Review shows).
    out["fee"] = json!(fee_of(&tx));
    if send {
        let (txid, fee) = crate::ownwait::send_arc(node, &tx)?;
        out["txid"] = json!(txid.to_hex());
        out["fee"] = json!(fee);
        out["sent"] = json!(true);
    }
    if out["id_at"].is_u64() {
        out["id"] = json!(format!("{}i{}", out["txid"].as_str().unwrap_or(""), out["id_at"]));
        out.as_object_mut().map(|o| o.remove("id_at"));
    }
    Ok(out)
}

/// An inline item's transaction: [DUST to this wallet (the item coin), OP_RETURN item, change].
fn inscribe_tx(node: &Node, m: &Me, ct: &str, body: &[u8]) -> Result<arcade_chain::Tx, String> {
    inscribe_paying(node, m, ct, body, None)
}

/// The same, also paying `pay` (value, script) as the second output: a mint's price.
fn inscribe_paying(node: &Node, m: &Me, ct: &str, body: &[u8], pay: Option<(u64, Vec<u8>)>) -> Result<arcade_chain::Tx, String> {
    let push = arcnames::payload(ct, body).ok_or_else(|| format!("an inline item is at most {} bytes and needs a content type", arcnames::BODY_MAX))?;
    let mut outs = vec![TxOutSpec { value: arcade_arc::params::DUST, script: m.script.clone() }];
    if let Some((value, script)) = pay.filter(|(v, _)| *v > 0) {
        outs.push(TxOutSpec { value: value.max(arcade_arc::params::DUST), script });
    }
    outs.push(TxOutSpec { value: 0, script: arcade_wallet::tx::op_return(&push) });
    let lots = crate::arcledger::coin_lots(node, m.p, &m.script);
    crate::arcledger::build_with(&lots, |coins| {
        let (chosen, outs) = arcade_wallet::tx::plan_spend(m.p, outs.clone(), &m.pk, coins, FEE_PER_KB, arcade_arc::params::DUST)?;
        Ok(arcade_wallet::tx::sign_p2pkh(m.p, &chosen, &outs, &m.sk, arcade_app::now() as u32))
    })
    .map_err(|e| format!("could not build the transaction: {e}"))
}

fn inscribe(node: &Node, ct: &str, body: &[u8], send: bool, mut out: Value) -> Result<Value, String> {
    let m = me(node)?;
    let tx = inscribe_tx(node, &m, ct, body)?;
    out["id_at"] = json!(0);
    out["holder"] = json!(m.address);
    finish(node, tx, send, out)
}

fn valid_name(raw: &str) -> Result<String, String> {
    arcnames::claim_name("text/plain", raw.trim().as_bytes())
        .ok_or_else(|| format!("{raw:?} isn't a .arcade name: one label of letters, digits or dashes, then .arcade (frog.arcade)"))
}

/// The address holding a name's winning claim, and the coin it sits on.
fn holding(node: &Node, p: &ChainParams, name: &str) -> Option<(String, Option<String>, Option<String>)> {
    let claim = arcnames::claim_of(&node.chain, p.chain_no, name)?;
    let v = arcnames::item(&node.chain, p.chain_no, &claim)?;
    Some((claim, v["owner"].as_str().map(String::from), v["at"].as_str().map(String::from)))
}

/// Names claimed by transactions still waiting (this arcade's pool): refused as taken, as the chain will.
fn waiting_claim(name: &str) -> bool {
    crate::arcsvc::pool_txs().iter().any(|tx| {
        tx.outputs.iter().filter_map(|o| arcnames::inline(&o.script_pubkey)).any(|(ct, b)| arcnames::claim_name(&ct, &b).as_deref() == Some(name))
    })
}

/// Whether a name's coin may be sent as it is: everything on the coin goes to the new holder, so it must hold the
/// name and nothing else. `riding`: the items on the coin; `claim`: the name's.
fn name_coin_ok(name: &str, claim: &str, value: u64, riding: &[String]) -> Result<(), String> {
    let dust = arcade_arc::params::DUST;
    if value > dust {
        return Err(format!("the coin {name} sits on holds {value}, more than the {dust} a name's coin holds, and a name send gives the whole coin to the new holder: not sent. Nothing is lost; this wallet can't split such a coin yet"));
    }
    if !riding.iter().any(|id| id == claim) {
        return Err(format!("this arcade's names index doesn't show {name}'s claim on that coin yet: try again once the chain has caught up"));
    }
    let others: Vec<&str> = riding.iter().filter(|id| *id != claim).map(String::as_str).collect();
    if !others.is_empty() {
        return Err(format!("the coin {name} sits on also carries {} other item{} ({}), and a name send would send {} too: not sent", others.len(), if others.len() == 1 { "" } else { "s" },
            others.iter().take(3).copied().collect::<Vec<_>>().join(", "), if others.len() == 1 { "it" } else { "them" }));
    }
    Ok(())
}

/// A name send's transaction: the name's coin is input 0 and its whole value goes to output 0 (`to`), so the items on
/// it land there (arcade_ledger::arcnames: a spent coin's items go to the first output that isn't an OP_RETURN); the
/// `coins` chosen pay the fee, their change back to this wallet.
fn name_send_tx(p: &ChainParams, item_coin: &Utxo, to: &[u8], coins: &[Utxo], pk: &arcade_wallet::secp256k1::PublicKey, sk: &arcade_wallet::SecretKey, now: u32) -> Result<arcade_chain::Tx, arcade_wallet::tx::BuildError> {
    // Planned with the other coins alone, for an output of what the name coin's own input adds to the fee; then the
    // name's coin goes in first and that output becomes the new holder's, worth the coin.
    let extra = arcade_wallet::tx::fee_for_size(p, 150, FEE_PER_KB);
    let need = vec![TxOutSpec { value: extra, script: to.to_vec() }];
    let (mut chosen, mut planned) = arcade_wallet::tx::plan_spend(p, need, pk, coins, FEE_PER_KB, arcade_arc::params::DUST)?;
    planned[0].value = item_coin.value;
    chosen.insert(0, item_coin.clone());
    Ok(arcade_wallet::tx::sign_p2pkh(p, &chosen, &planned, sk, now))
}

/// The same for any item (a mint, say): its coin may be sent when it holds no more than DUST and carries that item
/// alone, so a send moves exactly it.
fn item_coin_ok(id: &str, value: u64, riding: &[String]) -> Result<(), String> {
    let dust = arcade_arc::params::DUST;
    if value > dust {
        return Err(format!("the coin {id} sits on holds {value}, more than the {dust} an item's coin holds, and an item send gives the whole coin to the new holder: not sent. Nothing is lost"));
    }
    if !riding.iter().any(|x| x == id) {
        return Err(format!("this arcade's names index doesn't show {id} on that coin yet: try again once the chain has caught up"));
    }
    let others: Vec<&str> = riding.iter().filter(|x| *x != id).map(String::as_str).collect();
    if !others.is_empty() {
        return Err(format!("the coin {id} sits on also carries {} other item{} ({}): not sent", others.len(), if others.len() == 1 { "" } else { "s" },
            others.iter().take(3).copied().collect::<Vec<_>>().join(", ")));
    }
    Ok(())
}

/// Mints of a launch in transactions still waiting (this arcade's pool): more than are left means some will pay and
/// get nothing (unless the launch has slots: then the losers are double spends and never pay).
/// Only those that pay the launch `t`'s price to its payee outside the item coin, as a block would count them: a mint
/// that pays nothing costs only a fee and would otherwise make the launch look sold out (security review 12-07).
pub(crate) fn waiting_mints(lid: &str, t: &Value) -> u64 {
    let (price, pay) = (t["price"].as_u64().unwrap_or(0), t["pay"].as_str().unwrap_or(""));
    let Some(p) = crate::namesites::arc_names_chain() else { return 0 };
    crate::arcsvc::pool_txs().iter().filter(|tx| tx.outputs.iter().filter_map(|o| arcnames::inline(&o.script_pubkey))
        .any(|(_, b)| serde_json::from_slice::<Value>(&b).ok().as_ref().and_then(arcade_ledger::launchpad::mint_of_body).as_deref() == Some(lid))
        && {
            let skip = tx.outputs.iter().position(|o| o.script_pubkey.first() != Some(&0x6a));
            let outs = tx.outputs.iter().enumerate().map(|(k, o)| (k, arcade_ledger::address::address_of(&o.script_pubkey, p), o.value));
            arcade_ledger::launchpad::paid(outs, skip, pay) >= price
        }).count() as u64
}

/// This launch's mints waiting in the pool whose item coin (output 0) goes to `script`.
pub(crate) fn waiting_mints_to(lid: &str, script: &[u8]) -> u64 {
    crate::arcsvc::pool_txs().iter().filter(|tx| tx.outputs.first().is_some_and(|o| o.script_pubkey == script) && tx.outputs.iter().filter_map(|o| arcnames::inline(&o.script_pubkey))
        .any(|(_, b)| serde_json::from_slice::<Value>(&b).ok().as_ref().and_then(arcade_ledger::launchpad::mint_of_body).as_deref() == Some(lid))).count() as u64
}

/// Whether a launch's slot signatures document is for its terms `t`: the same slots transaction and payee, and an
/// `out` (what output 1 pays, which each signature covers) of exactly the price plus the slot coin's own value. More
/// would have a minter pay the payee more than the launch says (review of PR 108, 2026-12-07: `<` let a larger `out`
/// through).
fn slot_doc_holds(doc: &Value, t: &Value, slots: &str) -> bool {
    let (Some(value), Some(out), Some(price)) = (doc["value"].as_u64(), doc["out"].as_u64(), t["price"].as_u64()) else { return false };
    doc["tx"].as_str() == Some(slots) && price.checked_add(value) == Some(out) && doc["pay"] == t["pay"]
}

/// A mint of a launch with slots (arcade_wallet::slots): a slot no block or waiting transaction has spent, its
/// signature from the launch's `sigs` checked, completed with this wallet's coins. The mint and the slot's number.
fn slot_mint(node: &Node, m: &Me, t: &Value, slots: &str, pay_script: &[u8], body: &[u8]) -> Result<(arcade_chain::Tx, u32), String> {
    let sigs_id = t["sigs"].as_str().ok_or("this launch's slot signatures aren't named")?;
    let (_, raw, _) = crate::namesites::content(node, sigs_id, false).ok_or("this launch's slot signatures can't be read here yet")?;
    let doc: Value = serde_json::from_slice(&raw).map_err(|_| "this launch's slot signatures don't read")?;
    let (value, out) = (doc["value"].as_u64().unwrap_or(0), doc["out"].as_u64().unwrap_or(0));
    if !slot_doc_holds(&doc, t, slots) {
        return Err("this launch's slot signatures don't match its terms".into());
    }
    let pk = hex::decode(doc["pk"].as_str().unwrap_or("")).unwrap_or_default();
    let txid = arcade_chain::Hash256::from_hex(slots).map_err(|_| "bad slots txid")?;
    let sigs = doc["sigs"].as_array().cloned().unwrap_or_default();
    let supply = t["supply"].as_u64().unwrap_or(0).min(sigs.len() as u64) as u32;
    if supply == 0 {
        return Err("this launch has no slot signatures".into());
    }
    // Start somewhere random, so two minters rarely reach for the same slot.
    let start = u32::from_str_radix(&arcade_mesh::random::hex(4), 16).unwrap_or(0) % supply;
    let free = (0..supply).map(|i| (start + i) % supply).find_map(|k| {
        let op = arcade_chain::OutPoint { txid, vout: k };
        if crate::arcsvc::spender(&op).is_some() || !crate::arcsvc::unspent(&op) {
            return None;
        }
        let sig = hex::decode(sigs[k as usize].as_str()?).ok()?;
        arcade_wallet::slots::slot_sig_holds(m.p, &pk, &sig, op, out, pay_script).then_some((k, op, sig))
    });
    let (k, op, sig) = free.ok_or("every slot is taken or waiting for a block: nothing left to mint")?;
    let push = arcnames::payload("application/json", body).ok_or("the mint doesn't fit")?;
    let opret = arcade_wallet::tx::op_return(&push);
    let fees = arcade_wallet::legs::Fees { per_kb: FEE_PER_KB, dust: arcade_arc::params::DUST, soft_dust: true };
    let coins: Vec<arcade_wallet::legs::Coin> = crate::arcledger::coin_lots(node, m.p, &m.script).pop().unwrap_or_default().into_iter().map(|u| arcade_wallet::legs::Coin { outpoint: u.outpoint, value: u.value }).collect();
    let done = arcade_wallet::slots::complete(m.p, &fees, op, value, &sig, out, pay_script, &opret, arcade_arc::params::DUST, &coins, &m.script, &m.sk)?;
    let tx = arcade_chain::Tx::parse_with(&done.raw, &m.p.format).map_err(|e| format!("built a mint that doesn't parse: {e}"))?;
    Ok((tx, k))
}

type BookAnswer = Result<std::sync::Arc<arcade_ledger::ordlaunch::Book>, String>;
/// One chain's book as last read: the tip it was read at, and the book or why there is none.
type BookSlot = std::sync::Arc<std::sync::Mutex<Option<(arcade_chain::Hash256, BookAnswer)>>>;

/// A coin chain's launches, read again when its tip moves (arcade_ledger::ordlaunch). One slot per chain: its lock is
/// held while the chain is read, so one caller reads and the others wait for its answer.
static BOOKS: std::sync::Mutex<Option<std::collections::HashMap<u16, BookSlot>>> = std::sync::Mutex::new(None);

/// Why this arcade can't read `p`'s launches as every arcade must: it keeps only part of the chain's inscriptions, or
/// its inscription index isn't at the tip `(hash, height)` yet. A book read then would count other mints and give
/// other item numbers than the chain's, so there is none.
fn book_ready(node: &Node, p: &ChainParams, tip_height: u32) -> Result<(), String> {
    if crate::shares::groups_of(&node.share_of(p.key)["ord"]).is_some() {
        return Err(format!("this arcade keeps only a part of {}'s inscriptions, so it can't read its launches and mints: an arcade keeping all of them answers", p.name));
    }
    match node.chain.indexed_to(p.chain_no, "ord.v1").ok().flatten() {
        Some(at) if at >= tip_height => Ok(()),
        at => Err(format!("{}'s inscription index is at block {} of {tip_height} here: its launches and mints are read once it has caught up", p.name, at.map_or_else(|| "none".to_string(), |a| a.to_string()))),
    }
}

/// `p`'s launches and mints at its tip, or why they can't be read here (never a partial book: see
/// arcade_ledger::ordlaunch). Read once per tip, by one caller at a time: before, every request that came while a new
/// tip's book was being read replayed the whole chain itself (review of PR 115, 2026-12-07). The answer is kept until
/// the tip moves, an error too, so a chain that can't be read isn't read again by every request.
///
/// Not extended from the last book when the tip only grows: every new tip is a whole replay. See docs/ARCADENAMES.md.
pub(crate) fn book(node: &Node, p: &'static ChainParams) -> BookAnswer {
    let tip_of = || node.chain.tip(p.chain_no).ok().flatten().ok_or_else(|| format!("{} isn't running here", p.key));
    let slot = BOOKS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).entry(p.chain_no).or_default().clone();
    let mut kept = slot.lock().unwrap_or_else(|e| e.into_inner());
    // The read isn't one snapshot (the index, then each transaction): a tip that moved meanwhile means read again.
    for _ in 0..3 {
        let tip = tip_of()?;
        if let Some((h, b)) = kept.as_ref() {
            if *h == tip.hash {
                return b.clone();
            }
        }
        let b: BookAnswer = book_ready(node, p, tip.height).and_then(|_| arcade_ledger::ordlaunch::read(&node.chain, p)).map(std::sync::Arc::new);
        if tip_of()?.hash == tip.hash {
            *kept = Some((tip.hash, b.clone()));
            return b;
        }
    }
    Err(format!("{} moved on while its launches were being read: try again", p.name))
}

/// What `per` is checked against before a coin-chain mint is built: the mints of launch `lid` that count for the
/// address this wallet's mint goes to (its creator: the wallet's Legacy address, where the inscriber puts it), in
/// blocks (`Book::mints_by`: mints made, wherever they are held now) plus this arcade's own mints of it still on
/// their way to a block. Before, the card counted the mints the wallet holds now: mint `per`, send one away, and the
/// next card was green, the price paid, and no item (review of PR 115, 2026-12-07). None: this wallet has no key there.
pub(crate) fn coin_mints_mine(node: &Node, p: &'static ChainParams, b: &arcade_ledger::ordlaunch::Book, lid: &str) -> Option<u64> {
    let (_, pk) = crate::swaps::wallet_key(node, p).ok()?;
    let to = arcade_ledger::address::base58check(p.p2pkh_version, &arcade_ledger::address::hash160(&pk.serialize()));
    let waiting = crate::doginals::own_waiting(node, p, &to).into_iter().filter(|(id, body)| {
        !b.mints.contains_key(id) && serde_json::from_slice::<Value>(body).ok().as_ref().and_then(arcade_ledger::launchpad::mint_of_body).as_deref() == Some(lid)
    }).count() as u64;
    Some(b.mints_by(lid, &to) + waiting)
}

/// A coin-chain launch's terms for a mint card (crate::proposal): (launch_info, the next block's height, the mints that
/// count for this wallet's address, who answered). From this arcade's own copy when it reads the chain's launches;
/// otherwise from an arcade on the mesh keeping the chain (borrowed here): its counts are its word, the next height is
/// the borrowed copy's, and this wallet's mints still waiting here are added to its count.
pub(crate) fn coin_terms(node: &Node, p: &'static ChainParams, lid: &str) -> Result<(Value, u64, Option<u64>, Value), String> {
    if reads_launches_here(node, p) {
        let b = book(node, p)?;
        let t = arcade_ledger::ordlaunch::launch_info(&b, lid, 0, usize::MAX).ok_or_else(|| format!("{lid} isn't a launch that counts on {}", p.key))?;
        let next = node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height as u64 + 1).unwrap_or(0);
        return Ok((t, next, coin_mints_mine(node, p, &b, lid), Value::Null));
    }
    let to = crate::swaps::wallet_key(node, p).ok().map(|(_, pk)| arcade_ledger::address::base58check(p.p2pkh_version, &arcade_ledger::address::hash160(&pk.serialize())));
    let mut q = json!({"chain": p.key, "launch": lid});
    if let Some(a) = &to {
        q["for"] = json!(a);
    }
    let t = crate::explorer::handle(node, "explorer.launch", &q).map_err(|e| format!("{}'s launches aren't read here, and no arcade on the mesh answered for {lid}: {e}", p.name))?;
    // What the mint pays and to whom is never only its word: the terms must be the launch inscription's own, read from
    // its transaction (checked against its txid). Whether the launch counts and how many are minted stay its word.
    let body = launch_body(node, p, lid)?;
    same_terms(&t, &body).map_err(|k| format!("the arcade that answered for {lid} gives another {k} than the launch inscription says: not minting from it"))?;
    let next = if crate::borrow::is_borrowed(p.key) { crate::borrow::tip_pin(node, p).0 as u64 + 1 } else { t["tip"].as_u64().map_or(0, |h| h + 1) };
    // Its count (mints in blocks) plus this wallet's mints of it still on their way here, less any its list has already.
    let listed: std::collections::HashSet<String> = t["mints"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(String::from)).collect();
    let mine = match (&to, t["mints_by"].as_u64()) {
        (Some(a), Some(n)) => Some(n + crate::doginals::own_waiting(node, p, a).into_iter().filter(|(id, body)| {
            !listed.contains(id) && serde_json::from_slice::<Value>(body).ok().as_ref().and_then(arcade_ledger::launchpad::mint_of_body).as_deref() == Some(lid)
        }).count() as u64),
        _ => None,
    };
    let by = t["_mesh"].clone();
    Ok((t, next, mine, by))
}

/// A coin-chain launch inscription's body, from its own transaction (this arcade's copy or a lender's, checked against
/// its txid): one whole envelope in that transaction (a launch is a short JSON object, so one piece).
fn launch_body(node: &Node, p: &'static ChainParams, lid: &str) -> Result<Value, String> {
    let no = || format!("the launch inscription {lid} couldn't be read from its transaction here: its terms can't be checked");
    let (txid, n) = lid.split_once('i').ok_or_else(no)?;
    let n: usize = n.parse().map_err(|_| no())?;
    let h = arcade_chain::Hash256::from_hex(txid).map_err(|_| no())?;
    let tx = crate::pagechain::tx_by_id(node, p, &h).map_err(|e| format!("{}: {e}", no()))?;
    body_in_tx(p, &tx, n).and_then(|b| serde_json::from_slice(&b).ok()).ok_or_else(no)
}

/// Inscription `n`'s whole body in `tx`, when that transaction holds all of it.
fn body_in_tx(p: &ChainParams, tx: &arcade_chain::Tx, n: usize) -> Option<Vec<u8>> {
    use arcade_ledger::ord;
    let d = ord::dialect(p);
    if d == ord::Dialect::Ord {
        return arcade_ledger::ordwit::envelopes(tx).into_iter().nth(n)?.body;
    }
    if n != 0 {
        return None;
    }
    let (_, _, read) = ord::start(&tx.inputs.first()?.script_sig, d)?;
    (read.left == 0).then_some(read.body)
}

/// Whether `t` (a launch as another arcade answers it) has the terms of the launch inscription `body`: Err(the first
/// that differs).
fn same_terms(t: &Value, body: &Value) -> Result<(), &'static str> {
    let k = arcade_ledger::launchpad::terms(body).ok_or("terms")?;
    let s = |f: &str| t[f].as_str().map(str::to_lowercase);
    let checks: [(&'static str, bool); 8] = [
        ("manifest", s("c").as_deref() == Some(k.manifest.as_str())),
        ("items table", s("items").as_deref() == Some(k.items.as_str())),
        ("supply", t["supply"].as_u64() == Some(k.supply)),
        ("price", t["price"].as_u64() == Some(k.price)),
        ("payee", t["pay"].as_str() == Some(k.pay.as_str())),
        ("per-address limit", t["per"].as_u64() == k.per),
        ("start", t["start"].as_u64() == k.start),
        ("end", t["end"].as_u64() == k.end),
    ];
    match checks.iter().find(|(_, ok)| !ok) {
        Some((what, _)) => Err(what),
        None => Ok(()),
    }
}

/// The same on ARCADE (the retired items' index while it still answers): the mints of `lid` that count for `address`
/// plus this wallet's mints of it waiting in the pool.
pub(crate) fn arc_mints_mine(node: &Node, p: &ChainParams, lid: &str, address: &str) -> u64 {
    arcnames::mints_by(&node.chain, p.chain_no, lid, address) + arcade_ledger::address::script_for_address(p, address).map(|s| waiting_mints_to(lid, &s)).unwrap_or(0)
}

/// A coin-chain inscription that is a mint that counts, as the collection item it got: {launch, n, items (the
/// launch's items table), c (its manifest)}. For previews: the Wallet and the Explorer draw the item, not its JSON.
pub fn coin_item(node: &Node, p: &'static ChainParams, id: &str) -> Option<Value> {
    if !arcade_ledger::ordlaunch::runs_on(p) {
        return None;
    }
    let b = book(node, p).ok()?;
    let (l, n) = b.mints.get(id).cloned()?;
    let t = arcade_ledger::ordlaunch::launch_info(&b, &l, 0, 0)?;
    Some(json!({"launch": l, "n": n, "items": t["items"], "c": t["c"]}))
}

/// arcade.launch_info / arcade.mint_of with `chain` a coin testnet: launches and mints as ord inscriptions. Read here
/// when this arcade keeps the chain and its whole inscription index; otherwise (a chain only borrowed here, or an index
/// not kept or still catching up) asked of an arcade on the mesh that keeps it, through the Explorer
/// (explorer.launch / explorer.mint_of, [`coin_launch_here`] there). Such an answer carries "_mesh": its word.
fn coin_launch(node: &Node, cmd: &str, req: &Value) -> Result<Value, String> {
    let p = coin_launch_chain(req)?;
    if reads_launches_here(node, p) {
        return coin_launch_here(node, cmd, req);
    }
    let x = if cmd == "arcade.mint_of" { "explorer.mint_of" } else { "explorer.launch" };
    crate::explorer::handle(node, x, req)
}

fn coin_launch_chain(req: &Value) -> Result<&'static ChainParams, String> {
    let key = req["chain"].as_str().unwrap_or("");
    arcade_chain::params::by_key(key).filter(|p| arcade_ledger::ordlaunch::runs_on(p)).ok_or_else(|| {
        format!("launches are read on ARCADE testnet and on {} (not {key})", arcade_ledger::ordlaunch::CHAINS.join(", "))
    })
}

/// Whether `p`'s launches are read from this arcade's own copy: the chain kept here (not only borrowed) and its book
/// readable (the whole inscription index, caught up).
pub(crate) fn reads_launches_here(node: &Node, p: &'static ChainParams) -> bool {
    crate::chains::kept(node, p) && book(node, p).is_ok()
}

/// [`coin_launch`] from this arcade's own copy only (never asked on): also what explorer.launch / explorer.mint_of
/// answer another arcade. arcade.launch_info with `for` (an address) adds `mints_by`: the mints of the launch that count
/// for it (a borrower's per-address check, crate::proposal).
pub(crate) fn coin_launch_here(node: &Node, cmd: &str, req: &Value) -> Result<Value, String> {
    coin_launch_on(node, coin_launch_chain(req)?, cmd, req)
}

fn coin_launch_on(node: &Node, p: &'static ChainParams, cmd: &str, req: &Value) -> Result<Value, String> {
    let key = p.key;
    let b = book(node, p)?;
    let s = |k: &str| req[k].as_str().map(|x| x.trim().to_lowercase());
    if cmd == "arcade.mint_of" {
        let id = s("id").ok_or("id required")?;
        let (l, n) = b.mints.get(&id).cloned().ok_or_else(|| format!("{id} isn't a mint that counts on {key}"))?;
        let owner = arcade_ledger::ord::inscription(&node.chain, p, &id).and_then(|v| v["owner"].as_str().map(String::from));
        return Ok(json!({"id": id, "chain": key, "launch": l, "n": n, "owner": owner}));
    }
    let lid = match (s("launch"), s("manifest")) {
        (Some(l), _) => l,
        (None, Some(m)) => b.of_manifest.get(&m).cloned().ok_or("that collection has no launch")?,
        _ => return Err("launch or manifest required".into()),
    };
    let mut t = arcade_ledger::ordlaunch::launch_info(&b, &lid, req["from"].as_u64().unwrap_or(0), 200).ok_or_else(|| format!("{lid} isn't a launch that counts on {key}"))?;
    if let Some(list) = t["mints"].as_array_mut() {
        for m in list {
            let id = m["id"].as_str().unwrap_or("").to_string();
            m["owner"] = json!(arcade_ledger::ord::inscription(&node.chain, p, &id).and_then(|v| v["owner"].as_str().map(String::from)));
        }
    }
    t["chain"] = json!(key);
    t["tip"] = json!(node.chain.tip(p.chain_no).ok().flatten().map(|x| x.height));
    if let Some(a) = req["for"].as_str().map(str::trim).filter(|a| !a.is_empty()) {
        t["mints_by"] = json!(b.mints_by(&lid, a));
    }
    // Mints are built here through the chain's inscriber (proposal.send; its last reveal pays the price), except a
    // priced one on a Taproot chain (Litecoin), which isn't built yet.
    let price = t["price"].as_u64().unwrap_or(0);
    t["mint_here"] = json!(price == 0 || !crate::doginals::taproot(p));
    // A price the chain's nodes wouldn't relay as an output can never be paid: no mint of it is built anywhere here.
    let least = crate::doginals::least_price(p);
    if price > 0 && price < least {
        t["mint_here"] = json!(false);
        t["note"] = json!(format!("this launch asks {price}, under the smallest output {} relays ({least}): its price can't be paid, so it can't be minted", p.name));
    }
    Ok(t)
}

/// arcade.mint's transaction for launch `lid` (signed, not sent) and its answer before [`finish`]; refused when the
/// launch's window is shut, it is sold out (minted plus waiting), or this wallet holds its per-address limit.
pub(crate) fn mint_build(node: &Node, lid: &str) -> Result<(arcade_chain::Tx, Value), String> {
    let m = me(node)?;
    let t = arcnames::launch_info(&node.chain, m.p.chain_no, lid).ok_or_else(|| format!("{lid} isn't a launch that counts (in a block yet?)"))?;
    let tip = node.chain.tip(m.p.chain_no).ok().flatten().map(|t| t.height as u64 + 1).unwrap_or(0);
    if t["start"].as_u64().is_some_and(|x| tip < x) {
        return Err(format!("minting opens at block {}; the next block is {tip}", t["start"]));
    }
    if t["end"].as_u64().is_some_and(|x| tip > x) {
        return Err(format!("minting closed at block {}", t["end"]));
    }
    let (minted, supply) = (t["minted"].as_u64().unwrap_or(0), t["supply"].as_u64().unwrap_or(0));
    let waiting = waiting_mints(lid, &t);
    if minted + waiting >= supply && t["slots"].is_null() {
        return Err(format!("all {supply} are minted{}: a mint now could pay and get nothing", if waiting > 0 { format!(" or waiting for a block ({waiting} waiting, {} left)", supply - minted) } else { String::new() }));
    }
    if let Some(per) = t["per"].as_u64() {
        // Minted by this address (held now or sent on since: the rule counts mints made), plus this wallet's mints still
        // waiting: each counts once a block takes it, so one more would pay for nothing.
        let mine = arc_mints_mine(node, m.p, lid, &m.address);
        if mine >= per {
            return Err(format!("this launch allows {per} per address, and this wallet has minted {mine} (in blocks or waiting for one)"));
        }
    }
    let price = t["price"].as_u64().unwrap_or(0);
    let pay = t["pay"].as_str().unwrap_or("").to_string();
    let pay_script = arcade_ledger::address::script_for_address(m.p, &pay).ok_or("the launch's pay address doesn't read")?;
    let body = json!({"p": "mint", "l": lid}).to_string();
    let left = supply - minted;
    if let Some(slots) = t["slots"].as_str() {
        let (tx, slot) = slot_mint(node, &m, &t, slots, &pay_script, body.as_bytes())?;
        let pick = format!("one of {left} left, picked by the block that takes it");
        return Ok((tx, json!({"id_at": 0, "launch": lid, "price": price, "pay": pay, "minted": minted, "left": left, "waiting": waiting,
            "pick": pick, "supply": supply, "slot": slot, "safe": "this mint spends its own slot: if another mint takes that slot first, this one is never mined and never pays"})));
    }
    let tx = inscribe_paying(node, &m, "application/json", body.as_bytes(), Some((price, pay_script)))?;
    let pick = format!("one of {left} left, picked by the block that takes it");
    Ok((tx, json!({"id_at": 0, "launch": lid, "price": price, "pay": pay, "minted": minted, "left": left, "waiting": waiting, "pick": pick, "supply": supply})))
}

pub fn handle(node: &Node, cmd: &str, req: &Value) -> Result<Value, String> {
    let s = |k: &str| req[k].as_str().map(|x| x.to_string());
    let send = req["send"] == true;
    match cmd {
        "arcade.inscribe" => {
            let ct = s("content_type").filter(|c| !c.trim().is_empty()).ok_or("content_type required")?;
            let body = match (s("text"), s("hex")) {
                (Some(t), _) => t.into_bytes(),
                (None, Some(h)) => hex::decode(h.trim()).map_err(|_| "hex is not hex")?,
                _ => return Err("text or hex required".into()),
            };
            inscribe(node, ct.trim(), &body, send, json!({}))
        }
        "arcade.name_claim" => {
            let p = chain()?;
            let name = valid_name(&s("name").ok_or("name required")?)?;
            if let Some((claim, who, _)) = holding(node, p, &name) {
                return Err(format!("{name} is taken (claim {claim}, held by {})", who.unwrap_or_else(|| "nobody".into())));
            }
            if waiting_claim(&name) {
                return Err(format!("{name} is being claimed by a transaction still waiting for a block"));
            }
            let body = json!({"p": "dns", "op": "reg", "name": name}).to_string();
            inscribe(node, "application/json", body.as_bytes(), send, json!({"name": name}))
        }
        "arcade.site_publish" => {
            let m = me(node)?;
            let name = valid_name(&s("name").ok_or("name required")?)?;
            let (_, who, _) = holding(node, m.p, &name).ok_or_else(|| format!("{name} isn't claimed yet: arcade.name_claim first"))?;
            if who.as_deref() != Some(m.address.as_str()) {
                return Err(format!("{name} is held by {}, not this wallet ({})", who.unwrap_or_else(|| "nobody".into()), m.address));
            }
            let pages = req["pages"].as_object().ok_or("pages required: {\"/\": page, \"/about\": page}")?;
            let mut rec = json!({"p": "mesh", "name": name, "pages": pages});
            if let Some(c) = req["chains"].as_array() {
                rec["chains"] = json!(c);
            }
            if let Some(c) = req["collections"].as_array() {
                rec["collections"] = json!(c);
            }
            if let Some(l) = s("launch") {
                rec["launch"] = json!(l);
            }
            let body = rec.to_string();
            let parsed = arcade_ledger::sites::parse(body.as_bytes()).ok_or("that isn't a site record that counts (see docs/ARCADENAMES.md)")?;
            if parsed.pages.len() != pages.len() {
                return Err(format!("only {} of the {} pages are pages a site record keeps", parsed.pages.len(), pages.len()));
            }
            let tx = inscribe_tx(node, &m, "application/json", body.as_bytes())?;
            finish(node, tx, send, json!({"name": name, "id_at": 0, "bytes": body.len()}))
        }
        "arcade.name_send" => {
            let m = me(node)?;
            let name = valid_name(&s("name").ok_or("name required")?)?;
            let to = s("to").ok_or("to required (an ARCADE address)")?;
            let to_script = arcade_ledger::address::script_for_address(m.p, to.trim()).ok_or_else(|| format!("{to} isn't an ARCADE address"))?;
            let (_, who, at) = holding(node, m.p, &name).ok_or_else(|| format!("{name} isn't claimed"))?;
            if who.as_deref() != Some(m.address.as_str()) {
                return Err(format!("{name} is held by {}, not this wallet", who.unwrap_or_else(|| "nobody".into())));
            }
            let claim = arcnames::claim_of(&node.chain, m.p.chain_no, &name).unwrap_or_default();
            let at = at.ok_or("the name's coin is spent")?;
            let (txid, vout) = at.split_once(':').ok_or("bad coin")?;
            let op = arcade_chain::OutPoint { txid: arcade_chain::Hash256::from_hex(txid).map_err(|_| "bad coin")?, vout: vout.parse().map_err(|_| "bad coin")? };
            if crate::arcsvc::spender(&op).is_some() || !crate::arcsvc::unspent(&op) {
                return Err("the name's coin is already being spent".into());
            }
            let value = node.chain.coin(m.p, &op).ok().flatten().map(|c| c.value).ok_or("the name's coin isn't in this arcade's copy yet")?;
            let riding = arcnames::on_coin(&node.chain, m.p.chain_no, txid, op.vout);
            name_coin_ok(&name, &claim, value, &riding)?;
            let item_coin = Utxo { outpoint: op, value, script: m.script.clone() };
            // The other coins pay the fee (none of them an item coin: claims::arc_coins).
            let lots = crate::arcledger::coin_lots(node, m.p, &m.script);
            let tx = crate::arcledger::build_with(&lots, |coins| name_send_tx(m.p, &item_coin, &to_script, coins, &m.pk, &m.sk, arcade_app::now() as u32))
                .map_err(|e| format!("could not build the transaction: {e}"))?;
            finish(node, tx, send, json!({"name": name, "to": to}))
        }
        "arcade.item_send" => {
            let m = me(node)?;
            let id = s("id").ok_or("id required")?.to_lowercase();
            let to = s("to").ok_or("to required (an ARCADE address)")?;
            let to_script = arcade_ledger::address::script_for_address(m.p, to.trim()).ok_or_else(|| format!("{to} isn't an ARCADE address"))?;
            let v = arcnames::item(&node.chain, m.p.chain_no, &id).ok_or_else(|| format!("no .arcade item {id} here"))?;
            if v["owner"].as_str() != Some(m.address.as_str()) {
                return Err(format!("{id} is held by {}, not this wallet", v["owner"].as_str().unwrap_or("nobody")));
            }
            let at = v["at"].as_str().ok_or("the item's coin is spent")?;
            let (txid, vout) = at.split_once(':').ok_or("bad coin")?;
            let op = arcade_chain::OutPoint { txid: arcade_chain::Hash256::from_hex(txid).map_err(|_| "bad coin")?, vout: vout.parse().map_err(|_| "bad coin")? };
            if crate::arcsvc::spender(&op).is_some() || !crate::arcsvc::unspent(&op) {
                return Err("the item's coin is already being spent".into());
            }
            let value = node.chain.coin(m.p, &op).ok().flatten().map(|c| c.value).ok_or("the item's coin isn't in this arcade's copy yet")?;
            let riding = arcnames::on_coin(&node.chain, m.p.chain_no, txid, op.vout);
            item_coin_ok(&id, value, &riding)?;
            let item_coin = Utxo { outpoint: op, value, script: m.script.clone() };
            let lots = crate::arcledger::coin_lots(node, m.p, &m.script);
            let tx = crate::arcledger::build_with(&lots, |coins| name_send_tx(m.p, &item_coin, &to_script, coins, &m.pk, &m.sk, arcade_app::now() as u32))
                .map_err(|e| format!("could not build the transaction: {e}"))?;
            finish(node, tx, send, json!({"id": id, "to": to}))
        }
        "arcade.launch" => {
            let m = me(node)?;
            let man = s("manifest").ok_or("manifest required (the collection's manifest id)")?.to_lowercase();
            let items = s("items").ok_or("items required (the collection's items table id)")?.to_lowercase();
            let mv = arcnames::item(&node.chain, m.p.chain_no, &man).ok_or_else(|| format!("no item {man} on ARCADE testnet here (in a block yet?)"))?;
            if mv["m"].as_str() != Some(m.address.as_str()) {
                return Err(format!("that manifest was made by {}: only its maker launches it", mv["m"].as_str().unwrap_or("someone else")));
            }
            if let Some(l) = arcnames::launch_of(&node.chain, m.p.chain_no, &man) {
                return Err(format!("that collection is launched already ({l})"));
            }
            let supply = req["supply"].as_u64().filter(|x| (1..=1_000_000).contains(x)).ok_or("supply required: 1 to 1,000,000")?;
            let price = req["price"].as_u64().ok_or("price required, in units (1 ARCADE = 100,000,000; 0 for free)")?;
            let pay = s("pay").unwrap_or_else(|| m.address.clone());
            arcade_ledger::address::script_for_address(m.p, pay.trim()).ok_or_else(|| format!("{pay} isn't an ARCADE address"))?;
            let mut body = json!({"p": "launch", "v": 1, "c": man, "items": items, "supply": supply, "price": price, "pay": pay.trim()});
            for k in ["per", "start", "end"] {
                if let Some(x) = req[k].as_u64() {
                    body[k] = json!(x);
                }
            }
            let mut out = json!({"id_at": 0});
            if req["slots"].as_bool() == Some(true) {
                // Slots (arcade_wallet::slots, docs/LAUNCH-SLOTS.md): one slot coin per item, each pre-signed for the
                // price; the signatures go in a blob the launch names. Three transactions: slots, signatures, launch.
                if supply > arcade_ledger::launchpad::SLOTS_MAX {
                    return Err(format!("a launch with slots has at most {} items", arcade_ledger::launchpad::SLOTS_MAX));
                }
                let dust = arcade_arc::params::DUST;
                let slot_script = arcade_wallet::slots::slot_script(&m.pk);
                let outs: Vec<TxOutSpec> = (0..supply).map(|_| TxOutSpec { value: dust, script: slot_script.clone() }).collect();
                let lots = crate::arcledger::coin_lots(node, m.p, &m.script);
                let slots_tx = crate::arcledger::build_with(&lots, |coins| {
                    let (chosen, outs) = arcade_wallet::tx::plan_spend(m.p, outs.clone(), &m.pk, coins, FEE_PER_KB, dust)?;
                    Ok(arcade_wallet::tx::sign_p2pkh(m.p, &chosen, &outs, &m.sk, arcade_app::now() as u32))
                })
                .map_err(|e| format!("could not build the slots: {e}"))?;
                let pay_script = arcade_ledger::address::script_for_address(m.p, pay.trim()).ok_or("the pay address doesn't read")?;
                let sigs: Vec<String> = (0..supply as u32)
                    .map(|k| arcade_wallet::slots::sign_slot(m.p, &m.sk, arcade_chain::OutPoint { txid: slots_tx.txid, vout: k }, price + dust, &pay_script).map(hex::encode))
                    .collect::<Result<_, _>>()?;
                let doc = json!({"p": "slots", "v": 1, "tx": slots_tx.txid.to_hex(), "value": dust, "pk": hex::encode(m.pk.serialize()), "pay": pay.trim(), "out": price + dust, "sigs": sigs});
                let slots_out = finish(node, slots_tx.clone(), send, json!({}))?;
                let blob = crate::coinsend::publish_blob(node, doc.to_string().as_bytes(), "application/json", arcade_arc::blob::Class::Permanent, arcade_arc::blob::Encoding::Plain, send)?;
                body["slots"] = json!(slots_tx.txid.to_hex());
                body["sigs"] = json!(format!("{}i0", blob["txid"].as_str().unwrap_or("")));
                out["slots_tx"] = slots_out;
                out["sigs_tx"] = json!({"txid": blob["txid"], "fee": blob["fee"], "blob_fee": blob["blob_fee"], "size": blob["size"], "sent": blob["sent"]});
            }
            let text = body.to_string();
            let tx = inscribe_tx(node, &m, "application/json", text.as_bytes())?;
            out["launch"] = body;
            finish(node, tx, send, out)
        }
        "arcade.mint" => {
            let lid = s("launch").ok_or("launch required (a launch id)")?.to_lowercase();
            let (tx, out) = mint_build(node, &lid)?;
            finish(node, tx, send, out)
        }
        "arcade.launch_info" | "arcade.mint_of" if s("chain").is_some_and(|c| c != "arctest") => coin_launch(node, cmd, req),
        // The read-only ones answer from the names index over Arcade inscriptions (arcade_ledger::inscnames), and
        // for an item, launch or mint of the retired item format say so (`retired`, `note`) instead of failing:
        // before, every one of them answered "names are off" (review of PR 116).
        "arcade.launch_info" => {
            let p = read_chain()?;
            let c = p.chain_no;
            let lid = match (s("launch"), s("manifest")) {
                (Some(l), _) => l.trim().to_lowercase(),
                (None, Some(mf)) => {
                    let mf = mf.trim().to_lowercase();
                    ins::launch_of(&node.chain, c, &mf).or_else(|| arcnames::launch_of(&node.chain, c, &mf)).ok_or("that collection has no launch")?
                }
                _ => return Err("launch or manifest required".into()),
            };
            let from = req["from"].as_u64().unwrap_or(0) as u32;
            let tip = node.chain.tip(c).ok().flatten().map(|x| x.height);
            if let Some(mut t) = ins::launch_info(&node.chain, c, &lid) {
                t["mints"] = json!(ins::mints(&node.chain, c, &lid, from, 200));
                t["left"] = json!(arcade_ledger::launchpad::left(&t));
                // Mints waiting in the pool aren't read for Arcade inscriptions yet: unknown, not none.
                t["waiting"] = Value::Null;
                t["sample"] = json!(ins::not_minted(&node.chain, c, &lid, 6));
                t["tip"] = json!(tip);
                t["format"] = json!("arcade inscriptions");
                return Ok(t);
            }
            let mut t = arcnames::launch_info(&node.chain, c, &lid).ok_or_else(|| format!("{lid} isn't a launch that counts"))?;
            t["mints"] = json!(arcnames::mints(&node.chain, c, &lid, from, 200));
            t["left"] = json!(arcade_ledger::launchpad::left(&t));
            t["waiting"] = json!(0);
            t["sample"] = json!(arcnames::not_minted(&node.chain, c, &lid, 6));
            t["tip"] = json!(tip);
            Ok(retired(t))
        }
        "arcade.mint_of" => {
            let p = read_chain()?;
            let id = s("id").ok_or("id required")?.trim().to_lowercase();
            if let Some((l, n)) = ins::mint_of(&node.chain, p.chain_no, &id) {
                let owner = ins::owner_now(&node.chain, p.chain_no, &id);
                return Ok(json!({"id": ins::norm(&id), "launch": l, "n": n, "owner": owner, "format": "arcade inscriptions"}));
            }
            let (l, n) = arcnames::mint_of(&node.chain, p.chain_no, &id).ok_or_else(|| format!("{id} isn't a mint that counts"))?;
            let v = arcnames::item(&node.chain, p.chain_no, &id);
            Ok(retired(json!({"id": id, "launch": l, "n": n, "owner": v.as_ref().and_then(|v| v["owner"].as_str().map(String::from))})))
        }
        "arcade.names" => {
            let p = read_chain()?;
            let address = match s("address") {
                Some(a) => a.trim().to_string(),
                None => crate::arcledger::sender(node, p)?.0,
            };
            let names = ins::names_of(&node.chain, p.chain_no, &address);
            Ok(json!({"address": address, "names": names, "format": "arcade inscriptions"}))
        }
        "arcade.item" => {
            let p = read_chain()?;
            let id = s("id").ok_or("id required")?.trim().to_lowercase();
            if let Some(born) = ins::born_of(&node.chain, p.chain_no, &id) {
                let mint = ins::mint_of(&node.chain, p.chain_no, &id).map(|(l, n)| json!({"launch": l, "n": n}));
                return Ok(json!({"id": ins::norm(&id), "k": "insc", "ct": born["ct"], "creator": born["creator"], "h": born["h"], "n": born["n"],
                    "owner": ins::owner_now(&node.chain, p.chain_no, &id), "mint": mint, "format": "arcade inscriptions"}));
            }
            arcnames::item(&node.chain, p.chain_no, &id).map(retired).ok_or_else(|| format!("no .arcade item or Arcade inscription {id} here"))
        }
        _ => Err(format!("unknown command {cmd}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ordsafe::Held;
    use crate::sitesvc::tests::{block, p2pkh, setup_with, tx, T};
    use arcade_chain::OutPoint;

    const DUST: u64 = arcade_arc::params::DUST;
    const CLAIM: &str = r#"{"p":"dns","op":"reg","name":"frog.arcade"}"#;

    /// A wallet on a made-up chain read as ARCADE testnet (its key, so the .arcade names index runs there), holding
    /// three coins of 3, 2 and 0.5 coins and frog.arcade on a coin of DUST. (name coin, [money coins], wallet script).
    fn wallet_with_a_name() -> (T, OutPoint, Vec<OutPoint>, Vec<u8>) {
        wallet_with_a_name_on(DUST)
    }

    /// The same, the name's coin worth `name_value` (a name can sit on any coin: whoever made it chose).
    fn wallet_with_a_name_on(name_value: u64) -> (T, OutPoint, Vec<OutPoint>, Vec<u8>) {
        use arcade_chaindb::Indexer;
        let t = setup_with(|p| {
            p.key = "arctest";
            p.net = "arcreg";
        });
        let (node, p) = (&t.node, t.p);
        let c = p.chain_no;
        node.app.create_wallet(Some("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about")).unwrap();
        let k0 = node.app.tag_key(p, 0).unwrap().0;
        let sc = crate::coinsend::own_addresses(node, p, &k0)[0].1[0].1.clone();
        // The names index, kept from the start (the blocks before carry no item).
        let ix = arcnames::ArcNamesIndexer;
        node.chain.add_indexer(c, std::sync::Arc::new(arcnames::ArcNamesIndexer)).unwrap();
        node.chain.set_indexed_to(c, ix.name(), Some(2)).unwrap();
        // One transaction claims the name (its coin: output 0) and funds the wallet.
        let item = arcade_wallet::tx::op_return(&arcnames::payload("application/json", CLAIM.as_bytes()).unwrap());
        let fund = tx(&[(t.spend.txid, 0)], &[(name_value, sc.clone()), (0, item), (300_000_000, sc.clone()), (200_000_000, sc.clone()), (50_000_000, sc.clone())], 0);
        let tip = node.chain.tip(c).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, p2pkh(3))], 4), fund.clone()], 4)]).unwrap();
        let op = |vout: u32| OutPoint { txid: fund.txid, vout };
        assert_eq!(arcnames::on_coin(&node.chain, c, &fund.txid.to_hex(), 0), vec![format!("{}i0", fund.txid.to_hex())], "the index read the claim");
        (t, op(0), vec![op(2), op(3), op(4)], sc)
    }

    fn inputs(p: &ChainParams, r: &Value) -> Vec<OutPoint> {
        let raw = hex::decode(r["hex"].as_str().unwrap()).unwrap();
        arcade_chain::Tx::parse_with(&raw, &p.format).unwrap().inputs.iter().map(|i| i.prevout).collect()
    }

    /// Review of PR 98 (2026-12-06): only two coin lists knew a name's coin, so an ordinary send that needed every
    /// coin spent it and the name went to whoever was paid.
    #[test]
    fn a_wallet_send_that_needs_every_coin_leaves_the_names_coin() {
        // The name on a coin of 1 whole coin, so that it would pay for a send the money coins (5.5) can't.
        let (t, name_coin, money, _) = wallet_with_a_name_on(100_000_000);
        let (node, p) = (&t.node, t.p);
        let call = |v: Value| crate::api::dispatch(node, &v);
        let to = arcade_ledger::address::base58check(p.p2pkh_version, &[7; 20]);
        // Nearly all the money: every money coin, never the name's.
        let r = call(json!({"cmd": "wallet.send", "to": to, "amount": 549_000_000u64})).unwrap();
        let mut spent = inputs(p, &r);
        spent.sort_by_key(|o| o.vout);
        assert_eq!(spent, money);
        assert!(r["caution"].is_null(), "this arcade's own index read every coin: {}", r["caution"]);
        // More than the money coins hold, less than they and the name's coin hold together: refused for want of
        // coins, the name's coin not counted.
        let e = call(json!({"cmd": "wallet.send", "to": to, "amount": 600_000_000u64})).unwrap_err();
        assert!(e.contains("550000000") || e.to_lowercase().contains("not enough") || e.to_lowercase().contains("insufficient"), "{e}");
        // Picked by hand (coin control): refused as a coin that is held back.
        let id = format!("{}:{}", name_coin.txid.to_hex(), name_coin.vout);
        let e = call(json!({"cmd": "wallet.send", "to": to, "amount": 1_000_000, "coins": [id]})).unwrap_err();
        assert!(e.contains("may hold an inscription"), "{e}");
    }

    #[test]
    fn coin_control_lists_the_names_coin_as_held_back() {
        let (t, name_coin, _, _) = wallet_with_a_name();
        let list = crate::api::dispatch(&t.node, &json!({"cmd": "wallet.coins"})).unwrap();
        let rows = list["coins"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        for r in rows {
            let held = r["vout"].as_u64() == Some(name_coin.vout as u64);
            assert_eq!((r["status"].as_str(), r["spendable"].as_bool()), if held { (Some("inscription"), Some(false)) } else { (Some("free"), Some(true)) }, "{r}");
        }
    }

    #[test]
    fn a_blob_publish_and_the_ledgers_coin_list_leave_the_names_coin() {
        let (t, name_coin, money, sc) = wallet_with_a_name();
        let (node, p) = (&t.node, t.p);
        let tip = node.chain.tip(p.chain_no).unwrap().unwrap().height;
        // The coins a blob's transaction is built from (crate::coinsend::arc_data_tx), every live coin offered.
        let coins = crate::coinsend::arc_data_coins(node, p, tip, &[("legacy".to_string(), sc.clone())], |_| true).unwrap();
        assert_eq!(coins.iter().map(|u| u.outpoint).collect::<Vec<_>>(), money, "largest first, the name's coin not among them");
        // The guard behind every other list (swaps, messages, app publishes: crate::ordsafe::keep_free).
        let all: Vec<Utxo> = money.iter().map(|o| (*o, 1_000u64)).chain([(name_coin, DUST)]).map(|(o, v)| Utxo { outpoint: o, value: v, script: sc.clone() }).collect();
        assert_eq!(crate::ordsafe::keep_free(node, p, all.clone()).iter().map(|u| u.outpoint).collect::<Vec<_>>(), money);
        assert_eq!(crate::ordsafe::item_free(node, p, all).iter().map(|u| u.outpoint).collect::<Vec<_>>(), money);
        // A name's coin is held whatever it is worth.
        assert!(crate::ordsafe::item_free(node, p, vec![Utxo { outpoint: name_coin, value: 50 * 100_000_000, script: sc.clone() }]).is_empty());
    }

    /// The names index not kept here, or not read as far as the coin (ARCADE only borrowed, its own copy behind):
    /// nobody can say what a coin carries, so small ones stay out, as unread inscriptions do, and a send says so.
    #[test]
    fn coins_the_names_index_cant_speak_for_fail_safe() {
        use arcade_chaindb::Indexer;
        let (t, name_coin, money, sc) = wallet_with_a_name();
        let (node, p) = (&t.node, t.p);
        let ix = arcnames::ArcNamesIndexer;
        let ops = [name_coin, money[0]];
        assert_eq!(crate::ordsafe::item_verdicts(node, p, &ops), vec![Held::Yes, Held::No]);
        for behind in [Some(2), None] {
            node.chain.set_indexed_to(p.chain_no, ix.name(), behind).unwrap();
            assert_eq!(crate::ordsafe::item_verdicts(node, p, &ops), vec![Held::Unknown, Held::Unknown], "{behind:?}");
            let small = Utxo { outpoint: name_coin, value: DUST, script: sc.clone() };
            let edge = Utxo { outpoint: money[2], value: crate::ordsafe::POSTAGE_MAX, script: sc.clone() };
            let big = Utxo { outpoint: money[0], value: 300_000_000, script: sc.clone() };
            let kept = crate::ordsafe::keep_free(node, p, vec![small, edge, big]);
            assert_eq!(kept.iter().map(|u| u.outpoint).collect::<Vec<_>>(), vec![money[0]], "{behind:?}");
            let c = crate::ordsafe::caution(node, p, &[money[0]]).expect("a caution");
            assert_eq!(c["level"], "grey");
            assert!(c["note"].as_str().unwrap().contains(".arcade names"), "{c}");
            // Asked by another arcade: nothing vouched free.
            let a = crate::ordsafe::answer(node, p, &json!({"outpoints": [format!("{}:0", name_coin.txid.to_hex()), format!("{}:2", name_coin.txid.to_hex())]})).unwrap();
            assert_eq!((&a["held"], &a["free"]), (&json!([]), &json!([])));
        }
        node.chain.set_indexed_to(p.chain_no, ix.name(), Some(3)).unwrap();
        let a = crate::ordsafe::answer(node, p, &json!({"outpoints": [format!("{}:0", name_coin.txid.to_hex()), format!("{}:2", name_coin.txid.to_hex())]})).unwrap();
        assert_eq!((&a["held"], &a["free"]), (&json!([format!("{}:0", name_coin.txid.to_hex())]), &json!([format!("{}:2", name_coin.txid.to_hex())])));

        // Waiting transactions: one spending the name's coin carries the name on its first coin, not on its others;
        // one spending only money carries nothing; a coin of a transaction that isn't here is unknown.
        let moved = tx(&[(name_coin.txid, name_coin.vout)], &[(DUST, sc.clone()), (1, sc.clone())], 9);
        let plain = tx(&[(money[0].txid, money[0].vout)], &[(1_000, sc.clone())], 9);
        assert!(node.chain.mempool_add(p, &moved, 1).unwrap() && node.chain.mempool_add(p, &plain, 1).unwrap());
        let at = |txid, vout| OutPoint { txid, vout };
        assert_eq!(crate::ordsafe::item_verdicts(node, p, &[at(moved.txid, 0), at(moved.txid, 1), at(plain.txid, 0), at(arcade_chain::Hash256([9; 32]), 0)]),
                   vec![Held::Yes, Held::No, Held::No, Held::Unknown]);
        // On any other chain nothing is asked of that index.
        let other = arcade_chain::params::ALL_CHAINS[0];
        assert_eq!(crate::ordsafe::item_verdicts(node, other, &ops), vec![Held::No, Held::No]);
    }

    #[test]
    fn a_name_send_moves_exactly_the_names_coin_to_output_0() {
        let (t, name_coin, money, sc) = wallet_with_a_name();
        let (node, p) = (&t.node, t.p);
        let (_, sk) = node.app.tag_key(p, 0).unwrap();
        let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk);
        let to = p2pkh(7);
        let item_coin = Utxo { outpoint: name_coin, value: DUST, script: sc.clone() };
        let fee_coins: Vec<Utxo> = money.iter().zip([300_000_000u64, 200_000_000, 50_000_000]).map(|(o, v)| Utxo { outpoint: *o, value: v, script: sc.clone() }).collect();
        let tx = name_send_tx(p, &item_coin, &to, &fee_coins, &pk, &sk, 1).unwrap();
        assert_eq!(tx.inputs[0].prevout, name_coin, "the name's coin is input 0");
        assert_eq!(tx.inputs.iter().filter(|i| i.prevout == name_coin).count(), 1);
        assert_eq!((tx.outputs[0].value, &tx.outputs[0].script_pubkey), (DUST, &to), "output 0: the name's coin, whole, to the new holder");
        assert_eq!(tx.outputs.iter().filter(|o| o.script_pubkey == to).count(), 1, "nothing else is paid to the new holder");
        assert!(tx.outputs[1..].iter().all(|o| o.script_pubkey == sc), "the rest is change");
        assert!(tx.outputs.iter().all(|o| o.script_pubkey.first() != Some(&0x6a)), "no item made on the way");
        // The fee comes from the money coins alone: what goes in besides the name's coin, less the change.
        let paid: u64 = tx.inputs[1..].iter().map(|i| fee_coins.iter().find(|c| c.outpoint == i.prevout).expect("a money coin").value).sum();
        let change: u64 = tx.outputs[1..].iter().map(|o| o.value).sum();
        assert!(paid > change && paid - change < 1_000_000, "fee {}", paid - change);
        // As the index will read it: the name lands on output 0.
        assert!(arcnames::carries(&tx, |o| *o == name_coin));

        // A coin worth more than a name's coin, or carrying anything besides the name, isn't sent.
        let claim = format!("{}i0", name_coin.txid.to_hex());
        assert!(name_coin_ok("frog.arcade", &claim, DUST, std::slice::from_ref(&claim)).is_ok());
        let e = name_coin_ok("frog.arcade", &claim, DUST + 1, std::slice::from_ref(&claim)).unwrap_err();
        assert!(e.contains("more than") && e.contains("not sent"), "{e}");
        let other = format!("{}i0", "ab".repeat(32));
        let e = name_coin_ok("frog.arcade", &claim, DUST, &[claim.clone(), other.clone()]).unwrap_err();
        assert!(e.contains(&other) && e.contains("not sent"), "{e}");
        assert!(name_coin_ok("frog.arcade", &claim, DUST, &[other]).is_err());
    }

    #[test]
    fn slot_signatures_must_pay_exactly_the_price_and_the_slots_value() {
        let t = json!({"price": 500, "pay": "maker"});
        let doc = |out: u64| json!({"tx": "ab", "value": 1000, "out": out, "pay": "maker"});
        assert!(slot_doc_holds(&doc(1500), &t, "ab"));
        assert!(!slot_doc_holds(&doc(1501), &t, "ab"), "more than the terms say");
        assert!(!slot_doc_holds(&doc(1499), &t, "ab"));
        assert!(!slot_doc_holds(&doc(1500), &t, "cd") && !slot_doc_holds(&doc(1500), &json!({"price": 500, "pay": "eve"}), "ab"));
        assert!(!slot_doc_holds(&json!({"tx": "ab", "pay": "maker"}), &t, "ab"), "a document without its numbers");
    }

    /// A coin chain read from its genesis by the ord index (a DigiByte-shaped regtest), with a wallet here.
    struct Coin {
        t: T,
        tip: arcade_chain::Hash256,
        n: u32,
    }

    impl Coin {
        fn new() -> Coin {
            let t = setup_with(|p| {
                p.key = "dgbregtest";
                p.net = "dgbreg";
            });
            t.node.app.create_wallet(Some("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about")).unwrap();
            let c = t.p.chain_no;
            t.node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::ord::OrdIndexer::new(&[]))).unwrap();
            while t.node.chain.backfill(t.p, "ord.v1", 500).unwrap() > 0 {}
            let tip = t.node.chain.tip(c).unwrap().unwrap();
            Coin { tip: tip.hash, n: tip.height + 10, t }
        }
        fn mine(&mut self, txs: Vec<arcade_chain::Tx>) {
            self.n += 1;
            let mut all = vec![tx(&[], &[(5000, p2pkh(3))], self.n)];
            all.extend(txs);
            let b = block(self.tip, all, self.n);
            self.t.node.chain.connect_blocks(self.t.p, &[b.clone()]).unwrap();
            self.tip = b.hash();
        }
        /// A coin of 10 whole coins at `key`'s Legacy address, in a block.
        fn fund(&mut self, key: &arcade_wallet::SecretKey) -> Utxo {
            let script = crate::swaps::p2pkh_of(&arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, key));
            self.n += 1;
            let f = tx(&[], &[(1_000_000_000, script.clone())], self.n);
            let b = block(self.tip, vec![f.clone()], self.n);
            self.t.node.chain.connect_blocks(self.t.p, &[b.clone()]).unwrap();
            self.tip = b.hash();
            Utxo { outpoint: OutPoint { txid: f.txid, vout: 0 }, value: 1_000_000_000, script }
        }
        /// `signer` inscribes `body` to its own address from a coin of `payer`'s, the last reveal paying `pay` too;
        /// all of it in one block. (inscription id, the last reveal's txid).
        fn inscribe(&mut self, signer: &arcade_wallet::SecretKey, payer: &arcade_wallet::SecretKey, body: &Value, pay: Option<(u64, &[u8])>) -> (String, arcade_chain::Hash256) {
            let p = self.t.p;
            let coin = self.fund(payer);
            let to = crate::swaps::p2pkh_of(&arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, signer));
            let g = arcade_wallet::ordwrite::doginal_paying(p, signer, &[*payer], std::slice::from_ref(&coin), &coin.script, "application/json", body.to_string().as_bytes(), &to, 100_000, pay, 1_000_000, 1_000, 0).unwrap();
            let mut txs = vec![g.commit.clone()];
            txs.extend(g.reveals.iter().map(|r| arcade_chain::Tx::parse_with(r, &p.format).unwrap()));
            self.mine(txs);
            (format!("{}i0", g.txids[0].to_hex()), *g.txids.last().unwrap())
        }
        fn legacy(&self, key: &arcade_wallet::SecretKey) -> String {
            let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, key);
            arcade_ledger::address::base58check(self.t.p.p2pkh_version, &arcade_ledger::address::hash160(&pk.serialize()))
        }
    }

    /// Review of PR 115 (2026-12-07), on a real ord index:
    /// - a launch's maker was whoever paid its commit, so a launch revealed by somebody else from a coin the maker
    ///   paid them was "the maker's", with the thief as payee: the maker is now the key that signs the reveal;
    /// - `per` was checked on the card against the mints a wallet holds now, so a wallet that sent one away got a
    ///   green card, paid, and got nothing: it is checked against the mints the address made;
    /// - a book read while the inscription index is behind the tip was kept as that tip's book: now there is none.
    #[test]
    fn a_coin_chain_launch_is_its_reveal_signers_and_per_counts_mints_made() {
        let mut c = Coin::new();
        let p = c.t.p;
        let key = |b: u8| arcade_wallet::SecretKey::from_slice(&[b; 32]).unwrap();
        let (maker, eve) = (key(11), key(12));
        let (me, _) = crate::swaps::wallet_key(&c.t.node, p).unwrap();
        let (man, _) = c.inscribe(&maker, &maker, &json!({"p": "matrix", "title": "Frogs"}), None);
        let terms = |pay: String| json!({"p": "launch", "v": 1, "c": man, "items": man, "supply": 3, "price": 5_000, "pay": pay, "per": 1});
        // eve's launch of the maker's collection, its commit paid from the maker's coin (a payment she asked for).
        let (stolen, _) = c.inscribe(&eve, &maker, &terms(c.legacy(&eve)), None);
        let (lid, _) = c.inscribe(&maker, &maker, &terms(c.legacy(&maker)), None);
        let b = book(&c.t.node, p).unwrap();
        assert!(!b.launches.contains_key(&stolen), "paying for a commit makes nobody a launch's maker");
        assert_eq!(b.of_manifest.get(&man), Some(&lid));
        assert_eq!(b.launches[&lid]["by"], json!(c.legacy(&maker)));
        assert_eq!(arcade_ledger::ordlaunch::maker_of(&c.t.node.chain, p, &stolen).unwrap(), Some(c.legacy(&eve)));

        // This wallet mints one, paying the price in the reveal.
        let pay = arcade_ledger::address::script_for_address(p, &c.legacy(&maker)).unwrap();
        let (mint, last) = c.inscribe(&me, &me, &json!({"p": "mint", "l": lid, "r": "01"}), Some((5_000, &pay)));
        let b = book(&c.t.node, p).unwrap();
        assert!(b.mints.contains_key(&mint));
        assert_eq!(coin_mints_mine(&c.t.node, p, &b, &lid), Some(1));
        // It sends the item away: it holds none now, and its address still made one, so another wouldn't count.
        c.mine(vec![tx(&[(last, 0)], &[(100_000, p2pkh(9))], 0)]);
        let b = book(&c.t.node, p).unwrap();
        let owner = arcade_ledger::ord::inscription(&c.t.node.chain, p, &mint).and_then(|v| v["owner"].as_str().map(String::from));
        assert_ne!(owner, Some(c.legacy(&me)), "the item moved");
        assert_eq!(coin_mints_mine(&c.t.node, p, &b, &lid), Some(1), "per counts mints made, not mints held");
        // What an arcade that only borrows the chain asks here (explorer.launch, "for" its wallet's address): the same
        // count, for that address only.
        let q = |a: String| json!({"chain": p.key, "launch": lid, "for": a});
        assert_eq!(coin_launch_on(&c.t.node, p, "arcade.launch_info", &q(c.legacy(&me))).unwrap()["mints_by"], json!(1));
        assert_eq!(coin_launch_on(&c.t.node, p, "arcade.launch_info", &q(c.legacy(&eve))).unwrap()["mints_by"], json!(0));
        assert!(coin_launch_on(&c.t.node, p, "arcade.launch_info", &json!({"chain": p.key, "launch": lid})).unwrap()["mints_by"].is_null());
        // A borrower checks the answer's terms against the launch inscription's own (here: this copy's transaction).
        let answer = coin_launch_on(&c.t.node, p, "arcade.launch_info", &q(c.legacy(&me))).unwrap();
        let body = launch_body(&c.t.node, p, &lid).unwrap();
        assert_eq!(same_terms(&answer, &body), Ok(()));
        let mut forged = answer.clone();
        forged["pay"] = json!(c.legacy(&eve));
        assert_eq!(same_terms(&forged, &body), Err("payee"), "another arcade can't name its own payee");
        forged = answer.clone();
        forged["price"] = json!(forged["price"].as_u64().unwrap() + 1);
        assert_eq!(same_terms(&forged, &body), Err("price"));
        let (again, _) = c.inscribe(&me, &me, &json!({"p": "mint", "l": lid, "r": "02"}), Some((5_000, &pay)));
        assert!(!book(&c.t.node, p).unwrap().mints.contains_key(&again), "and the index agrees: over per");

        // The inscription index behind the tip: no book, and it says why; caught up again, the book.
        let tip = c.t.node.chain.tip(p.chain_no).unwrap().unwrap().height;
        c.mine(vec![]);
        c.t.node.chain.set_indexed_to(p.chain_no, "ord.v1", Some(tip)).unwrap();
        let e = book(&c.t.node, p).err().expect("no book while the index is behind");
        assert!(e.contains("inscription index is at block") && e.contains("caught up"), "{e}");
        assert!(coin_item(&c.t.node, p, &mint).is_none());
        c.t.node.chain.set_indexed_to(p.chain_no, "ord.v1", Some(tip + 1)).unwrap();
        // (The answer is kept per tip, the error too: a new block asks again.)
        c.mine(vec![]);
        assert!(book(&c.t.node, p).unwrap().mints.contains_key(&mint));
    }
}
