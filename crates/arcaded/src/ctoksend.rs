//! CashTokens from this arcade's wallet (Bitcoin Cash: `bch`, `bchtest`): what it holds (`cashtokens.balances`), a
//! send of fungible tokens or an NFT (`cashtokens.send`), and a new category (`cashtokens.genesis`).
//!
//! From the wallet's key 0 (as dunes.send: crate::dunesend), on a Bitcoin Cash chain kept here. The token coins are
//! read from the chain's own coins (arcade_chaindb `token_coins_for_script`), so a send needs no index. The plan is
//! arcade_wallet::cashtok's: the coins of the category first, the recipients' outputs, every token not sent back to
//! the wallet (fungible change on one output, each NFT on its own), dust per Bitcoin Cash Node with the token prefix.
//! Plain coins pay the fee and take the BCH change (crate::swaps::coins never offers a token coin).
//!
//! Before anything is signed for sending it is checked three ways: the chain's own token rules
//! (arcade_chain::bch::check_tokens, at the next block), the wallet's signature check (the FORKID digest with each
//! token coin's prefix: arcade_wallet::verify), and that it burns nothing but what was asked (`allow_burn`).

use crate::node::Node;
use crate::swaps::{build, coins, p2pkh_of, pool_spender, wallet_key};
use arcade_chain::cashtoken::{self, Token};
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, OutPoint};
use arcade_ledger::cashtokens as ct;
use arcade_wallet::cashtok::{self, Give, Recipient, TokenCoin};
use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn chain(node: &Node, req: &Value) -> Result<&'static ChainParams, String> {
    let key = req["chain"].as_str().unwrap_or("bchtest");
    let p = crate::chains::find(key).ok_or_else(|| format!("unknown chain {key}"))?;
    usable(node, p)?;
    Ok(p)
}

/// The Bitcoin Cash upgrade heights of `p` (a made-up test chain: every upgrade from block 0).
fn upgrades(p: &ChainParams) -> Result<arcade_chain::bch::Upgrades, String> {
    #[cfg(test)]
    if p.net == "ctoktest" {
        return Ok(arcade_chain::bch::Upgrades { ctor: 0, tokens: 0, may2026: 0 });
    }
    arcade_chain::bch::upgrades(p.key).ok_or_else(|| format!("{} is not a Bitcoin Cash network", p.name))
}

fn usable(node: &Node, p: &'static ChainParams) -> Result<(), String> {
    if !p.format.cash {
        return Err(format!("CashTokens are Bitcoin Cash's; {} has none", p.name));
    }
    if crate::borrow::is_borrowed(p.key) || !crate::chains::kept(node, p) {
        return Err(format!("CashTokens are sent and read from a {} kept here (add it in Chains & Coins)", p.name));
    }
    Ok(())
}

/// The plain coins that may pay a fee: crate::swaps::coins, and none holding a token whatever the path that found
/// them (a token coin spent as a plain one would sign the wrong digest and burn its tokens).
fn fee_coins(node: &Node, p: &'static ChainParams, pk: &arcade_wallet::secp256k1::PublicKey) -> Vec<Utxo> {
    coins(node, p, pk)
        .into_iter()
        .filter(|u| cashtoken::token(&u.script).is_none())
        .filter(|u| !node.chain.coin(p, &u.outpoint).ok().flatten().is_some_and(|c| c.script.first() == Some(&cashtoken::PREFIX)))
        .collect()
}

/// This wallet's token coins on `p` (key 0's key-hash address), none spent by a transaction waiting in the pool.
fn token_coins(node: &Node, p: &'static ChainParams, own: &[u8]) -> Result<Vec<(TokenCoin, u32)>, String> {
    let frozen = crate::coinctl::frozen(node, p);
    // A token-prefixed coin made before tokens were on can never be spent (bad-txns-vin-token-created-pre-activation).
    let from = upgrades(p)?.tokens;
    Ok(node
        .chain
        .token_coins_for_script(p, own)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(op, _, height, _)| *height >= from && pool_spender(node, p, op).is_none() && !frozen.contains(op))
        .filter_map(|(op, value, height, script)| Some((TokenCoin::of(Utxo { outpoint: op, value, script })?, height)))
        .collect())
}

fn coin_text(op: &OutPoint) -> String {
    format!("{}:{}", op.txid.to_hex(), op.vout)
}

fn parse_coin(s: &str) -> Option<OutPoint> {
    let (t, v) = s.trim().split_once(':')?;
    Some(OutPoint { txid: Hash256::from_hex(t).ok()?, vout: v.parse().ok()? })
}

/// `cashtokens.balances {chain?}`: this wallet's tokens per category (fungible amount, its NFTs, coins), the address
/// to be paid tokens at (token-aware CashAddr) and the plain one.
pub fn balances(node: &Node, req: &Value) -> Result<Value, String> {
    balances_on(node, chain(node, req)?)
}

pub fn balances_on(node: &Node, p: &'static ChainParams) -> Result<Value, String> {
    usable(node, p)?;
    let (_, pk) = wallet_key(node, p)?;
    let own = p2pkh_of(&pk);
    let mut per: BTreeMap<[u8; 32], (i128, Vec<Value>, u64)> = BTreeMap::new();
    for (c, height) in token_coins(node, p, &own)? {
        let x = per.entry(c.token.category).or_default();
        x.0 += c.token.amount as i128;
        x.2 += 1;
        if c.token.has_nft() {
            x.1.push(json!({"coin": coin_text(&c.utxo.outpoint), "capability": ct::capability_name(c.token.capability()), "commitment": hex::encode(&c.token.commitment), "height": height}));
        }
    }
    let indexed = node.chain.indexers_for(p.chain_no).contains(&ct::INDEX);
    let tokens: Vec<Value> = per
        .into_iter()
        .map(|(cat, (ft, nfts, n))| {
            let e = indexed.then(|| ct::entry(&node.chain, p.chain_no, &cat)).flatten();
            json!({"category": ct::cat_hex(&cat), "amount": ft.to_string(), "nfts": nfts, "coins": n,
                   "ft_minted": e.as_ref().map(|e| e.ft_minted.to_string()), "genesis_height": e.as_ref().map(|e| e.height)})
        })
        .collect();
    Ok(json!({"chain": p.key, "address": arcade_ledger::address::address_of(&own, p), "token_address": ct::token_address(p, &own), "tokens": tokens}))
}

/// One recipient of a send, as asked: {to, amount} (fungible) or {to, commitment, nft_coin?} (an NFT); to "burn" with
/// allow_burn destroys it.
fn recipient(node: &Node, p: &'static ChainParams, r: &Value, cautions: &mut Vec<String>) -> Result<Recipient, String> {
    let to = r["to"].as_str().map(str::trim).unwrap_or("");
    let give = if let Some(c) = r["commitment"].as_str().or(r["nft_coin"].as_str().map(|_| "")) {
        let commitment = hex::decode(c.trim()).map_err(|_| "commitment is hex (none: empty)".to_string())?;
        let coin = match r["nft_coin"].as_str() {
            Some(s) => Some(parse_coin(s).ok_or("nft_coin is txid:vout")?),
            None => None,
        };
        Give::Nft { commitment, coin }
    } else {
        let a = r["amount"].as_str().map(String::from).or_else(|| r["amount"].as_u64().map(|x| x.to_string())).ok_or("each recipient needs an amount (fungible tokens) or a commitment (an NFT)")?;
        Give::Fungible(a.trim().parse::<i64>().map_err(|_| format!("{a} is not a whole number of tokens"))?)
    };
    if to.eq_ignore_ascii_case("burn") {
        return Ok(Recipient::burn(give));
    }
    if to.is_empty() {
        return Err("each recipient needs to (an address), or to: \"burn\" with allow_burn".into());
    }
    let addr = crate::coinsend::inscribe_to(node, p, to)?;
    let locking = crate::coinsend::pay_script(p, &addr)?;
    if !ct::is_token_address(p, &addr) {
        cautions.push(format!("{addr} is not a token-aware address (CashAddr z… / type 2 or 3): make sure its wallet holds CashTokens"));
    }
    Ok(Recipient { locking, give })
}

/// `cashtokens.send {category_id, to, amount | commitment, nft_coin?, recipients?, allow_burn?, chain?, send?, client_ref?}`.
pub fn send(node: &Node, req: &Value) -> Result<Value, String> {
    send_on(node, chain(node, req)?, req)
}

pub fn send_on(node: &Node, p: &'static ChainParams, req: &Value) -> Result<Value, String> {
    usable(node, p)?;
    let cat = req["category_id"].as_str().and_then(ct::parse_cat).ok_or("category_id required (64 hex characters, as a txid)")?;
    let mut cautions = Vec::new();
    let mut to = Vec::new();
    match req["recipients"].as_array() {
        Some(list) => {
            for r in list {
                to.push(recipient(node, p, r, &mut cautions)?);
            }
        }
        None => to.push(recipient(node, p, req, &mut cautions)?),
    }
    if to.len() > 20 {
        return Err("at most 20 recipients in one send".into());
    }
    let allow_burn = req["allow_burn"] == true;
    let (sk, pk) = wallet_key(node, p)?;
    let own = p2pkh_of(&pk);
    if to.iter().any(|r| r.locking == own) {
        return Err("that is this wallet's own address".into());
    }
    let held = token_coins(node, p, &own)?;
    let heights: std::collections::HashMap<OutPoint, u32> = held.iter().map(|(c, h)| (c.utxo.outpoint, *h)).collect();
    let mine: Vec<TokenCoin> = held.into_iter().map(|x| x.0).collect();
    let plan = cashtok::plan_send(cat, &mine, &to, &own, allow_burn)?;
    let firsts: Vec<OutPoint> = plan.inputs.iter().map(|u| u.outpoint).collect();
    let fee_coins: Vec<Utxo> = fee_coins(node, p, &pk);
    let tx = build(node, p, &sk, plan.inputs.clone(), fee_coins.clone(), plan.outs.clone(), &own)?;
    if tx.inputs.iter().take(firsts.len()).map(|i| i.prevout).collect::<Vec<_>>() != firsts {
        return Err("the transaction built does not spend the token coins first: nothing sent".into());
    }
    let spent: Vec<Utxo> = tx
        .inputs
        .iter()
        .map(|i| plan.inputs.iter().chain(&fee_coins).find(|u| u.outpoint == i.prevout).cloned().ok_or("an input of no known coin"))
        .collect::<Result<_, _>>()?;
    check_built(node, p, &tx, &spent, &heights, (plan.burned_ft, plan.burned_nfts))?;
    let fee = spent.iter().map(|u| u.value).sum::<u64>().saturating_sub(tx.outputs.iter().map(|o| o.value).sum());
    let mut v = json!({
        "chain": p.key, "category_id": ct::cat_hex(&cat), "coins": firsts.iter().map(coin_text).collect::<Vec<_>>(),
        "outputs": tx.outputs.iter().map(|o| json!({"value": o.value, "address": arcade_ledger::address::address_of(&o.script_pubkey, p), "token": cashtoken::token(&o.script_pubkey).map(|t| ct::token_json(&t))})).collect::<Vec<_>>(),
        "change_ft": plan.change_ft.to_string(), "change_nfts": plan.change_nfts, "burned_ft": plan.burned_ft.to_string(), "burned_nfts": plan.burned_nfts,
        "fee": fee, "size": tx.raw.len(), "txid": tx.txid.to_hex(), "cautions": cautions,
    });
    if req["send"] == true {
        go(node, p, &tx, &mut v)?;
        let _ = node.app.event("wallet", &format!("sent CashTokens of {} on {} ({})", ct::cat_hex(&cat), p.name, v["txid"].as_str().unwrap_or("")));
    }
    Ok(v)
}

/// The checks a built token transaction passes before it may be sent: the chain's token rules at the next block, every
/// signature by the wallet's verifier, and no token burned but `burn` (fungible, NFTs) as asked.
fn check_built(node: &Node, p: &ChainParams, tx: &arcade_chain::Tx, spent: &[Utxo], heights: &std::collections::HashMap<OutPoint, u32>, burn: (i64, usize)) -> Result<(), String> {
    let up = upgrades(p)?;
    let next = node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height + 1).unwrap_or(0);
    let coins: Vec<arcade_chain::bch::SpentCoin> =
        spent.iter().map(|u| arcade_chain::bch::SpentCoin { script: &u.script, height: heights.get(&u.outpoint).copied().unwrap_or(next) }).collect();
    arcade_chain::bch::check_tokens(&up, next.max(up.tokens), tx, &coins).map_err(|e| format!("the transaction built breaks a token rule ({e}): nothing sent"))?;
    arcade_wallet::verify::all(p, tx, spent).map_err(|(i, e)| format!("input {i} doesn't verify ({e:?}): nothing sent"))?;
    let outs: Vec<arcade_wallet::tx::TxOutSpec> = tx.outputs.iter().map(|o| arcade_wallet::tx::TxOutSpec { value: o.value, script: o.script_pubkey.clone() }).collect();
    if cashtok::burned(spent, &outs) != burn {
        return Err("the transaction built would burn tokens not asked to: nothing sent".into());
    }
    Ok(())
}

fn go(node: &Node, p: &ChainParams, tx: &arcade_chain::Tx, v: &mut Value) -> Result<(), String> {
    // Signed: its receipt is written before it goes out (crate::receipts), as every send's.
    crate::receipts::signed(node, p.key, &tx.txid);
    v["txid"] = json!(crate::swaps::send(node, p, tx)?);
    v["sent"] = json!(true);
    Ok(())
}

/// `cashtokens.genesis {amount?, capability?, commitment?, chain?, send?, client_ref?}`: a new category made by this
/// wallet: `amount` fungible tokens (the whole supply: none can be made later) and, with `capability` (none, mutable,
/// minting), one NFT, on one output to this wallet. Its first input is a plain coin of the wallet at output 0 of its
/// transaction (the category is that txid); with none, send yourself a little first (wallet.send pays at output 0).
pub fn genesis(node: &Node, req: &Value) -> Result<Value, String> {
    genesis_on(node, chain(node, req)?, req)
}

pub fn genesis_on(node: &Node, p: &'static ChainParams, req: &Value) -> Result<Value, String> {
    usable(node, p)?;
    let up = upgrades(p)?;
    let (sk, pk) = wallet_key(node, p)?;
    let own = p2pkh_of(&pk);
    let ft: i64 = match &req["amount"] {
        Value::Null => 0,
        a => a.as_str().map(String::from).or_else(|| a.as_u64().map(|x| x.to_string())).unwrap_or_default().trim().parse().map_err(|_| "amount is a whole number of tokens")?,
    };
    let nft = match req["capability"].as_str() {
        None => None,
        Some(c) => {
            let cap = match c {
                "none" => 0,
                "mutable" => cashtoken::MUTABLE,
                "minting" => cashtoken::MINTING,
                _ => return Err("capability is none, mutable or minting".into()),
            };
            let commitment = hex::decode(req["commitment"].as_str().unwrap_or("").trim()).map_err(|_| "commitment is hex")?;
            Some((cap, commitment))
        }
    };
    let next = node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height + 1).unwrap_or(0);
    let most = if next >= up.may2026 { cashtoken::MAX_COMMITMENT_2026 } else { cashtoken::MAX_COMMITMENT_2023 };
    let plain = fee_coins(node, p, &pk);
    let parent = plain.iter().filter(|u| u.outpoint.vout == 0).max_by_key(|u| u.value).cloned()
        .ok_or("no coin of this wallet is at output 0 of its transaction: send yourself a little BCH first (its payment is output 0), then make the token from it")?;
    let (t, out): (Token, _) = cashtok::genesis(&parent, ft, nft, &own, most)?;
    let rest: Vec<Utxo> = plain.into_iter().filter(|u| u.outpoint != parent.outpoint).collect();
    let tx = build(node, p, &sk, vec![parent.clone()], rest.clone(), vec![out], &own)?;
    if tx.inputs.first().map(|i| i.prevout) != Some(parent.outpoint) {
        return Err("the transaction built doesn't spend the category's coin first: nothing sent".into());
    }
    let spent: Vec<Utxo> = tx.inputs.iter().map(|i| std::iter::once(&parent).chain(&rest).find(|u| u.outpoint == i.prevout).cloned().ok_or("an input of no known coin")).collect::<Result<_, _>>()?;
    check_built(node, p, &tx, &spent, &Default::default(), (0, 0))?;
    let fee = spent.iter().map(|u| u.value).sum::<u64>().saturating_sub(tx.outputs.iter().map(|o| o.value).sum());
    let mut v = json!({"chain": p.key, "category_id": ct::cat_hex(&t.category), "token": ct::token_json(&t), "fee": fee, "size": tx.raw.len(), "txid": tx.txid.to_hex(),
                       "to": ct::token_address(p, &own)});
    if req["send"] == true {
        go(node, p, &tx, &mut v)?;
        let _ = node.app.event("wallet", &format!("made CashTokens category {} on {}", ct::cat_hex(&t.category), p.name));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sitesvc::tests::{block, p2pkh, setup_with, tx, T};

    /// A wallet on a made-up Bitcoin Cash chain (every upgrade from block 0) holding, at key 0's address: 0.05 coin
    /// at output 0 of its funding transaction (the home chain's fee rate pays here), 1,000 fungible tokens of a category, a minting NFT of it, 0.1 coin.
    fn wallet_with_tokens() -> (T, &'static ChainParams, [u8; 32], arcade_chain::Tx, Vec<u8>) {
        let t = setup_with(|p| {
            p.format = arcade_chain::Format::BITCOIN_CASH;
            p.net = "ctoktest";
            p.key = "bchtest"; // its fee policy and CashAddr
            p.block_rules = None;
        });
        let (node, p) = (&t.node, t.p);
        node.app.create_wallet(Some("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about")).unwrap();
        let (_, pk) = wallet_key(node, p).unwrap();
        let own = p2pkh_of(&pk);
        let cat = [7u8; 32];
        let t1 = |bitfield, amount| cashtoken::wrap(&Token { category: cat, bitfield, commitment: vec![], amount }, &own);
        let fund = tx(&[(t.spend.txid, 0)], &[(5_000_000, own.clone()), (1_000, t1(0x10, 1000)), (1_000, t1(0x22, 0)), (10_000_000, own.clone())], 0);
        let tip = node.chain.tip(p.chain_no).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, p2pkh(3))], 4), fund.clone()], 4)]).unwrap();
        (t, p, cat, fund, own)
    }

    fn to(p: &ChainParams) -> String {
        arcade_ledger::address::address_of(&p2pkh(9), p).unwrap()
    }

    #[test]
    fn balances_read_the_wallets_token_coins() {
        let (t, p, cat, _, _) = wallet_with_tokens();
        let b = balances_on(&t.node, p).unwrap();
        assert_eq!(b["tokens"].as_array().unwrap().len(), 1);
        assert_eq!(b["tokens"][0]["category"], ct::cat_hex(&cat));
        assert_eq!((b["tokens"][0]["amount"].as_str(), b["tokens"][0]["coins"].as_u64()), (Some("1000"), Some(2)));
        assert_eq!(b["tokens"][0]["nfts"][0]["capability"], "minting");
        // Plain sends never see the token coins: only the two plain ones pay.
        let (_, pk) = wallet_key(&t.node, p).unwrap();
        let mut plain: Vec<u64> = fee_coins(&t.node, p, &pk).iter().map(|u| u.value).collect();
        plain.sort();
        assert_eq!(plain, vec![5_000_000, 10_000_000]);
    }

    /// A fungible send keeps its change, an NFT goes alone, plain coins pay the fee, a burn needs allow_burn; each built
    /// one passes the token rules and the signature check before it is shown.
    #[test]
    fn token_sends_keep_change_pay_fees_in_bch_and_never_burn_unasked() {
        let (t, p, cat, fund, own) = wallet_with_tokens();
        let node = &t.node;
        let c = ct::cat_hex(&cat);
        let v = send_on(node, p, &json!({"category_id": c, "to": to(p), "amount": "400"})).unwrap();
        assert_eq!(v["coins"], json!([format!("{}:1", fund.txid.to_hex())]));
        let outs = v["outputs"].as_array().unwrap();
        assert_eq!(outs[0]["token"]["amount"], "400");
        assert_eq!(outs[1]["token"]["amount"], "600", "the rest back to the wallet");
        assert!(outs[2]["token"].is_null() && outs.len() == 3, "BCH change last, no token on it");
        assert_eq!((v["change_ft"].as_str(), v["burned_ft"].as_str()), (Some("600"), Some("0")));
        assert!(v["fee"].as_u64().unwrap() > 0 && v["sent"].is_null());
        assert_eq!(v["cautions"].as_array().unwrap().len(), 1, "a Base58 address isn't token-aware");
        // The minting NFT, alone.
        let v = send_on(node, p, &json!({"category_id": c, "to": to(p), "commitment": ""})).unwrap();
        assert!(v["outputs"][0]["token"]["nft"]["capability"] == "minting" && v["outputs"][0]["token"]["amount"] == "0");
        // Refused: more than held, another category, to itself, a burn without allow_burn.
        assert!(send_on(node, p, &json!({"category_id": c, "to": to(p), "amount": "1001"})).unwrap_err().contains("holds 1000"));
        assert!(send_on(node, p, &json!({"category_id": "11".repeat(32), "to": to(p), "amount": "1"})).is_err());
        let me = arcade_ledger::address::address_of(&own, p).unwrap();
        assert!(send_on(node, p, &json!({"category_id": c, "to": me, "amount": "1"})).unwrap_err().contains("own address"));
        assert!(send_on(node, p, &json!({"category_id": c, "to": "burn", "amount": "100"})).unwrap_err().contains("allow_burn"));
        let v = send_on(node, p, &json!({"category_id": c, "to": "burn", "amount": "100", "allow_burn": true})).unwrap();
        assert_eq!((v["burned_ft"].as_str(), v["change_ft"].as_str()), (Some("100"), Some("900")));
        // Several recipients at once.
        let v = send_on(node, p, &json!({"category_id": c, "recipients": [{"to": to(p), "amount": "10"}, {"to": to(p), "commitment": ""}]})).unwrap();
        assert_eq!(v["coins"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_genesis_spends_the_wallets_output_zero() {
        let (t, p, _, fund, _) = wallet_with_tokens();
        let v = genesis_on(&t.node, p, &json!({"amount": "21000000", "capability": "minting"})).unwrap();
        assert_eq!(v["category_id"], fund.txid.to_hex(), "the category is the txid whose output 0 it spends");
        assert_eq!((v["token"]["amount"].as_str(), v["token"]["nft"]["capability"].as_str()), (Some("21000000"), Some("minting")));
        assert!(genesis_on(&t.node, p, &json!({})).is_err(), "neither fungible tokens nor an NFT");
        assert!(genesis_on(&t.node, p, &json!({"capability": "owner"})).is_err());
    }
}
