//! The Explorer's CashTokens reads (Bitcoin Cash; arcade_ledger::cashtokens, the `cashtokens` index):
//!
//! - `explorer.cashtokens {chain?, q?, offset?, n?}`: categories newest first (q: one by its id);
//! - `explorer.cashtoken {chain?, category_id}`: one category, its figures;
//! - `explorer.cashtoken_holders | _nfts | _activity {chain?, category_id, offset?, n?}`: its holders (addresses), its
//!   unspent NFTs (capability, commitment, holder), its transactions newest first.
//!
//! And the parts other reads show: a token on each output and input of a transaction (read from the script itself,
//! no index needed), an address's token-aware address and holdings, the overview's count.

use super::{tip, Ctx, R};
use arcade_chain::cashtoken;
use arcade_ledger::cashtokens as ct;
use serde_json::{json, Value};

fn page(req: &Value, def: u64, most: u64) -> (usize, usize) {
    let off = req["offset"].as_u64().unwrap_or(0).min(ct::MAX_OFFSET as u64) as usize;
    let n = req["n"].as_u64().unwrap_or(def).clamp(1, most) as usize;
    (off, n)
}

fn category(req: &Value) -> Result<[u8; 32], String> {
    let q = req["category_id"].as_str().or(req["id"].as_str()).unwrap_or("");
    ct::parse_cat(q).ok_or_else(|| format!("give a category_id (64 hex characters, as a txid){}", if q.is_empty() { String::new() } else { format!(": {q} is not one") }))
}

pub(super) fn read(x: &Ctx, cmd: &str, req: &Value) -> R {
    let (db, c) = (&x.node.chain, x.c());
    let indexed_to = db.indexed_to(c, ct::INDEX).ok().flatten();
    match cmd {
        "explorer.cashtokens" => {
            let (off, n) = page(req, 25, 100);
            let total = ct::count(db, c);
            let items: Vec<Value> = match req["q"].as_str().map(str::trim).filter(|q| !q.is_empty()) {
                Some(q) => ct::parse_cat(q).and_then(|cat| Some(ct::entry_json(&cat, &ct::entry(db, c, &cat)?))).into_iter().collect(),
                None => ct::list(db, c, off, n),
            };
            let [_, outputs, burned_outputs, big] = ct::counters(db, c);
            Ok(json!({"total": total, "offset": off, "items": items, "tip": tip(x), "indexed_to": indexed_to, "start": x.p.index_start,
                      "outputs": outputs, "burned_outputs": burned_outputs, "big_commitments": big}))
        }
        "explorer.cashtoken" => {
            let cat = category(req)?;
            let e = ct::entry(db, c, &cat).ok_or_else(|| format!("no category {} on {}", ct::cat_hex(&cat), x.p.name))?;
            let mut v = ct::entry_json(&cat, &e);
            v["indexed_to"] = json!(indexed_to);
            v["genesis_time"] = json!(super::block_time(x, e.height as u64));
            Ok(v)
        }
        "explorer.cashtoken_holders" => {
            let cat = category(req)?;
            let (off, n) = page(req, 25, 500);
            let total = ct::entry(db, c, &cat).map(|e| e.holders).unwrap_or(0);
            let items: Vec<Value> = ct::holders(db, x.p, &cat, off, n).into_iter().map(|mut h| {
                if let Some(a) = h["address"].as_str().map(String::from) {
                    h["tag"] = json!(super::tag_of(x, &a));
                }
                h
            }).collect();
            Ok(json!({"category_id": ct::cat_hex(&cat), "total": total, "offset": off, "n": n, "items": items}))
        }
        "explorer.cashtoken_nfts" => {
            let cat = category(req)?;
            let (off, n) = page(req, 25, 500);
            let total = ct::entry(db, c, &cat).map(|e| e.nft_live).unwrap_or(0);
            Ok(json!({"category_id": ct::cat_hex(&cat), "total": total, "offset": off, "n": n, "items": ct::nfts(db, x.p, &cat, off, n)}))
        }
        "explorer.cashtoken_activity" => {
            let cat = category(req)?;
            let (off, n) = page(req, 25, 200);
            let total = ct::entry(db, c, &cat).map(|e| e.txs).unwrap_or(0);
            let items: Vec<Value> = ct::activity(db, c, &cat, off, n).into_iter().map(|mut a| {
                a["time"] = json!(a["height"].as_u64().and_then(|h| super::block_time(x, h)));
                a
            }).collect();
            Ok(json!({"category_id": ct::cat_hex(&cat), "total": total, "offset": off, "n": n, "items": items}))
        }
        _ => Err(format!("unknown command {cmd}")),
    }
}

/// The overview: how many categories, and the newest few.
pub(super) fn summary(x: &Ctx, v: &mut Value) {
    v["cashtokens"] = json!(ct::count(&x.node.chain, x.c()));
    v["cashtoken_rows"] = json!(ct::list(&x.node.chain, x.c(), 0, 6));
}

/// An address page on a Bitcoin Cash chain: its token-aware form, and with the index what it holds.
pub(super) fn address(x: &Ctx, script: &[u8], v: &mut Value) {
    v["token_address"] = json!(ct::token_address(x.p, script));
    if x.has("cashtokens") {
        v["cashtokens"] = json!(ct::holdings(&x.node.chain, x.p, &[script.to_vec()]));
        v["cashtokens_indexed_to"] = json!(x.node.chain.indexed_to(x.c(), ct::INDEX).ok().flatten());
    }
}

/// A transaction's output (or an input's coin): the token its script carries, and whether its locking script after
/// the prefix is an OP_RETURN (a token sent there is burned).
pub(super) fn output(script: &[u8], o: &mut Value) {
    if let Some(t) = cashtoken::token(script) {
        o["token"] = ct::token_json(&t);
        if cashtoken::locking(script).first() == Some(&0x6a) {
            o["op_return"] = json!(true);
            o["token_burned"] = json!(true);
        }
    }
}
