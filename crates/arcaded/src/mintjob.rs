//! Token mint jobs (DRC-20 on Dogecoin, and the other Doginals token protocols): N mints of one body from one coin
//! split off for the job, so the rest of the wallet stays free while they go out.
//!
//! `ord.mint_job` sends one transaction to this wallet's own address paying what the whole job needs (each mint's
//! postage and fees, from the inscriber's own quote, and a margin): that coin is the job's. It is held (crate::coinctl
//! counts it frozen, so no other send, inscription or dune spends it) until the job is done or stopped. Once a block
//! holds it, the mints go out in batches of [`BATCH`]: each mint (a commit and its one reveal, crate::doginals) spends
//! the coin, and its commit's change is the coin the next mint spends, so a batch of 12 is 24 transactions in a row,
//! under the 25 the network relays (crate::chainlimit). Then the job waits for a block to hold its latest change and
//! sends the next batch from it. What is left when the job ends is a plain coin of the wallet again.
//!
//! The job is written down (`mintj:<id>`) after every mint, and each mint carries the job's nonce and its place in it,
//! so a restart (or a mint asked again) finishes the same inscription and never pays twice (crate::doginals journal).
//! Stop: nothing more goes out; mints already out finish; the job's coin (its latest change) is the wallet's again.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_chain::{OutPoint, Tx};
use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const JOB: &str = "mintj:";
/// Mints in a row before the job waits for a block: 12 mints are 24 transactions, under the 25 relayed in a row.
pub const BATCH: usize = 12;
/// The most mints one job makes.
pub const MOST: usize = 10_000;

static GATE: Mutex<()> = Mutex::new(());

fn get(node: &Node, id: &str) -> Option<Value> {
    node.app.store.read(|r| r.get(arcade_app::META, format!("{JOB}{id}").as_bytes())).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok())
}

fn save(node: &Node, j: &Value) -> Result<(), String> {
    let k = format!("{JOB}{}", j["id"].as_str().unwrap_or(""));
    node.app.store.write(|w| w.put(arcade_app::META, k.as_bytes(), j.to_string().as_bytes())).map_err(|e| format!("the mint job couldn't be written down: {e}"))
}

fn all(node: &Node) -> Vec<Value> {
    let rows = node.app.store.read(|r| r.scan_prefix(arcade_app::META, JOB.as_bytes())).unwrap_or_default();
    let mut v: Vec<Value> = rows.into_iter().filter_map(|(_, b)| serde_json::from_slice(&b).ok()).collect();
    v.sort_by(|a, b| b["at"].as_u64().cmp(&a["at"].as_u64()));
    v
}

fn active(j: &Value) -> bool {
    matches!(j["state"].as_str(), Some("split" | "mint" | "wait"))
}

fn op_of(s: &str) -> Option<OutPoint> {
    let (t, v) = s.split_once(':')?;
    Some(OutPoint { txid: arcade_chain::Hash256::from_hex(t).ok()?, vout: v.parse().ok()? })
}

fn op_str(op: &OutPoint) -> String {
    format!("{}:{}", op.txid.to_hex(), op.vout)
}

/// The coins the running jobs on `p` hold: crate::coinctl counts them frozen, so nothing else spends them.
pub fn held(node: &Node, p: &ChainParams) -> Vec<OutPoint> {
    all(node).iter().filter(|j| active(j) && j["chain"] == p.key).filter_map(|j| j["coin"].as_str().and_then(op_of)).collect()
}

/// What a job of `count` mints of `each` (one mint's total: fees and postage) splits off: each mint's total, a tenth
/// more for the fee rate moving while it runs, and one mint's worth more.
pub fn need_for(each: u64, count: usize) -> u64 {
    let n = count as u64;
    each.saturating_mul(n).saturating_add(each.saturating_mul(n) / 10).saturating_add(each)
}

/// The wallet's own address on `p` the job's coin is paid to (its key's legacy address: the inscriber signs for it).
fn own(node: &Node, p: &'static ChainParams) -> Result<(String, Vec<u8>), String> {
    let (_, pk) = crate::swaps::wallet_key(node, p)?;
    let addr = arcade_ledger::address::base58check(p.p2pkh_version, &arcade_ledger::address::hash160(&pk.serialize()));
    Ok((addr, crate::swaps::p2pkh_of(&pk)))
}

/// `ord.mint_job`: start a job of mints of `body` (`ctype`) on `chain_key`. `to`: one address (or @tag) for every
/// mint, none for this wallet, or one per mint. `count`: how many when `to` isn't a list.
pub fn start(node: &Node, chain_key: &str, ctype: &str, body: &[u8], to: &[String], count: usize, name: Option<&str>) -> Result<Value, String> {
    let p = crate::doginals::chain(node, chain_key)?;
    if crate::doginals::taproot(p) {
        return Err(format!("a mint job is built for the Doginals chains; on {} mint them one by one", p.name));
    }
    if crate::borrow::is_borrowed(p.key) || !crate::chains::kept(node, p) {
        return Err(format!("a mint job needs {} kept here (it watches its own coin in the blocks)", p.name));
    }
    let tos: Vec<String> = match to.len() {
        0 => vec![String::new(); count],
        1 => vec![to[0].clone(); count],
        _ => to.to_vec(),
    };
    if tos.is_empty() || tos.len() > MOST {
        return Err(format!("a mint job makes 1 to {MOST} mints"));
    }
    // Each address (or @tag) resolved once, here, as ord.inscribe does.
    let mut resolved = Vec::with_capacity(tos.len());
    for t in &tos {
        resolved.push(if t.trim().is_empty() { String::new() } else { crate::coinsend::inscribe_to(node, p, t.trim())? });
    }
    let q = crate::doginals::estimate(node, p.key, ctype, body, &crate::doginals::Extra::default())?;
    let each = q["total"].as_u64().ok_or("the mint couldn't be priced")?;
    let need = need_for(each, tos.len());
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let (addr, script) = own(node, p)?;
    // The split: a plain send to this wallet's own address (its coins as every send picks them: never one holding an
    // inscription, tokens or dunes, nor a frozen one or another job's).
    let sent = crate::coinsend::send(node, Some(p.key), &addr, need, None, None, false, true, &[])?;
    let raw = hex::decode(sent["hex"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
    let tx = Tx::parse_with(&raw, &p.format).map_err(|e| format!("the split: {e}"))?;
    let vout = tx.outputs.iter().position(|o| o.script_pubkey == script && o.value == need).ok_or("the split doesn't pay the job's coin")?;
    let id = format!("{}-{}", p.key, &tx.txid.to_hex()[..16]);
    let j = json!({
        "id": id, "chain": p.key, "content_type": ctype, "body": hex::encode(body), "to": resolved, "count": resolved.len(),
        "name": name.map(|n| n.chars().take(120).collect::<String>()), "each": each, "need": need, "split": tx.txid.to_hex(),
        "coin": op_str(&OutPoint { txid: tx.txid, vout: vout as u32 }), "coin_value": need, "started": 0, "batch": 0,
        "ids": [], "state": "split", "at": arcade_app::now(), "error": Value::Null,
    });
    save(node, &j)?;
    Ok(view(node, &j))
}

/// `ord.mint_job_stop`: nothing more goes out; mints already out finish; its coin is the wallet's again.
pub fn stop(node: &Node, id: &str) -> Result<Value, String> {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut j = get(node, id).ok_or("no such mint job")?;
    if !active(&j) {
        return Ok(view(node, &j));
    }
    j["state"] = json!("stopped");
    j["ended"] = json!(arcade_app::now());
    save(node, &j)?;
    Ok(view(node, &j))
}

/// `ord.mint_jobs`: this arcade's mint jobs (on `chain` when named), newest first.
pub fn list(node: &Node, chain: Option<&str>) -> Value {
    let jobs: Vec<Value> = all(node).iter().filter(|j| chain.is_none_or(|c| j["chain"] == c)).map(|j| view(node, j)).collect();
    json!({"jobs": jobs})
}

fn view(node: &Node, j: &Value) -> Value {
    let ids: Vec<&str> = j["ids"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    // In blocks: mints whose every transaction a block holds (the inscriber's journal says so). Read for a running job
    // and for a day after it ended (the Jobs tab asks every few seconds; older jobs are under Completed one by one).
    let recent = active(j) || j["ended"].as_u64().is_some_and(|e| arcade_app::now().saturating_sub(e) < 86_400);
    let confirmed = if recent { ids.iter().filter(|id| crate::doginals::status(node, Some(id)).is_ok_and(|s| s["state"] == "confirmed")).count() } else { 0 };
    let (count, started) = (j["count"].as_u64().unwrap_or(0), j["started"].as_u64().unwrap_or(0));
    let state = j["state"].as_str().unwrap_or("");
    let note = match state {
        "split" => "Splitting off this job's coin: the mints start once a block holds it.".to_string(),
        "mint" => format!("Sending mints: {started} of {count} out."),
        "wait" => format!("{started} of {count} out: the next {} go once a block holds this job's change.", (count - started).min(BATCH as u64)),
        "done" => format!("All {count} mints out; {confirmed} in blocks."),
        "stopped" => format!("Stopped after {started} of {count}: what was out finishes, the rest of its coin is the wallet's again."),
        "failed" => format!("Stopped: {}", j["error"].as_str().unwrap_or("")),
        _ => String::new(),
    };
    json!({
        "id": j["id"], "chain": j["chain"], "name": j["name"], "at": j["at"], "count": count, "started": started,
        "confirmed": confirmed, "state": state, "active": active(j), "note": note, "need": j["need"], "each": j["each"],
        "coin": j["coin"], "split": j["split"], "ids": j["ids"], "error": j["error"],
    })
}

fn confirmed(node: &Node, p: &ChainParams, op: &OutPoint) -> bool {
    node.chain.coin(p, op).ok().flatten().is_some()
}

/// One step of a running job: the split or the last change in a block lets the next batch go; a batch sends up to
/// [`BATCH`] mints, each from the change of the one before.
fn step(node: &Node, mut j: Value) -> Result<(), String> {
    let p = crate::doginals::chain(node, j["chain"].as_str().unwrap_or(""))?;
    let Some(op) = j["coin"].as_str().and_then(op_of) else { return Ok(()) };
    match j["state"].as_str() {
        Some("split" | "wait") => {
            if confirmed(node, p, &op) {
                j["state"] = json!("mint");
                j["batch"] = json!(0);
                save(node, &j)?;
            } else {
                return Ok(());
            }
        }
        Some("mint") => {}
        _ => return Ok(()),
    }
    let (_, script) = own(node, p)?;
    let body = hex::decode(j["body"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
    let ctype = j["content_type"].as_str().unwrap_or("text/plain;charset=utf-8").to_string();
    let count = j["count"].as_u64().unwrap_or(0) as usize;
    loop {
        // Stopped from the window meanwhile: nothing more.
        if get(node, j["id"].as_str().unwrap_or("")).is_some_and(|now| now["state"] == "stopped") {
            return Ok(());
        }
        let (started, batch) = (j["started"].as_u64().unwrap_or(0) as usize, j["batch"].as_u64().unwrap_or(0) as usize);
        if started >= count {
            j["state"] = json!("done");
            j["ended"] = json!(arcade_app::now());
            return save(node, &j);
        }
        if batch >= BATCH {
            j["state"] = json!("wait");
            return save(node, &j);
        }
        let Some(op) = j["coin"].as_str().and_then(op_of) else { return Ok(()) };
        let coin = Utxo { outpoint: op, value: j["coin_value"].as_u64().unwrap_or(0), script: script.clone() };
        let x = crate::doginals::Extra { nonce: Some(format!("mintjob:{}:{started}", j["id"].as_str().unwrap_or(""))), utxos: Some(vec![coin]), ..Default::default() };
        let to = j["to"][started].as_str().filter(|t| !t.is_empty()).map(str::to_string);
        let name = format!("{} ({} of {count})", j["name"].as_str().unwrap_or("Mint"), started + 1);
        match crate::doginals::inscribe(node, p.key, &ctype, &body, to.as_deref(), Some(&name), &x) {
            Ok(v) => {
                if let Some(id) = v["id"].as_str() {
                    if let Some(a) = j["ids"].as_array_mut() {
                        a.push(json!(id));
                    }
                }
                j["started"] = json!(started + 1);
                j["batch"] = json!(batch + 1);
                j["error"] = Value::Null;
                match (v["change"].as_str(), v["change_value"].as_u64()) {
                    (Some(c), Some(val)) => {
                        j["coin"] = json!(c);
                        j["coin_value"] = json!(val);
                    }
                    _ if started + 1 < count => {
                        j["state"] = json!("failed");
                        j["error"] = json!(format!("the job's coin ran out after {} of {count} mints (the fee rate rose past the margin): mint the rest again", started + 1));
                        j["coin"] = Value::Null;
                        return save(node, &j);
                    }
                    _ => j["coin"] = Value::Null,
                }
                save(node, &j)?;
            }
            Err(e) => {
                // The mempool's row is full (a block will take some): this batch ends here and goes on after it.
                if e.contains("waiting in a row") {
                    j["state"] = json!("wait");
                    j["error"] = Value::Null;
                } else {
                    j["error"] = json!(e);
                }
                return save(node, &j);
            }
        }
    }
}

/// The background pass: every running job's next step, every 10 seconds.
pub fn run(node: Arc<Node>) {
    loop {
        std::thread::sleep(std::time::Duration::from_secs(10));
        for j in all(&node).into_iter().filter(active) {
            let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
            // Read again under the gate: a Stop may have come in.
            let Some(j) = get(&node, j["id"].as_str().unwrap_or("")).filter(active) else { continue };
            if let Err(e) = step(&node, j.clone()) {
                eprintln!("mint job {}: {e}", j["id"].as_str().unwrap_or(""));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_splits_off_every_mint_and_a_margin() {
        // 1 DOGE a mint, 50 mints: 50 + 5 (a tenth) + 1.
        assert_eq!(need_for(100_000_000, 50), 5_600_000_000);
        assert_eq!(need_for(1_000, 1), 2_100);
        assert_eq!(need_for(u64::MAX, 2), u64::MAX, "never wraps");
    }

    #[test]
    fn a_batch_stays_under_the_rows_the_network_relays() {
        // A mint is a commit and one reveal; a batch chained through the commits' change: 2 × BATCH in a row.
        assert!(2 * BATCH < crate::chainlimit::LIMIT, "{} transactions in a row", 2 * BATCH);
        assert_eq!(BATCH, 12);
    }

    #[test]
    fn outpoints_read_back() {
        let op = OutPoint { txid: arcade_chain::Hash256::from_hex(&"ab".repeat(32)).unwrap(), vout: 7 };
        assert_eq!(op_of(&op_str(&op)), Some(op));
        assert_eq!(op_of("nope"), None);
    }

    /// A batch as the job builds it, with the Dogecoin writer itself: 12 mints from one split-off coin, each commit
    /// spending exactly the change of the one before (and nothing else), every mint a commit and one reveal (24
    /// transactions in a row), and what is left the job's coin for the next batch. The quote covers what each takes.
    #[test]
    fn twelve_mints_chain_from_the_jobs_coin_alone() {
        use arcade_wallet::secp256k1::{PublicKey, SecretKey, SECP256K1};
        let p = crate::chains::find("doge").unwrap();
        let sk = SecretKey::from_slice(&[7u8; 32]).unwrap();
        let own = crate::swaps::p2pkh_of(&PublicKey::from_secret_key(SECP256K1, &sk));
        let body = br#"{"p":"drc-20","op":"mint","tick":"billy","amt":"1000"}"#;
        let ctype = "text/plain;charset=utf-8";
        let fp = crate::coinsend::fee_policy(p);
        let per_kb = fp.fallback_per_kb.max(fp.floor_per_kb);
        let q = crate::doginals::quote(p, ctype, body, &crate::doginals::Extra::default()).unwrap();
        let each = q["total"].as_u64().unwrap();
        let need = need_for(each, BATCH);
        let mut coin = Utxo { outpoint: OutPoint { txid: arcade_chain::Hash256::from_hex(&"11".repeat(32)).unwrap(), vout: 0 }, value: need, script: own.clone() };
        let mut txs = 0;
        for i in 0..BATCH {
            let g = arcade_wallet::ordwrite::doginal_paying(p, &sk, &[sk], &[coin.clone()], &own, ctype, body, &own, crate::swaps::POSTAGE, None, per_kb, fp.dust, 0).unwrap();
            assert_eq!(g.commit.inputs.len(), 1, "mint {i}: one coin in");
            assert_eq!(g.commit.inputs[0].prevout, coin.outpoint, "mint {i}: the job's coin, nothing else");
            assert_eq!(g.reveals.len(), 1, "a DRC-20 mint is one reveal");
            txs += 1 + g.reveals.len();
            let spent: u64 = coin.value - g.commit.outputs.iter().enumerate().skip(1).filter(|(_, o)| o.script_pubkey == own).map(|(_, o)| o.value).sum::<u64>();
            assert!(spent <= each, "mint {i} took {spent}, quoted {each}");
            let (v, out) = g.commit.outputs.iter().enumerate().skip(1).find(|(_, o)| o.script_pubkey == own).expect("change back to the job's address");
            coin = Utxo { outpoint: OutPoint { txid: g.commit.txid, vout: v as u32 }, value: out.value, script: own.clone() };
        }
        assert_eq!(txs, 2 * BATCH);
        assert!(txs < crate::chainlimit::LIMIT);
        assert!(coin.value >= each, "after 12 mints the coin still pays one more (the margin): {} left, {each} a mint", coin.value);
    }

    #[test]
    fn only_running_jobs_hold_their_coin() {
        for (s, a) in [("split", true), ("mint", true), ("wait", true), ("done", false), ("stopped", false), ("failed", false)] {
            assert_eq!(active(&json!({"state": s})), a, "{s}");
        }
    }
}
