//! CashToken sends (Bitcoin Cash): which of a wallet's token coins a send spends, and the outputs it makes.
//!
//! A token rides on a coin (arcade_chain::cashtoken: the 0xEF prefix ahead of the locking script). A send of one
//! category spends coins holding it, gives each recipient its fungible amount or its NFT on an output of its own,
//! and keeps everything else those coins held: the rest of the fungible tokens on one change output, every NFT not
//! sent on one each. Nothing is burned unless the caller asks for it ([`Recipient::burn`] and `allow_burn`): a plan
//! whose outputs hold less of the category than its inputs is refused. The fee is paid by plain coins only (the
//! caller's builder; a token coin never pays a fee: arcade_chaindb's coins_for_script leaves them out).
//!
//! Every token output carries the dust Bitcoin Cash Node asks of it ([`dust`]): its size, token prefix and all, so a
//! token output is dearer than a plain one (546 sat).
//!
//! A new category ([`genesis`]): its first input spends output 0 of a transaction (the category is that txid), and
//! its outputs make the fungible supply and any NFTs at once.

use crate::tx::{TxOutSpec, Utxo};
use arcade_chain::cashtoken::{self, Token};
use arcade_chain::OutPoint;

/// Bitcoin Cash Node's GetDustThreshold at its dust relay fee (1,000 sat/kB): three times what spending the output
/// costs, the output itself (value, script length, script: token prefix included) and a 148-byte input.
pub fn dust(script: &[u8]) -> u64 {
    let len = script.len() as u64;
    let varint = match len {
        0..=0xfc => 1,
        0xfd..=0xffff => 3,
        _ => 5,
    };
    3 * (8 + varint + len + 148)
}

/// A coin of the wallet holding a token: the coin (its script the whole blob, prefix and locking script) and the token.
#[derive(Clone, Debug)]
pub struct TokenCoin {
    pub utxo: Utxo,
    pub token: Token,
}

impl TokenCoin {
    /// From a coin: None when it holds no token.
    pub fn of(utxo: Utxo) -> Option<TokenCoin> {
        let token = cashtoken::token(&utxo.script)?;
        Some(TokenCoin { utxo, token })
    }
}

/// What one recipient gets: fungible tokens, or one NFT (picked by its commitment, and by its coin when given).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Give {
    Fungible(i64),
    Nft { commitment: Vec<u8>, coin: Option<OutPoint> },
}

#[derive(Clone, Debug)]
pub struct Recipient {
    /// The locking script it is paid to; empty: [`Recipient::burn`].
    pub locking: Vec<u8>,
    pub give: Give,
}

impl Recipient {
    /// Tokens destroyed on purpose: no output gets them (allowed only with `allow_burn`).
    pub fn burn(give: Give) -> Recipient {
        Recipient { locking: Vec::new(), give }
    }
    pub fn is_burn(&self) -> bool {
        self.locking.is_empty()
    }
}

/// A send's token side: the token coins to spend (first, in this order) and the outputs (recipients, then change).
#[derive(Clone, Debug)]
pub struct Plan {
    pub inputs: Vec<Utxo>,
    pub outs: Vec<TxOutSpec>,
    /// Fungible tokens and NFTs this send destroys (only what was asked for).
    pub burned_ft: i64,
    pub burned_nfts: usize,
    /// Fungible tokens and NFTs back to the wallet.
    pub change_ft: i64,
    pub change_nfts: usize,
}

fn out(t: &Token, locking: &[u8]) -> TxOutSpec {
    let script = cashtoken::wrap(t, locking);
    TxOutSpec { value: dust(&script), script }
}

fn ft_token(category: [u8; 32], amount: i64) -> Token {
    Token { category, bitfield: cashtoken::HAS_AMOUNT, commitment: Vec::new(), amount }
}

/// An NFT alone (no fungible amount), keeping its capability and commitment.
fn nft_token(t: &Token) -> Token {
    let mut bitfield = cashtoken::HAS_NFT | t.capability();
    if !t.commitment.is_empty() {
        bitfield |= cashtoken::HAS_COMMITMENT_LENGTH;
    }
    Token { category: t.category, bitfield, commitment: t.commitment.clone(), amount: 0 }
}

/// Plan a send of `category` from the wallet's token coins `coins` (any categories: the others are left alone) to
/// `to`, change back to `own` (a locking script of the wallet). Refused: nothing to send, an amount of 0 or less, not
/// enough of it, an NFT the wallet doesn't hold, or a burn without `allow_burn`.
pub fn plan_send(category: [u8; 32], coins: &[TokenCoin], to: &[Recipient], own: &[u8], allow_burn: bool) -> Result<Plan, String> {
    if to.is_empty() {
        return Err("no recipients".into());
    }
    if to.iter().any(Recipient::is_burn) && !allow_burn {
        return Err("a burn destroys tokens for good: asked only with allow_burn".into());
    }
    let mine: Vec<&TokenCoin> = coins.iter().filter(|c| c.token.category == category).collect();
    let mut picked: Vec<&TokenCoin> = Vec::new();
    let mut outs: Vec<TxOutSpec> = Vec::new();
    let (mut want_ft, mut burned_ft, mut burned_nfts) = (0i64, 0i64, 0usize);
    // NFTs first: each its own coin.
    let mut sent_nft: Vec<OutPoint> = Vec::new();
    for r in to {
        let Give::Nft { commitment, coin } = &r.give else { continue };
        let c = mine
            .iter()
            .find(|c| c.token.has_nft() && &c.token.commitment == commitment && coin.is_none_or(|o| o == c.utxo.outpoint) && !sent_nft.contains(&c.utxo.outpoint))
            .ok_or_else(|| format!("this wallet holds no NFT of that category with commitment {}{}", if commitment.is_empty() { "(none)".to_string() } else { hex::encode(commitment) }, coin.map(|o| format!(" on {}:{}", o.txid.to_hex(), o.vout)).unwrap_or_default()))?;
        sent_nft.push(c.utxo.outpoint);
        picked.push(c);
        if r.is_burn() {
            burned_nfts += 1;
        } else {
            outs.push(out(&nft_token(&c.token), &r.locking));
        }
    }
    for r in to {
        let Give::Fungible(n) = r.give else { continue };
        if n <= 0 {
            return Err("an amount of fungible tokens is 1 or more".into());
        }
        want_ft = want_ft.checked_add(n).ok_or("these amounts add up to more than any category holds")?;
        if r.is_burn() {
            burned_ft += n;
        } else {
            outs.push(out(&ft_token(category, n), &r.locking));
        }
    }
    // Fungible tokens: what the NFT coins already bring, then coins without an NFT (biggest first), then coins with one.
    let mut have: i64 = picked.iter().map(|c| c.token.amount).sum();
    let mut rest: Vec<&TokenCoin> = mine.iter().copied().filter(|c| c.token.amount > 0 && !picked.iter().any(|p| p.utxo.outpoint == c.utxo.outpoint)).collect();
    rest.sort_by(|a, b| a.token.has_nft().cmp(&b.token.has_nft()).then(b.token.amount.cmp(&a.token.amount)));
    for c in rest {
        if have >= want_ft {
            break;
        }
        have += c.token.amount;
        picked.push(c);
    }
    if have < want_ft {
        let all: i64 = mine.iter().map(|c| c.token.amount).sum();
        return Err(format!("this wallet holds {all} of this category's fungible tokens, not {want_ft}"));
    }
    if picked.is_empty() {
        return Err("this wallet holds none of that category".into());
    }
    // Change: the fungible rest on one output, and every NFT the picked coins held that isn't sent, one each.
    let change_ft = have - want_ft;
    if change_ft > 0 {
        outs.push(out(&ft_token(category, change_ft), own));
    }
    let mut change_nfts = 0;
    for c in &picked {
        if c.token.has_nft() && !sent_nft.contains(&c.utxo.outpoint) {
            outs.push(out(&nft_token(&c.token), own));
            change_nfts += 1;
        }
    }
    let plan = Plan { inputs: picked.iter().map(|c| c.utxo.clone()).collect(), outs, burned_ft, burned_nfts, change_ft, change_nfts };
    let (ft, nfts) = burned(&plan.inputs, &plan.outs);
    if (ft, nfts) != (burned_ft, burned_nfts) {
        return Err(format!("the send built would burn {ft} fungible tokens and {nfts} NFTs, not what was asked: nothing sent"));
    }
    Ok(plan)
}

/// What a transaction's outputs `outs` keep of the tokens its inputs `ins` (coins, scripts whole) hold: the fungible
/// tokens and the NFTs it would burn, over every category (an NFT counted by category, capability and commitment; a
/// minting NFT may make more of its category, so NFTs out beyond those in don't count against it).
pub fn burned(ins: &[Utxo], outs: &[TxOutSpec]) -> (i64, usize) {
    use std::collections::BTreeMap;
    let mut ft: BTreeMap<[u8; 32], i128> = BTreeMap::new();
    let mut nft: BTreeMap<([u8; 32], u8, Vec<u8>), i64> = BTreeMap::new();
    for t in ins.iter().filter_map(|u| cashtoken::token(&u.script)) {
        *ft.entry(t.category).or_default() += t.amount as i128;
        if t.has_nft() {
            *nft.entry((t.category, t.capability(), t.commitment.clone())).or_default() += 1;
        }
    }
    for o in outs {
        // (An unspendable output's tokens are burned: they never reach a coin.)
        let Some(t) = cashtoken::token(&o.script).filter(|_| cashtoken::locking(&o.script).first() != Some(&0x6a)) else { continue };
        *ft.entry(t.category).or_default() -= t.amount as i128;
        if t.has_nft() {
            *nft.entry((t.category, t.capability(), t.commitment.clone())).or_default() -= 1;
        }
    }
    let ft_lost: i128 = ft.values().filter(|v| **v > 0).sum();
    let nft_lost: i64 = nft.values().filter(|v| **v > 0).sum();
    (ft_lost.min(i64::MAX as i128) as i64, nft_lost as usize)
}

/// A new category's outputs: `ft` fungible tokens (0: none) and, when `nft` is given (capability, commitment), one
/// NFT, together on one output to `own`. The category is the txid of `parent`, which must be output 0 of its
/// transaction and is spent first.
pub fn genesis(parent: &Utxo, ft: i64, nft: Option<(u8, Vec<u8>)>, own: &[u8], max_commitment: usize) -> Result<(Token, TxOutSpec), String> {
    if parent.outpoint.vout != 0 {
        return Err("a new token's first input spends output 0 of a transaction (its txid names the category)".into());
    }
    if cashtoken::token(&parent.script).is_some() {
        return Err("the coin making a new token must hold no token".into());
    }
    if ft < 0 || (ft == 0 && nft.is_none()) {
        return Err("a new token makes fungible tokens (1 or more), an NFT, or both".into());
    }
    let mut bitfield = 0u8;
    let mut commitment = Vec::new();
    if ft > 0 {
        bitfield |= cashtoken::HAS_AMOUNT;
    }
    if let Some((cap, c)) = nft {
        if cap > cashtoken::MINTING {
            return Err("an NFT's capability is none, mutable or minting".into());
        }
        if c.len() > max_commitment {
            return Err(format!("an NFT's commitment is at most {max_commitment} bytes"));
        }
        bitfield |= cashtoken::HAS_NFT | cap;
        if !c.is_empty() {
            bitfield |= cashtoken::HAS_COMMITMENT_LENGTH;
        }
        commitment = c;
    }
    let t = Token { category: parent.outpoint.txid.0, bitfield, commitment, amount: ft };
    let o = out(&t, own);
    Ok((t, o))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::bch::{check_tokens, SpentCoin, TEST4};
    use arcade_chain::Hash256;
    use secp256k1::{PublicKey, SecretKey, SECP256K1};

    fn p2pkh(tag: u8) -> Vec<u8> {
        arcade_ledger::address::p2pkh_script(&[tag; 20])
    }
    fn tc(n: u8, vout: u32, t: Token, lock: &[u8]) -> TokenCoin {
        TokenCoin { utxo: Utxo { outpoint: OutPoint { txid: Hash256([n; 32]), vout }, value: 800, script: cashtoken::wrap(&t, lock) }, token: t }
    }
    const CAT: [u8; 32] = [0xcc; 32];
    fn ft(n: i64) -> Token {
        ft_token(CAT, n)
    }
    fn nft(cap: u8, c: &[u8]) -> Token {
        let mut b = cashtoken::HAS_NFT | cap;
        if !c.is_empty() {
            b |= cashtoken::HAS_COMMITMENT_LENGTH;
        }
        Token { category: CAT, bitfield: b, commitment: c.to_vec(), amount: 0 }
    }

    #[test]
    fn dust_counts_the_token_prefix() {
        assert_eq!(dust(&p2pkh(1)), 546, "a plain key-hash output");
        let s = cashtoken::wrap(&ft(1000), &p2pkh(1));
        assert_eq!(s.len(), 1 + 32 + 1 + 3 + 25);
        assert_eq!(dust(&s), 3 * (8 + 1 + 62 + 148));
        let big = cashtoken::wrap(&nft(0, &[9; 128]), &p2pkh(1));
        assert_eq!(dust(&big), 3 * (8 + 1 + big.len() as u64 + 148));
    }

    #[test]
    fn fungible_sends_keep_their_change_and_never_burn() {
        let own = p2pkh(1);
        let coins = vec![tc(1, 0, ft(300), &own), tc(2, 0, ft(500), &own), tc(3, 0, Token { amount: 50, bitfield: nft(2, &[]).bitfield | cashtoken::HAS_AMOUNT, ..nft(2, &[]) }, &own),
                         tc(4, 0, Token { category: [1; 32], ..ft(9) }, &own)];
        let p = plan_send(CAT, &coins, &[Recipient { locking: p2pkh(2), give: Give::Fungible(600) }], &own, false).unwrap();
        // The 500 then the 300 (coins without an NFT first, biggest first): 200 back.
        assert_eq!(p.inputs.iter().map(|u| u.outpoint.txid.0[0]).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!((p.change_ft, p.change_nfts, p.burned_ft), (200, 0, 0));
        assert_eq!(cashtoken::token(&p.outs[0].script).unwrap().amount, 600);
        assert_eq!(cashtoken::locking(&p.outs[0].script), p2pkh(2).as_slice());
        assert!(p.outs.iter().all(|o| o.value == dust(&o.script)));
        // All of it: the coin with the minting NFT goes too, and its NFT comes back on an output of its own.
        let p = plan_send(CAT, &coins, &[Recipient { locking: p2pkh(2), give: Give::Fungible(850) }], &own, false).unwrap();
        assert_eq!((p.inputs.len(), p.change_ft, p.change_nfts), (3, 0, 1));
        assert!(cashtoken::token(&p.outs[1].script).unwrap().is_minting());
        assert_eq!(burned(&p.inputs, &p.outs), (0, 0));
        // More than held, or 0.
        assert!(plan_send(CAT, &coins, &[Recipient { locking: p2pkh(2), give: Give::Fungible(851) }], &own, false).unwrap_err().contains("holds 850"));
        assert!(plan_send(CAT, &coins, &[Recipient { locking: p2pkh(2), give: Give::Fungible(0) }], &own, false).is_err());
        // A burn only when asked.
        let burn = [Recipient::burn(Give::Fungible(100))];
        assert!(plan_send(CAT, &coins, &burn, &own, false).unwrap_err().contains("allow_burn"));
        let p = plan_send(CAT, &coins, &burn, &own, true).unwrap();
        assert_eq!((p.burned_ft, burned(&p.inputs, &p.outs)), (100, (100, 0)));
    }

    #[test]
    fn an_nft_goes_on_its_own_and_its_coins_fungible_tokens_come_back() {
        let own = p2pkh(1);
        let coins = vec![tc(1, 0, Token { amount: 70, bitfield: nft(0, &[5, 6]).bitfield | cashtoken::HAS_AMOUNT, ..nft(0, &[5, 6]) }, &own), tc(2, 1, nft(1, &[]), &own)];
        let p = plan_send(CAT, &coins, &[Recipient { locking: p2pkh(3), give: Give::Nft { commitment: vec![5, 6], coin: None } }], &own, false).unwrap();
        let sent = cashtoken::token(&p.outs[0].script).unwrap();
        assert_eq!((sent.has_nft(), sent.commitment.as_slice(), sent.amount), (true, &[5u8, 6][..], 0));
        assert_eq!((p.change_ft, p.inputs.len()), (70, 1));
        assert!(plan_send(CAT, &coins, &[Recipient { locking: p2pkh(3), give: Give::Nft { commitment: vec![7], coin: None } }], &own, false).is_err());
        // The mutable one, by its empty commitment.
        let p = plan_send(CAT, &coins, &[Recipient { locking: p2pkh(3), give: Give::Nft { commitment: vec![], coin: None } }], &own, false).unwrap();
        assert!(cashtoken::token(&p.outs[0].script).unwrap().is_mutable());
    }

    /// A token send built from the plan, signed with SIGHASH_FORKID over the digest with each coin's token prefix,
    /// checked by the wallet's verifier and the chain's token rules; changing a coin's token breaks its signature.
    #[test]
    fn a_signed_token_send_verifies_and_keeps_the_token_rules() {
        let p = &arcade_chain::params::BITCOIN_CASH_TEST;
        let k = SecretKey::from_slice(&[7; 32]).unwrap();
        let own = arcade_ledger::address::p2pkh_script(&arcade_ledger::address::hash160(&PublicKey::from_secret_key(SECP256K1, &k).serialize()));
        let coins = vec![tc(1, 0, ft(1000), &own), tc(2, 3, nft(2, &[]), &own)];
        let plan = plan_send(CAT, &coins, &[Recipient { locking: p2pkh(9), give: Give::Fungible(250) }, Recipient { locking: p2pkh(8), give: Give::Nft { commitment: vec![], coin: None } }], &own, false).unwrap();
        let fee = Utxo { outpoint: OutPoint { txid: Hash256([5; 32]), vout: 1 }, value: 20_000, script: own.clone() };
        let mut ins = plan.inputs.clone();
        ins.push(fee);
        let mut outs = plan.outs.clone();
        outs.push(TxOutSpec { value: 15_000, script: own.clone() });
        let tx = crate::tx::sign_keys(p, 2, &ins, &outs, &[k], 0).unwrap();
        crate::verify::all(p, &tx, &ins).unwrap();
        let spent: Vec<SpentCoin> = ins.iter().map(|u| SpentCoin { script: &u.script, height: TEST4.tokens }).collect();
        check_tokens(&TEST4, TEST4.tokens + 10, &tx, &spent).unwrap();
        // Another token on the first coin: its signature no longer verifies.
        let mut other = ins.clone();
        other[0].script = cashtoken::wrap(&ft(999), &own);
        assert!(crate::verify::all(p, &tx, &other).is_err());
        // A minting NFT sent on as an immutable one would be refused by the chain; the plan keeps the capability.
        assert!(cashtoken::token(&tx.outputs[0].script_pubkey).unwrap().is_minting());
    }

    #[test]
    fn a_genesis_spends_output_zero() {
        let own = p2pkh(1);
        let parent = Utxo { outpoint: OutPoint { txid: Hash256([4; 32]), vout: 0 }, value: 10_000, script: own.clone() };
        let (t, o) = genesis(&parent, 21_000_000, Some((cashtoken::MINTING, vec![])), &own, 128).unwrap();
        assert_eq!((t.category, t.amount, t.is_minting()), ([4; 32], 21_000_000, true));
        assert_eq!(o.value, dust(&o.script));
        let tx = arcade_chain::Tx {
            version: 2, time: None, lock_time: 0, txid: Hash256([0; 32]), raw: vec![0; 100], hogex: false,
            inputs: vec![arcade_chain::TxIn { prevout: parent.outpoint, script_sig: vec![], sequence: u32::MAX, witness: vec![] }],
            outputs: vec![arcade_chain::TxOut { value: o.value, script_pubkey: o.script.clone() }],
        };
        check_tokens(&TEST4, TEST4.tokens + 1, &tx, &[SpentCoin { script: &own, height: 1 }]).unwrap();
        assert!(genesis(&Utxo { outpoint: OutPoint { vout: 1, ..parent.outpoint }, ..parent.clone() }, 5, None, &own, 128).is_err());
        assert!(genesis(&parent, 0, None, &own, 128).is_err());
        assert!(genesis(&parent, 0, Some((0, vec![1; 41])), &own, 40).is_err());
    }
}
