//! One transaction in a block here, checked as the chain's own nodes would: what a swap asks of the other side's lock
//! (see `BlockRules::enforced`).
//!
//! Every input's script is run by libbitcoinconsensus with the chain's flags at the block's height (on a Bitcoin Cash
//! network by arcade_bchvm, with Bitcoin Cash Node's), so every kind of coin and every hash type is covered, each input
//! on its own. The coins it spends come from the block's undo record (nothing
//! is fetched); once that is gone, from their own transactions, at most [`MOST_FETCHED`] of them.

use crate::db::{decode_coin, ChainDb, Coin};
use crate::rules::{script_flags, stakes};
use crate::schema::{k_pos, OUTPUTS};
use crate::undo::{self, UndoOp};
use arcade_chain::params::{ChainParams, SCRIPT_TAPROOT};
use arcade_chain::Tx;
use arcade_store::Result;
use std::collections::HashMap;

/// Most coins looked up by their own transactions: a pruned one may have to be fetched, each a round trip.
pub const MOST_FETCHED: usize = 50;

/// What a transaction in a block comes to ([`ChainDb::check_tx`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxCheck {
    /// Every input's script passes, and it pays out no more than it spends.
    Good,
    /// It can't be told here (a coin it spends can't be read, or the chain's scripts can't be run): not the same as good.
    Unknown(String),
    /// The chain's nodes would refuse it, and the block with it.
    Bad(String),
}

impl ChainDb {
    /// Check `tx`, which stands in the connected block number `b` at `height`.
    pub fn check_tx(&self, params: &ChainParams, tx: &Tx, b: u32, height: u32) -> Result<TxCheck> {
        Ok(check(params, tx, height, &self.spent_coins(params, tx, b)?))
    }

    /// The coins `tx` (in block number `b`) spends, in input order; None for one that can't be read here.
    pub fn spent_coins(&self, params: &ChainParams, tx: &Tx, b: u32) -> Result<Vec<Option<Coin>>> {
        let c = params.chain_no;
        // Where each coin's row was, by its transaction's place.
        let at: Vec<Option<(u32, u32)>> = tx.inputs.iter().map(|i| self.tx_location(params, &i.prevout.txid)).collect::<Result<_>>()?;
        let keys: Vec<Option<Vec<u8>>> = tx.inputs.iter().zip(&at).map(|(i, at)| at.map(|(pb, pp)| k_pos(c, pb, pp, i.prevout.vout))).collect();
        let mut coins: Vec<Option<Coin>> = self.store(c).read(|r| {
            let want: std::collections::HashSet<&Vec<u8>> = keys.iter().flatten().collect();
            let mut rows: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
            let there = undo::each_part(r, c, b, |ops| {
                for op in ops {
                    if let UndoOp::Restore { table, key, old: Some(old) } = op {
                        if table == OUTPUTS && want.contains(&key) {
                            rows.insert(key, old);
                        }
                    }
                }
                Ok(())
            })?;
            if !there {
                return Ok(vec![None; keys.len()]);
            }
            keys.iter().zip(&at).zip(&tx.inputs).map(|((k, at), i)| {
                let (Some(row), Some((pb, pp))) = (k.as_ref().and_then(|k| rows.get(k)), at) else { return Ok(None) };
                // (A script that can't be read back is a coin that can't: looked up below.)
                // (The row marks any coinstake-shaped transaction; where nothing is staked only a block's first one waits.)
                Ok(decode_coin(r, params, *pb, *pp, i.prevout.vout, row).ok().map(|k| Coin { coinbase: k.coinbase && (*pp == 0 || stakes(params)), ..k }))
            }).collect()
        })?;
        if coins.iter().filter(|x| x.is_none()).count() <= MOST_FETCHED {
            for (coin, i) in coins.iter_mut().zip(&tx.inputs).filter(|(x, _)| x.is_none()) {
                let Some((raw, _)) = self.tx_raw(params, &i.prevout.txid).ok().flatten() else { continue };
                let Some(o) = Tx::parse_with(&raw, &params.format).ok().filter(|t| t.txid == i.prevout.txid).and_then(|t| t.outputs.get(i.prevout.vout as usize).cloned()) else { continue };
                *coin = Some(Coin { value: o.value, height: 0, coinbase: false, script: o.script_pubkey });
            }
        }
        Ok(coins)
    }
}

/// [`ChainDb::check_tx`] of the coins as read. One input that is wrong is enough, whatever can't be told of the others.
pub fn check(params: &ChainParams, tx: &Tx, height: u32, spent: &[Option<Coin>]) -> TxCheck {
    let Some(flags) = script_flags(params, height, true) else { return TxCheck::Unknown(format!("{}'s scripts can't be run here", params.name)) };
    if params.format.cash {
        return check_cash(params, tx, height, spent);
    }
    let prefix = params.block_rules.and_then(|b| (b.sighash_prefix)(height));
    let bytes = if tx.hogex { tx.encode_legacy() } else { tx.raw.clone() };
    let all: Option<Vec<bitcoinconsensus::Utxo>> = spent.iter().map(|s| {
        s.as_ref().map(|s| bitcoinconsensus::Utxo { script_pubkey: s.script.as_ptr(), script_pubkey_len: s.script.len() as u32, value: s.value as i64 })
    }).collect();
    let mut unknown = None;
    for (i, s) in spent.iter().enumerate() {
        let Some(s) = s else {
            unknown.get_or_insert(format!("the coin of input {i} can't be read here"));
            continue;
        };
        // A Taproot signature covers every coin the transaction spends; no other kind needs them.
        let taproot = s.script.len() == 34 && s.script[..2] == [0x51, 0x20] && flags & SCRIPT_TAPROOT != 0;
        let (flags, outs) = match (&all, taproot) {
            (Some(all), true) => (flags, Some(&all[..])),
            (None, true) => {
                unknown.get_or_insert(format!("input {i} signs for coins that can't be read here"));
                continue;
            }
            _ => (flags & !SCRIPT_TAPROOT, None),
        };
        if let Err(e) = bitcoinconsensus::verify_with_flags_and_sighash_prefix(&s.script, s.value, &bytes, outs, i, flags, prefix) {
            return TxCheck::Bad(format!("input {i} isn't signed for ({e:?})"));
        }
        if let Some(need) = params.value_rules.filter(|_| s.coinbase).map(|v| (v.maturity)(s.height)) {
            if height.saturating_sub(s.height) < need {
                return TxCheck::Bad(format!("input {i} spends a mining reward too young to spend"));
            }
        }
    }
    if let Some(why) = unknown {
        return TxCheck::Unknown(why);
    }
    let (ins, outs) = (spent.iter().flatten().map(|s| s.value as u128).sum::<u128>(), tx.outputs.iter().map(|o| o.value as u128).sum::<u128>());
    if ins < outs {
        return TxCheck::Bad(format!("it pays out {outs} and spends {ins}"));
    }
    TxCheck::Good
}

/// [`check`] on a Bitcoin Cash network: every input on arcade_bchvm with Bitcoin Cash Node's flags at the height.
/// Its scripts may read any coin the transaction spends (introspection, SIGHASH_UTXOS), so all must be known.
fn check_cash(params: &ChainParams, tx: &Tx, height: u32, spent: &[Option<Coin>]) -> TxCheck {
    let Some(h) = arcade_bchvm::flags::heights(params.key) else { return TxCheck::Unknown(format!("{}'s upgrade heights aren't known here", params.name)) };
    let Some(all): Option<Vec<&Coin>> = spent.iter().map(Option::as_ref).collect() else {
        let i = spent.iter().position(Option::is_none).unwrap_or(0);
        return TxCheck::Unknown(format!("the coin of input {i} can't be read here"));
    };
    let coins: Vec<arcade_bchvm::Coin> = all.iter().map(|c| arcade_bchvm::Coin { value: c.value, script: &c.script }).collect();
    let ctx = arcade_bchvm::TxContext::new(tx, &coins);
    let flags = arcade_bchvm::flags::block_flags(&h, height);
    let mut checks = 0i64;
    for (i, s) in all.iter().enumerate() {
        match arcade_bchvm::verify_input(&ctx, i, flags) {
            Ok(m) => checks += m.sig_checks,
            Err(e) => return TxCheck::Bad(format!("input {i} isn't signed for ({e})")),
        }
        if let Some(need) = params.value_rules.filter(|_| s.coinbase).map(|v| (v.maturity)(s.height)) {
            if height.saturating_sub(s.height) < need {
                return TxCheck::Bad(format!("input {i} spends a mining reward too young to spend"));
            }
        }
    }
    if flags & arcade_bchvm::flags::SCRIPT_ENFORCE_SIGCHECKS != 0 && checks as u64 > arcade_bchvm::MAX_TX_SIGCHECKS {
        return TxCheck::Bad(format!("{checks} SigChecks, over {}", arcade_bchvm::MAX_TX_SIGCHECKS));
    }
    let (ins, outs) = (all.iter().map(|s| s.value as u128).sum::<u128>(), tx.outputs.iter().map(|o| o.value as u128).sum::<u128>());
    if ins < outs {
        return TxCheck::Bad(format!("it pays out {outs} and spends {ins}"));
    }
    TxCheck::Good
}
