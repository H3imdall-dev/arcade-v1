//! Token mint jobs (DRC-20 on Dogecoin, and the other Doginals token protocols): N mints of one body from one coin
//! split off for the job, so the rest of the wallet stays free while they go out.
//!
//! `ord.mint_job` sends one transaction to this wallet's own address paying what the whole job needs (each mint's
//! postage and fees, from the inscriber's own quote, and a margin): that coin is the job's. It is held (crate::coinctl
//! counts it frozen, so no other send, inscription or dune spends it) until the job is done, stopped or failed. Once
//! a block holds it, the mints go out in batches of [`BATCH`]: each mint (a commit and its one reveal,
//! crate::doginals) spends the coin, and its commit's change is the coin the next mint spends, so a batch of 12 is 24
//! transactions in a row, under the 25 the network relays (crate::chainlimit). Then the job waits for a block to hold
//! its latest change and sends the next batch from it. What is left when the job ends is a plain coin of the wallet.
//!
//! A mint counts as out only once its commit is out (the inscriber's `sent` ≥ 1): until then the job's coin stays
//! where it was, and the next pass asks the inscriber again with the same nonce, which sends the same signed commit
//! (never a second one). The job is written down after every mint, so a restart carries on where it was.
//!
//! Stop (and a failure): nothing more goes out. The mint the job is on, when nothing of it is out yet, is stopped in
//! the inscriber too (so its background pass never sends it); mints already out finish. Then the job's coin (its
//! latest change) is the wallet's again. A job fails on a refusal for good, a coin gone, a fee past its margin,
//! transient errors that last [`GIVE_UP_SECS`], or a split no pool or block holds [`SPLIT_LOST_SECS`] after it went
//! out (sent once more halfway); its card says why.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_chain::{OutPoint, Tx};
use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const JOB: &str = "mintj:";
/// The coins running jobs hold, per chain: `{job id: "txid:vout"}`, written with every save (so a send's coin pick
/// reads one small record, not every job ever made).
const HELD: &str = "mintjh:";
/// Mints in a row before the job waits for a block: 12 mints are 24 transactions, under the 25 relayed in a row.
pub const BATCH: usize = 12;
/// The most mints one job makes.
pub const MOST: usize = 10_000;
/// How long a mint's transient errors (a relay down, a timeout) are tried again before the job fails.
pub const GIVE_UP_SECS: u64 = 30 * 60;
/// How long after the split went out the job waits for a pool or a block to hold it (sending it once more halfway).
pub const SPLIT_LOST_SECS: u64 = 20 * 60;
/// How long a failed job's card stays under Current jobs.
const FAILED_SHOWN_SECS: u64 = 6 * 3600;

static GATE: Mutex<()> = Mutex::new(());

fn get(node: &Node, id: &str) -> Option<Value> {
    node.app.store.read(|r| r.get(arcade_app::META, format!("{JOB}{id}").as_bytes())).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok())
}

fn held_map(node: &Node, chain: &str) -> serde_json::Map<String, Value> {
    node.app.store.read(|r| r.get(arcade_app::META, format!("{HELD}{chain}").as_bytes())).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

/// The job written down, and with it the coins its chain's running jobs hold.
fn save(node: &Node, j: &Value) -> Result<(), String> {
    let id = j["id"].as_str().unwrap_or("").to_string();
    let chain = j["chain"].as_str().unwrap_or("").to_string();
    let mut held = held_map(node, &chain);
    match j["coin"].as_str().filter(|_| active(j)) {
        Some(c) => held.insert(id.clone(), json!(c)),
        None => held.remove(&id),
    };
    let held = Value::Object(held).to_string();
    node.app
        .store
        .write(|w| {
            w.put(arcade_app::META, format!("{JOB}{id}").as_bytes(), j.to_string().as_bytes())?;
            w.put(arcade_app::META, format!("{HELD}{chain}").as_bytes(), held.as_bytes())
        })
        .map_err(|e| format!("the mint job couldn't be written down: {e}"))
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
    held_map(node, p.key).values().filter_map(|v| v.as_str().and_then(op_of)).collect()
}

/// The held-coins records made again from the jobs themselves (at start: jobs written before they were kept).
fn reindex(node: &Node) {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut by: std::collections::BTreeMap<String, serde_json::Map<String, Value>> = std::collections::BTreeMap::new();
    for j in all(node) {
        let m = by.entry(j["chain"].as_str().unwrap_or("").to_string()).or_default();
        if let Some(c) = j["coin"].as_str().filter(|_| active(&j)) {
            m.insert(j["id"].as_str().unwrap_or("").to_string(), json!(c));
        }
    }
    let _ = node.app.store.write(|w| {
        for (chain, m) in &by {
            w.put(arcade_app::META, format!("{HELD}{chain}").as_bytes(), Value::Object(m.clone()).to_string().as_bytes())?;
        }
        Ok(())
    });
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
    one_reveal(&q)?;
    let each = q["total"].as_u64().ok_or("the mint couldn't be priced")?;
    let need = need_for(each, tos.len());
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let (addr, script) = own(node, p)?;
    // The split: a plain send to this wallet's own address (its coins as every send picks them: never one holding an
    // inscription, tokens or dunes, nor a frozen one or another job's).
    let sent = crate::coinsend::send(node, Some(p.key), &addr, need, None, None, false, true, &[])?;
    let hx = sent["hex"].as_str().unwrap_or("").to_string();
    let raw = hex::decode(&hx).map_err(|e| e.to_string())?;
    let tx = Tx::parse_with(&raw, &p.format).map_err(|e| format!("the split: {e}"))?;
    let vout = tx.outputs.iter().position(|o| o.script_pubkey == script && o.value == need).ok_or("the split doesn't pay the job's coin")?;
    let id = format!("{}-{}", p.key, &tx.txid.to_hex()[..16]);
    let now = arcade_app::now();
    let j = json!({
        "id": id, "chain": p.key, "content_type": ctype, "body": hex::encode(body), "to": resolved, "count": resolved.len(),
        "name": name.map(|n| n.chars().take(120).collect::<String>()), "each": each, "need": need, "split": tx.txid.to_hex(),
        "split_hex": hx, "split_at": now, "coin": op_str(&OutPoint { txid: tx.txid, vout: vout as u32 }), "coin_value": need,
        "started": 0, "batch": 0, "ids": [], "confirmed": 0, "state": "split", "at": now, "error": Value::Null,
    });
    save(node, &j)?;
    Ok(view(&j))
}

/// Review of PR 154: a batch is 2 × BATCH transactions in a row only when each mint is a commit and one reveal.
fn one_reveal(q: &Value) -> Result<(), String> {
    let reveals = q["reveals"].as_u64().unwrap_or(0);
    if reveals != 1 {
        return Err(format!(
            "a mint job takes a body written in one reveal (this one needs {reveals}): {BATCH} of them would be more than the {} transactions a row may hold",
            crate::chainlimit::LIMIT
        ));
    }
    Ok(())
}

/// The job ends (stopped or failed): the mint it is on, when nothing of it is out yet, is stopped in the inscriber
/// too, so its background pass never sends it against a coin no longer held; then the coin is let go (`save`).
/// Mints already out finish. Under [`GATE`].
fn end(node: &Node, j: &mut Value, state: &str, error: Option<String>) -> Result<(), String> {
    if let Some(cur) = j["current"].as_str().map(str::to_string) {
        let nothing_out = crate::doginals::status(node, Some(&cur)).is_ok_and(|s| s["sent"].as_u64() == Some(0) && s["state"] != "stopped");
        if nothing_out {
            if let Err(e) = crate::doginals::cancel(node, &cur) {
                eprintln!("mint job {}: stopping its unsent mint {cur}: {e}", j["id"].as_str().unwrap_or(""));
            }
        }
        j["current"] = Value::Null;
    }
    j["state"] = json!(state);
    j["ended"] = json!(arcade_app::now());
    j["retrying"] = Value::Null;
    if let Some(e) = error {
        j["error"] = json!(e);
    }
    save(node, j)
}

/// `ord.mint_job_stop`: nothing more goes out; mints already out finish; its coin is the wallet's again.
pub fn stop(node: &Node, id: &str) -> Result<Value, String> {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut j = get(node, id).ok_or("no such mint job")?;
    if active(&j) {
        end(node, &mut j, "stopped", None)?;
    }
    Ok(view(&j))
}

/// `ord.mint_jobs`: this arcade's mint jobs (on `chain` when named), newest first.
pub fn list(node: &Node, chain: Option<&str>) -> Value {
    let jobs: Vec<Value> = all(node).iter().filter(|j| chain.is_none_or(|c| j["chain"] == c)).map(view).collect();
    json!({"jobs": jobs})
}

/// A job as the window shows it, read from the job alone (its count in blocks is kept by [`run`]'s pass).
fn view(j: &Value) -> Value {
    let (count, started, confirmed) = (j["count"].as_u64().unwrap_or(0), j["started"].as_u64().unwrap_or(0), j["confirmed"].as_u64().unwrap_or(0));
    let state = j["state"].as_str().unwrap_or("");
    let mut note = match state {
        "split" => "Splitting off this job's coin: the mints start once a block holds it.".to_string(),
        "mint" => format!("Sending mints: {started} of {count} out."),
        "wait" => format!("{started} of {count} out: the next {} go once a block holds this job's change.", count.saturating_sub(started).min(BATCH as u64)),
        "done" => format!("All {count} mints out; {confirmed} in blocks."),
        "stopped" => format!("Stopped after {started} of {count}: what was out finishes, the rest of its coin is the wallet's again."),
        "failed" => format!("Stopped after {started} of {count}: {}. The rest of its coin is the wallet's again.", j["error"].as_str().unwrap_or("").trim_end_matches('.')),
        _ => String::new(),
    };
    if let Some(r) = j["retrying"].as_str().filter(|_| active(j)) {
        note.push_str(&format!(" The last try didn't go through ({r}); trying again on its own."));
    }
    let shown = active(j) || (state == "failed" && j["ended"].as_u64().is_some_and(|e| arcade_app::now().saturating_sub(e) < FAILED_SHOWN_SECS));
    json!({
        "id": j["id"], "chain": j["chain"], "name": j["name"], "at": j["at"], "count": count, "started": started,
        "confirmed": confirmed, "state": state, "active": active(j), "shown": shown, "note": note, "need": j["need"], "each": j["each"],
        "coin": j["coin"], "split": j["split"], "ids": j["ids"], "current": j["current"], "error": j["error"], "retrying": j["retrying"],
    })
}

fn confirmed(node: &Node, p: &ChainParams, op: &OutPoint) -> bool {
    node.chain.coin(p, op).ok().flatten().is_some()
}

/// What one mint's answer from the inscriber means for the job.
#[derive(Debug, PartialEq)]
enum Turn {
    /// Its commit is out: the job's coin is now its change (none: the coin was used up).
    Out(Option<(String, u64)>),
    /// Nothing of it out yet: the row is full. The job waits for a block to hold its coin, then asks again.
    Row,
    /// Nothing of it out yet: a transient error. Asked again next pass (the same signed commit).
    Retry(String),
    /// It can never go: the job fails.
    Fail(String),
}

fn turn(answer: &Result<Value, String>) -> Turn {
    match answer {
        Ok(v) if v["sent"].as_u64().unwrap_or(0) >= 1 => Turn::Out(v["change"].as_str().zip(v["change_value"].as_u64()).map(|(c, n)| (c.to_string(), n))),
        Ok(v) if v["state"] == "retrying" => Turn::Retry(v["note"].as_str().unwrap_or("").to_string()),
        Ok(v) if v["state"] == "refused" || v["state"] == "stopped" => Turn::Fail(v["note"].as_str().unwrap_or("its mint was refused").to_string()),
        Ok(_) => Turn::Row,
        Err(e) if e.contains("waiting in a row") => Turn::Row,
        Err(e) if ["not enough", "insufficient", "too small", "short"].iter().any(|k| e.to_ascii_lowercase().contains(k)) => {
            Turn::Fail(format!("the job's coin no longer pays a mint (the fee rate rose past its margin: {e}); mint the rest again"))
        }
        Err(e) => Turn::Fail(e.clone()),
    }
}

/// One step of a running job: the split or the last change in a block lets the next batch go; a batch sends up to
/// [`BATCH`] mints, each from the change of the one before. Under [`GATE`].
fn step(node: &Node, mut j: Value) -> Result<(), String> {
    let p = crate::doginals::chain(node, j["chain"].as_str().unwrap_or(""))?;
    let Some(op) = j["coin"].as_str().and_then(op_of) else { return end(node, &mut j, "failed", Some("its coin isn't known".into())) };
    let now = arcade_app::now();
    match j["state"].as_str() {
        Some("split") if !confirmed(node, p, &op) => return split_check(node, p, &mut j, now),
        // A mint the row turned away (`current`, nothing of it out when asked) may have gone out since on the
        // inscriber's own pass, spending the coin before a block showed it unspent: ask for it again (same nonce,
        // same journal), so the job takes its change instead of waiting for that coin forever.
        Some("wait") if !confirmed(node, p, &op) && j["current"].is_null() => return Ok(()),
        Some("wait") if !confirmed(node, p, &op) => {}
        Some("split" | "wait") => {
            j["state"] = json!("mint");
            j["batch"] = json!(0);
            save(node, &j)?;
        }
        Some("mint") => {}
        _ => return Ok(()),
    }
    let (_, script) = own(node, p)?;
    let body = hex::decode(j["body"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
    let ctype = j["content_type"].as_str().unwrap_or("text/plain;charset=utf-8").to_string();
    let count = j["count"].as_u64().unwrap_or(0) as usize;
    loop {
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
        let Some(op) = j["coin"].as_str().and_then(op_of) else {
            return end(node, &mut j, "failed", Some(format!("the job's coin ran out after {started} of {count} mints (the fee rate rose past the margin); mint the rest again")));
        };
        let coin = Utxo { outpoint: op, value: j["coin_value"].as_u64().unwrap_or(0), script: script.clone() };
        let x = crate::doginals::Extra { nonce: Some(format!("mintjob:{}:{started}", j["id"].as_str().unwrap_or(""))), utxos: Some(vec![coin]), ..Default::default() };
        let to = j["to"][started].as_str().filter(|t| !t.is_empty()).map(str::to_string);
        let name = format!("{} ({} of {count})", j["name"].as_str().unwrap_or("Mint"), started + 1);
        let answer = crate::doginals::inscribe(node, p.key, &ctype, &body, to.as_deref(), Some(&name), &x);
        // The mint the job is on, out or not: a Stop stops it in the inscriber too while nothing of it is out.
        if let Some(id) = answer.as_ref().ok().and_then(|v| v["id"].as_str()) {
            j["current"] = json!(id);
        }
        match turn(&answer) {
            Turn::Out(change) => {
                let id = j["current"].take();
                if let Some(a) = j["ids"].as_array_mut() {
                    a.push(id);
                }
                j["started"] = json!(started + 1);
                j["batch"] = json!(batch + 1);
                j["retrying"] = Value::Null;
                j["retry_since"] = Value::Null;
                match change {
                    Some((c, v)) => {
                        j["coin"] = json!(c);
                        j["coin_value"] = json!(v);
                    }
                    // The last mint may use the coin up; an earlier one leaves the job without a coin (failed above).
                    None => j["coin"] = Value::Null,
                }
                save(node, &j)?;
            }
            Turn::Row => {
                j["state"] = json!("wait");
                j["retrying"] = Value::Null;
                j["retry_since"] = Value::Null;
                return save(node, &j);
            }
            Turn::Retry(e) => {
                let since = j["retry_since"].as_u64().unwrap_or(now);
                if now.saturating_sub(since) >= GIVE_UP_SECS {
                    return end(node, &mut j, "failed", Some(format!("its mint {} of {count} couldn't be sent for {} minutes ({e})", started + 1, GIVE_UP_SECS / 60)));
                }
                j["retry_since"] = json!(since);
                j["retrying"] = json!(e);
                return save(node, &j);
            }
            Turn::Fail(e) => return end(node, &mut j, "failed", Some(e)),
        }
    }
}

/// The split not in a block yet: still in a pool, it waits. In none: sent once more halfway through
/// [`SPLIT_LOST_SECS`]; still in none at the end (or refused for good), the job fails and holds nothing.
fn split_check(node: &Node, p: &'static ChainParams, j: &mut Value, now: u64) -> Result<(), String> {
    let at = j["split_at"].as_u64().unwrap_or_else(|| j["at"].as_u64().unwrap_or(now));
    let Some(tx) = j["split_hex"].as_str().and_then(|h| hex::decode(h).ok()).and_then(|r| Tx::parse_with(&r, &p.format).ok()) else { return Ok(()) };
    if crate::ownwait::where_is(node, p, &tx) != crate::ownwait::Where::Neither {
        return Ok(());
    }
    let age = now.saturating_sub(at);
    if age >= SPLIT_LOST_SECS {
        return end(node, j, "failed", Some(format!("its split was in no pool and no block {} minutes after it went out", SPLIT_LOST_SECS / 60)));
    }
    if age >= SPLIT_LOST_SECS / 2 && j["split_resent"] != true {
        j["split_resent"] = json!(true);
        if let Err(e) = crate::msgsvc::relay_tx(node, p, &tx) {
            if !crate::receipts::already_held(&e) {
                return end(node, j, "failed", Some(format!("its split was refused when sent again: {e}")));
            }
        }
        return save(node, j);
    }
    Ok(())
}

/// The count in blocks of each job running or ended lately, from one read of the inscriber's journal.
fn count_confirmed(node: &Node) {
    let now = arcade_app::now();
    let jobs: Vec<Value> = all(node)
        .into_iter()
        .filter(|j| j["confirmed"].as_u64().unwrap_or(0) < j["started"].as_u64().unwrap_or(0))
        .filter(|j| active(j) || j["ended"].as_u64().is_some_and(|e| now.saturating_sub(e) < 86_400))
        .collect();
    if jobs.is_empty() {
        return;
    }
    let done = crate::doginals::confirmed_ids(node);
    for j in jobs {
        let n = j["ids"].as_array().map(|a| a.iter().filter(|id| id.as_str().is_some_and(|s| done.contains(s))).count()).unwrap_or(0) as u64;
        if Some(n) != j["confirmed"].as_u64() {
            let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
            // Read again under the gate: the job may have moved meanwhile.
            if let Some(mut fresh) = get(node, j["id"].as_str().unwrap_or("")) {
                fresh["confirmed"] = json!(n);
                let _ = save(node, &fresh);
            }
        }
    }
}

/// The background pass: every running job's next step every 10 seconds, the counts in blocks every minute.
pub fn run(node: Arc<Node>) {
    reindex(&node);
    let mut tick: u64 = 0;
    loop {
        tick += 1;
        for _ in 0..10 {
            if crate::STOP_ASKED.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        if node.app.has_wallet().ok() != Some(true) {
            continue;
        }
        for j in all(&node).into_iter().filter(active) {
            let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
            // Read again under the gate: a Stop may have come in.
            let Some(j) = get(&node, j["id"].as_str().unwrap_or("")).filter(active) else { continue };
            if let Err(e) = step(&node, j.clone()) {
                eprintln!("mint job {}: {e}", j["id"].as_str().unwrap_or(""));
            }
        }
        if tick % 6 == 0 {
            count_confirmed(&node);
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
        assert!(one_reveal(&json!({"reveals": 1})).is_ok());
        assert!(one_reveal(&json!({"reveals": 2})).unwrap_err().contains("one reveal"), "36 in a row would never fit");
    }

    #[test]
    fn outpoints_read_back() {
        let op = OutPoint { txid: arcade_chain::Hash256::from_hex(&"ab".repeat(32)).unwrap(), vout: 7 };
        assert_eq!(op_of(&op_str(&op)), Some(op));
        assert_eq!(op_of("nope"), None);
    }

    /// Review of PR 154, 1 and 3: a mint counts as out only when the inscriber says its commit is out. A transient
    /// failure (saved for a retry, `sent: 0`) or a full row moves nothing; a refusal, a coin short of the fee, or any
    /// other error ends the job.
    #[test]
    fn a_mint_counts_only_once_its_commit_is_out() {
        let ok = |v: Value| -> Result<Value, String> { Ok(v) };
        assert_eq!(turn(&ok(json!({"sent": 1, "state": "waiting", "change": "aa:1", "change_value": 900}))), Turn::Out(Some(("aa:1".into(), 900))));
        assert_eq!(turn(&ok(json!({"sent": 2, "state": "sent"}))), Turn::Out(None), "the coin used up");
        assert_eq!(
            turn(&ok(json!({"sent": 0, "state": "retrying", "note": "relay timed out", "change": "aa:1", "change_value": 900}))),
            Turn::Retry("relay timed out".into()),
            "saved for a retry: the coin stays where it was"
        );
        assert_eq!(turn(&ok(json!({"sent": 0, "state": "waiting", "change": "aa:1", "change_value": 900}))), Turn::Row, "held back by the row: not out");
        assert!(matches!(turn(&ok(json!({"sent": 0, "state": "refused", "note": "dust"}))), Turn::Fail(_)));
        assert_eq!(turn(&Err("24 of this wallet's transactions are waiting in a row on Dogecoin; inscribe again after the next block".into())), Turn::Row);
        assert!(matches!(turn(&Err("transaction 1 of 2 was refused: bad-txns-inputs-missingorspent".into())), Turn::Fail(_)));
        assert!(matches!(turn(&Err("not enough coins: 0.5 DOGE free, 0.6 needed".into())), Turn::Fail(e) if e.contains("margin")));
    }

    #[test]
    fn only_running_jobs_hold_their_coin() {
        for (s, a) in [("split", true), ("mint", true), ("wait", true), ("done", false), ("stopped", false), ("failed", false)] {
            assert_eq!(active(&json!({"state": s})), a, "{s}");
        }
    }

    /// Review of PR 154, 4: what running jobs hold is one small record per chain, written with the job: a running
    /// job's coin is in it, and leaves it when the job moves on or ends. Every send leaves those coins alone.
    #[test]
    fn the_held_coins_follow_the_jobs() {
        let t = crate::sitesvc::tests::setup();
        let (node, p) = (&t.node, t.p);
        let a = format!("{}:0", "11".repeat(32));
        let b = format!("{}:1", "22".repeat(32));
        let mut j = json!({"id": "j1", "chain": p.key, "state": "split", "coin": a, "at": 1});
        save(node, &j).unwrap();
        save(node, &json!({"id": "j2", "chain": p.key, "state": "mint", "coin": b, "at": 2})).unwrap();
        let mut h: Vec<String> = held(node, p).iter().map(op_str).collect();
        h.sort();
        assert_eq!(h, vec![a.clone(), b.clone()]);
        j["coin"] = json!(format!("{}:3", "33".repeat(32)));
        save(node, &j).unwrap();
        assert!(!held(node, p).iter().any(|o| op_str(o) == a), "the spent coin is let go");
        j["state"] = json!("stopped");
        save(node, &j).unwrap();
        assert_eq!(held(node, p).iter().map(op_str).collect::<Vec<_>>(), vec![b.clone()], "a stopped job holds nothing");
        assert!(crate::coinctl::frozen(node, p).iter().any(|o| op_str(o) == b), "every send leaves it alone");
        // Made again from the jobs themselves: the same.
        node.app.store.write(|w| w.put(arcade_app::META, format!("{HELD}{}", p.key).as_bytes(), b"{}")).unwrap();
        assert!(held(node, p).is_empty());
        reindex(node);
        assert_eq!(held(node, p).iter().map(op_str).collect::<Vec<_>>(), vec![b]);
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
        assert!(one_reveal(&q).is_ok(), "a DRC-20 mint is one reveal: a job takes it");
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
}
