//! CashTokens (Bitcoin Cash, May 2023; cashtokens.org): an index of every token category, the coins holding
//! its tokens and NFTs, and what each address holds, on `bch` and `bchtest`.
//!
//! A token lives on a coin: the 0xEF prefix of the output's script (arcade_chain::cashtoken) names its category
//! (the txid whose output 0 the genesis transaction spent), an amount of fungible tokens and at most one NFT
//! (capability none, mutable or minting, and a commitment). The index reads those prefixes block by block, from
//! the tokens upgrade (the chain's `index_start`: 792,773 on mainnet, 148,044 on testnet4). Everything it writes
//! goes through the block's undo log ([`Logged`]), so a reorg puts it back with the block.
//!
//! Bitcoin Cash orders a block's transactions by txid (CTOR): one may spend a coin made further down the block. As
//! the chain's own connect does (arcade_chaindb::db connect_one, "outputs first"), every output of a block goes in
//! before any input is spent, and a genesis is found for the whole block before any output is read.
//!
//! Tables (C = chain number; a category and a txid in internal byte order, shown reversed as a txid is):
//!   ctok.v1.cat    C|category 32             -> entry ([`Entry`], 132 bytes)
//!   ctok.v1.num    C|!number u64             -> category (newest first)
//!   ctok.v1.coin   C|category|txid|vout u32  -> bitfield u8|amount u64|sid 21|commitment
//!   ctok.v1.nft    C|category|txid|vout u32  -> capability u8|commitment (the coins holding an NFT)
//!   ctok.v1.bal    C|category|sid 21         -> ft u64|nfts u64|coins u64|locking script (holders)
//!   ctok.v1.addr   C|sid 21|category         -> ft u64|nfts u64|coins u64 (an address's holdings)
//!   ctok.v1.tx     C|category|!height|!pos   -> txid 32|kind u8 (a category's activity, newest first)
//!   ctok.v1.state  C|name                    -> u64 ("count" categories, "outputs" token outputs read,
//!                                               "burned_outputs" of them unspendable, "big" commitments over 40 bytes)
//! `sid` is the chain index's script id (arcade_chaindb::schema::script_id) of the locking script after the prefix.
//!
//! Burned fungible tokens are `minted - circulating`: fungible tokens are made only at genesis, so whatever no coin
//! holds now was burned (left out of a transaction's outputs, or sent to an unspendable output).
//!
//! The rules themselves are the chain's (arcade_chain::bch::check_tokens, run with every block): the index reads
//! what the blocks hold. A category whose tokens appear without a genesis (no block the chain takes can hold one)
//! is entered at the transaction where it first appears, its `genesis_seen` false.

use crate::address::{cashaddr, cashaddr_prefix};
use arcade_chain::cashtoken::{self, Prefix, Token};
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, OutPoint, Tx};
use arcade_chaindb::schema::script_id;
use arcade_chaindb::undo::Logged;
use arcade_chaindb::{BlockCtx, ChainDb, Indexer};
use arcade_store::{KeyBuf, Result, TableDef};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const INDEX: &str = "ctok.v1";
pub const CAT: &str = "ctok.v1.cat";
pub const NUM: &str = "ctok.v1.num";
pub const COIN: &str = "ctok.v1.coin";
pub const NFT: &str = "ctok.v1.nft";
pub const BAL: &str = "ctok.v1.bal";
pub const ADDR: &str = "ctok.v1.addr";
pub const TXS: &str = "ctok.v1.tx";
pub const STATE: &str = "ctok.v1.state";
pub const TABLES: &[&str] = &[CAT, NUM, COIN, NFT, BAL, ADDR, TXS, STATE];
/// Rows a reader skips for an `offset` at most.
pub const MAX_OFFSET: usize = 10_000;

/// Activity kinds (`ctok.v1.tx`).
pub const EV_GENESIS: u8 = 1;
pub const EV_SEND: u8 = 2;
pub const EV_MINT: u8 = 3;
pub const EV_BURN: u8 = 4;

pub fn kind_name(k: u8) -> &'static str {
    match k {
        EV_GENESIS => "genesis",
        EV_SEND => "send",
        EV_MINT => "mint",
        EV_BURN => "burn",
        _ => "?",
    }
}

/// Whether the index runs on a chain: Bitcoin Cash's networks (their format's `cash`).
pub fn runs_on(p: &ChainParams) -> bool {
    p.format.cash && arcade_chain::bch::upgrades(p.key).is_some()
}

/// A category's figures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The genesis transaction (the one whose output 0 its first input... see the module doc), its block and position.
    pub genesis: [u8; 32],
    pub height: u32,
    pub pos: u32,
    /// In the order categories were made (0 first).
    pub number: u64,
    /// Fungible tokens made at genesis, and those on unspent coins now.
    pub ft_minted: u64,
    pub ft_live: u64,
    /// NFTs on unspent coins now: all of them, and those with the minting and the mutable capability.
    pub nft_live: u64,
    pub nft_minting: u64,
    pub nft_mutable: u64,
    /// Unspent coins holding any of it, and addresses holding any of it.
    pub coins: u64,
    pub holders: u64,
    /// Transactions that made, moved or burned any of it.
    pub txs: u64,
    /// NFTs made at genesis, and later by a minting NFT.
    pub nft_made: u64,
    /// False for a category whose tokens appeared without a genesis (see the module doc).
    pub genesis_seen: bool,
}

impl Entry {
    pub fn ft_burned(&self) -> u64 {
        self.ft_minted.saturating_sub(self.ft_live)
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(132);
        o.extend_from_slice(&self.genesis);
        o.extend_from_slice(&self.height.to_be_bytes());
        o.extend_from_slice(&self.pos.to_be_bytes());
        for v in [self.number, self.ft_minted, self.ft_live, self.nft_live, self.nft_minting, self.nft_mutable, self.coins, self.holders, self.txs, self.nft_made] {
            o.extend_from_slice(&v.to_be_bytes());
        }
        o.push(self.genesis_seen as u8);
        o
    }
    pub fn decode(b: &[u8]) -> Option<Entry> {
        if b.len() < 121 {
            return None;
        }
        let u = |at: usize| u64::from_be_bytes(b[at..at + 8].try_into().unwrap());
        Some(Entry {
            genesis: b[..32].try_into().ok()?,
            height: u32::from_be_bytes(b[32..36].try_into().ok()?),
            pos: u32::from_be_bytes(b[36..40].try_into().ok()?),
            number: u(40),
            ft_minted: u(48),
            ft_live: u(56),
            nft_live: u(64),
            nft_minting: u(72),
            nft_mutable: u(80),
            coins: u(88),
            holders: u(96),
            txs: u(104),
            nft_made: u(112),
            genesis_seen: b[120] != 0,
        })
    }
}

// ---------------- keys ----------------

fn ck(c: u16, tail: &[u8]) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(tail).done()
}
fn coin_key(c: u16, cat: &[u8; 32], op: &OutPoint) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(cat).bytes(&op.txid.0).u32(op.vout).done()
}
fn bal_key(c: u16, cat: &[u8; 32], sid: &[u8; 21]) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(cat).bytes(sid).done()
}
fn addr_key(c: u16, sid: &[u8; 21], cat: &[u8; 32]) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(sid).bytes(cat).done()
}
fn num_key(c: u16, n: u64) -> Vec<u8> {
    KeyBuf::new().u16(c).u64(!n).done()
}
fn tx_key(c: u16, cat: &[u8; 32], h: u32, pos: u32) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(cat).u32(!h).u32(!pos).done()
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8).map(|x| u64::from_be_bytes(x.try_into().unwrap())).unwrap_or(0)
}

/// A holding row's figures: fungible amount, NFTs, coins.
fn hold_decode(v: &[u8]) -> (u64, u64, u64) {
    (u64_at(v, 0), u64_at(v, 8), u64_at(v, 16))
}
fn hold_encode(ft: u64, nfts: u64, coins: u64) -> Vec<u8> {
    [ft.to_be_bytes(), nfts.to_be_bytes(), coins.to_be_bytes()].concat()
}

fn coin_encode(t: &Token, sid: &[u8; 21]) -> Vec<u8> {
    let mut v = vec![t.bitfield];
    v.extend_from_slice(&(t.amount as u64).to_be_bytes());
    v.extend_from_slice(sid);
    v.extend_from_slice(&t.commitment);
    v
}

/// The text a category is shown and looked up by: its bytes reversed, as a txid.
pub fn cat_hex(cat: &[u8; 32]) -> String {
    Hash256(*cat).to_hex()
}
pub fn parse_cat(s: &str) -> Option<[u8; 32]> {
    let s = s.trim();
    (s.len() == 64).then(|| Hash256::from_hex(s).ok().map(|h| h.0)).flatten()
}

pub fn capability_name(cap: u8) -> &'static str {
    match cap {
        0 => "none",
        cashtoken::MUTABLE => "mutable",
        _ => "minting",
    }
}

/// A token as the Explorer and the wallet show it.
pub fn token_json(t: &Token) -> Value {
    let mut v = json!({"category": cat_hex(&t.category), "amount": t.amount.to_string(), "bitfield": t.bitfield});
    if t.has_nft() {
        v["nft"] = json!({"capability": capability_name(t.capability()), "commitment": hex::encode(&t.commitment)});
    }
    v
}

/// The token-aware CashAddr (types 2 and 3: `z…` on mainnet) of a key-hash or script-hash locking script: what a
/// wallet that holds tokens gives to be paid tokens. Plain CashAddr and Base58 addresses pay the same script.
pub fn token_address(p: &ChainParams, locking: &[u8]) -> Option<String> {
    let prefix = cashaddr_prefix(p)?;
    let l = cashtoken::locking(locking);
    match l {
        [0x76, 0xa9, 0x14, h @ .., 0x88, 0xac] if h.len() == 20 => cashaddr::encode(prefix, cashaddr::TOKEN_P2PKH, h),
        [0xa9, 0x14, h @ .., 0x87] if h.len() == 20 => cashaddr::encode(prefix, cashaddr::TOKEN_P2SH, h),
        [0xaa, 0x20, h @ .., 0x87] if h.len() == 32 => cashaddr::encode(prefix, cashaddr::TOKEN_P2SH, h),
        _ => None,
    }
}

/// Whether an address names a token-aware type (CashAddr types 2 and 3).
pub fn is_token_address(p: &ChainParams, a: &str) -> bool {
    cashaddr_prefix(p).and_then(|prefix| cashaddr::decode(prefix, a)).is_some_and(|(k, _)| matches!(k, cashaddr::TOKEN_P2PKH | cashaddr::TOKEN_P2SH))
}

// ---------------- the index ----------------

/// What one block changes, gathered before anything is written: per category its entry, per holding its change.
struct Block<'a, 'b, 'db> {
    c: u16,
    cats: BTreeMap<[u8; 32], Entry>,
    read_cats: BTreeSet<[u8; 32]>,
    /// (category, sid) -> (fungible change, NFT change, coin change, locking script).
    holds: BTreeMap<([u8; 32], [u8; 21]), (i128, i64, i64, Vec<u8>)>,
    /// Per category, the change in what unspent coins hold: fungible, NFTs, minting, mutable, coins. Added up over the
    /// whole block before it is applied: outputs go in first, so a supply moved several times in one block would
    /// otherwise count several times over before its spends take it off again.
    live: BTreeMap<[u8; 32], [i128; 5]>,
    count: u64,
    read: [Option<u64>; 4],
    counters: [u64; 4],
    l: &'a Logged<'b, 'db>,
}

const ST_NAMES: [&[u8]; 4] = [b"count", b"outputs", b"burned_outputs", b"big"];

impl Block<'_, '_, '_> {
    fn entry(&mut self, cat: &[u8; 32]) -> Result<Option<&mut Entry>> {
        if !self.read_cats.contains(cat) {
            self.read_cats.insert(*cat);
            if let Some(e) = self.l.get(CAT, &ck(self.c, cat))?.and_then(|v| Entry::decode(&v)) {
                self.cats.insert(*cat, e);
            }
        }
        Ok(self.cats.get_mut(cat))
    }
    fn hold(&mut self, cat: &[u8; 32], locking: &[u8], ft: i128, nfts: i64, coins: i64) {
        let h = self.holds.entry((*cat, script_id(locking))).or_insert_with(|| (0, 0, 0, locking.to_vec()));
        h.0 += ft;
        h.1 += nfts;
        h.2 += coins;
    }
    fn live(&mut self, t: &Token, sign: i128) {
        let d = self.live.entry(t.category).or_default();
        d[0] += sign * t.amount as i128;
        if t.has_nft() {
            d[1] += sign;
            if t.is_minting() {
                d[2] += sign;
            } else if t.is_mutable() {
                d[3] += sign;
            }
        }
        d[4] += sign;
    }
    fn write(mut self) -> Result<()> {
        let (l, c) = (self.l, self.c);
        let live = std::mem::take(&mut self.live);
        for (cat, d) in live {
            let add = |v: u64, d: i128| (v as i128 + d).clamp(0, u64::MAX as i128) as u64;
            if let Some(e) = self.entry(&cat)? {
                e.ft_live = add(e.ft_live, d[0]);
                e.nft_live = add(e.nft_live, d[1]);
                e.nft_minting = add(e.nft_minting, d[2]);
                e.nft_mutable = add(e.nft_mutable, d[3]);
                e.coins = add(e.coins, d[4]);
            }
        }
        // Holdings first: an address that comes to hold a category, or holds none of it any more, moves its holders.
        let holds = std::mem::take(&mut self.holds);
        for ((cat, sid), (ft, nfts, coins, script)) in holds {
            if ft == 0 && nfts == 0 && coins == 0 {
                continue;
            }
            let k = bal_key(c, &cat, &sid);
            let old = l.get(BAL, &k)?;
            let (f0, n0, c0) = old.as_deref().map(hold_decode).unwrap_or((0, 0, 0));
            let f1 = (f0 as i128 + ft).max(0) as u64;
            let n1 = (n0 as i64 + nfts).max(0) as u64;
            let c1 = (c0 as i64 + coins).max(0) as u64;
            let had = old.is_some();
            let has = c1 > 0;
            if has {
                let mut v = hold_encode(f1, n1, c1);
                l.put(ADDR, &addr_key(c, &sid, &cat), &v)?;
                v.extend_from_slice(&script);
                l.put(BAL, &k, &v)?;
            } else if had {
                l.del(BAL, &k)?;
                l.del(ADDR, &addr_key(c, &sid, &cat))?;
            }
            if had != has {
                if let Some(e) = self.entry(&cat)? {
                    if has { e.holders += 1 } else { e.holders = e.holders.saturating_sub(1) }
                }
            }
        }
        for (cat, e) in &self.cats {
            l.put(CAT, &ck(c, cat), &e.encode())?;
        }
        self.counters[0] = self.count;
        for (i, name) in ST_NAMES.iter().enumerate() {
            if self.read[i] != Some(self.counters[i]) && !(self.read[i].is_none() && self.counters[i] == 0) {
                l.put(STATE, &ck(c, name), &self.counters[i].to_be_bytes())?;
            }
        }
        Ok(())
    }
}

/// Per category, what one transaction moved: fungible in and out, NFTs in and out (out: to spendable outputs).
#[derive(Default)]
struct Moved {
    ft_in: u128,
    ft_out: u128,
    nft_in: u64,
    nft_out: u64,
}

pub struct CashTokensIndexer;

impl CashTokensIndexer {
    /// One block (the walk and a backfill alike), its transactions and, per transaction, the coins each input spent
    /// (their script bytes, prefix and all).
    pub fn connect_block(l: &Logged, p: &ChainParams, height: u32, txs: &[Tx], spent: &[Vec<&[u8]>]) -> Result<()> {
        let c = p.chain_no;
        let st = |n: &[u8]| -> Result<Option<u64>> { Ok(l.get(STATE, &ck(c, n))?.map(|v| u64_at(&v, 0))) };
        let read = [st(ST_NAMES[0])?, st(ST_NAMES[1])?, st(ST_NAMES[2])?, st(ST_NAMES[3])?];
        let mut b = Block { c, cats: BTreeMap::new(), read_cats: BTreeSet::new(), holds: BTreeMap::new(), live: BTreeMap::new(), count: read[0].unwrap_or(0), read, counters: [0, read[1].unwrap_or(0), read[2].unwrap_or(0), read[3].unwrap_or(0)], l };
        let mut moved: BTreeMap<(u32, [u8; 32]), Moved> = BTreeMap::new();
        // Each transaction's tokens on its outputs, once.
        let outs: Vec<Vec<Option<(Token, &[u8])>>> = txs
            .iter()
            .map(|t| t.outputs.iter().map(|o| match cashtoken::split(&o.script_pubkey) { Prefix::Token(t, lock) => Some((t, lock)), _ => None }).collect())
            .collect();
        // The block's geneses, before any output: a transaction spending output 0 of txid X that makes tokens of
        // category X (CTOR may put a spender of its tokens ahead of it in the block).
        let mut genesis: BTreeMap<[u8; 32], u32> = BTreeMap::new();
        for (pos, tx) in txs.iter().enumerate() {
            if tx.is_coinbase() || outs[pos].iter().all(Option::is_none) {
                continue;
            }
            for i in tx.inputs.iter().filter(|i| i.prevout.vout == 0) {
                if outs[pos].iter().flatten().any(|(t, _)| t.category == i.prevout.txid.0) {
                    genesis.entry(i.prevout.txid.0).or_insert(pos as u32);
                }
            }
        }
        for (cat, pos) in &genesis {
            if b.entry(cat)?.is_some() {
                continue; // (made before: a second genesis of one category can't be in a block the chain takes)
            }
            let e = Entry { genesis: txs[*pos as usize].txid.0, height, pos: *pos, number: b.count, genesis_seen: true, ..Default::default() };
            b.count += 1;
            l.put(NUM, &num_key(c, e.number), cat)?;
            b.cats.insert(*cat, e);
        }
        // Outputs first.
        for (pos, tx) in txs.iter().enumerate() {
            for (vout, o) in outs[pos].iter().enumerate() {
                let Some((t, lock)) = o else { continue };
                b.counters[1] += 1;
                if t.commitment.len() > cashtoken::MAX_COMMITMENT_2023 {
                    b.counters[3] += 1;
                }
                if b.entry(&t.category)?.is_none() {
                    let e = Entry { genesis: tx.txid.0, height, pos: pos as u32, number: b.count, genesis_seen: false, ..Default::default() };
                    b.count += 1;
                    l.put(NUM, &num_key(c, e.number), &t.category)?;
                    b.cats.insert(t.category, e);
                }
                let at_genesis = genesis.get(&t.category) == Some(&(pos as u32));
                let spendable = !arcade_chaindb::db::is_unspendable_on(p, tx.outputs[vout].value, &tx.outputs[vout].script_pubkey);
                if at_genesis {
                    let e = b.entry(&t.category)?.expect("entered above");
                    e.ft_minted = e.ft_minted.saturating_add(t.amount as u64);
                }
                if spendable {
                    b.live(t, 1);
                }
                let m = moved.entry((pos as u32, t.category)).or_default();
                if !spendable {
                    b.counters[2] += 1;
                    continue;
                }
                m.ft_out += t.amount as u128;
                m.nft_out += t.has_nft() as u64;
                let op = OutPoint { txid: tx.txid, vout: vout as u32 };
                let sid = script_id(lock);
                l.put(COIN, &coin_key(c, &t.category, &op), &coin_encode(t, &sid))?;
                if t.has_nft() {
                    let mut v = vec![t.capability()];
                    v.extend_from_slice(&t.commitment);
                    l.put(NFT, &coin_key(c, &t.category, &op), &v)?;
                }
                b.hold(&t.category, lock, t.amount as i128, t.has_nft() as i64, 1);
            }
        }
        // Then the spends.
        for (pos, tx) in txs.iter().enumerate() {
            if tx.is_coinbase() {
                continue;
            }
            for (inp, script) in tx.inputs.iter().zip(spent.get(pos).map(|s| s.as_slice()).unwrap_or(&[])) {
                let Prefix::Token(t, lock) = cashtoken::split(script) else { continue };
                let k = coin_key(c, &t.category, &inp.prevout);
                // A coin made before the index started holds no row (none can hold tokens: they began with it).
                if l.get(COIN, &k)?.is_none() {
                    continue;
                }
                l.del(COIN, &k)?;
                if t.has_nft() {
                    l.del(NFT, &k)?;
                }
                b.hold(&t.category, lock, -(t.amount as i128), -(t.has_nft() as i64), -1);
                b.live(&t, -1);
                let m = moved.entry((pos as u32, t.category)).or_default();
                m.ft_in += t.amount as u128;
                m.nft_in += t.has_nft() as u64;
            }
        }
        // Each transaction's activity per category it touched.
        for ((pos, cat), m) in &moved {
            let at_genesis = genesis.get(cat) == Some(pos);
            let kind = if at_genesis {
                EV_GENESIS
            } else if m.ft_out < m.ft_in || m.nft_out < m.nft_in {
                EV_BURN
            } else if m.nft_out > m.nft_in {
                EV_MINT
            } else {
                EV_SEND
            };
            let made = if at_genesis { m.nft_out } else { m.nft_out.saturating_sub(m.nft_in) };
            if let Some(e) = b.entry(cat)? {
                e.txs += 1;
                e.nft_made += made;
            }
            let mut v = txs[*pos as usize].txid.0.to_vec();
            v.push(kind);
            l.put(TXS, &tx_key(c, cat, height, *pos), &v)?;
        }
        b.write()
    }
}

impl Indexer for CashTokensIndexer {
    fn name(&self) -> &'static str {
        INDEX
    }
    fn tables(&self) -> Vec<TableDef> {
        TABLES.iter().map(|t| TableDef::plain(t)).collect()
    }
    fn start_height(&self, p: &ChainParams) -> u32 {
        if runs_on(p) { p.index_start } else { u32::MAX }
    }
    fn connect(&self, ctx: &BlockCtx) -> Result<()> {
        if !runs_on(ctx.params) || ctx.height < ctx.params.index_start {
            return Ok(());
        }
        let spent: Vec<Vec<&[u8]>> = ctx.prevouts.iter().map(|v| v.iter().map(|p| p.script.as_slice()).collect()).collect();
        Self::connect_block(ctx.l, ctx.params, ctx.height, &ctx.block.txs, &spent)
    }
}

// ---------------- reads ----------------

fn rd_get(db: &ChainDb, c: u16, table: &str, key: &[u8]) -> Option<Vec<u8>> {
    db.store(c).read(|r| r.get(table, key)).ok().flatten()
}

/// The index's counters: categories, token outputs read, those unspendable, commitments over 40 bytes.
pub fn counters(db: &ChainDb, c: u16) -> [u64; 4] {
    let mut o = [0; 4];
    for (i, n) in ST_NAMES.iter().enumerate() {
        o[i] = rd_get(db, c, STATE, &ck(c, n)).map(|v| u64_at(&v, 0)).unwrap_or(0);
    }
    o
}

pub fn count(db: &ChainDb, c: u16) -> u64 {
    counters(db, c)[0]
}

pub fn entry(db: &ChainDb, c: u16, cat: &[u8; 32]) -> Option<Entry> {
    rd_get(db, c, CAT, &ck(c, cat)).and_then(|v| Entry::decode(&v))
}

pub fn entry_json(cat: &[u8; 32], e: &Entry) -> Value {
    json!({
        "category": cat_hex(cat), "number": e.number, "genesis_txid": Hash256(e.genesis).to_hex(), "genesis_height": e.height,
        "genesis_seen": e.genesis_seen, "ft_minted": e.ft_minted.to_string(), "ft_circulating": e.ft_live.to_string(),
        "ft_burned": e.ft_burned().to_string(), "nfts": e.nft_live, "nft_minting": e.nft_minting, "nft_mutable": e.nft_mutable,
        "nft_immutable": e.nft_live.saturating_sub(e.nft_minting + e.nft_mutable), "nfts_made": e.nft_made,
        "coins": e.coins, "holders": e.holders, "txs": e.txs,
    })
}

/// Categories newest first, a page at a time.
pub fn list(db: &ChainDb, c: u16, offset: usize, n: usize) -> Vec<Value> {
    let pre = ck(c, &[]);
    let rows = db.store(c).read(|r| r.scan_prefix_limit(NUM, &pre, offset.min(MAX_OFFSET) + n)).unwrap_or_default();
    rows.into_iter()
        .skip(offset.min(MAX_OFFSET))
        .filter_map(|(_, v)| {
            let cat: [u8; 32] = v.as_slice().try_into().ok()?;
            Some(entry_json(&cat, &entry(db, c, &cat)?))
        })
        .collect()
}

fn owner(p: &ChainParams, script: &[u8]) -> Value {
    json!(crate::address::address_of(script, p))
}

/// The addresses holding a category (in the order of their script ids), a page at a time.
pub fn holders(db: &ChainDb, p: &ChainParams, cat: &[u8; 32], offset: usize, n: usize) -> Vec<Value> {
    let c = p.chain_no;
    let pre = ck(c, cat);
    let rows = db.store(c).read(|r| r.scan_prefix_limit(BAL, &pre, offset.min(MAX_OFFSET) + n)).unwrap_or_default();
    rows.into_iter()
        .skip(offset.min(MAX_OFFSET))
        .map(|(_, v)| {
            let (ft, nfts, coins) = hold_decode(&v);
            let script = v.get(24..).unwrap_or(&[]);
            json!({"address": owner(p, script), "token_address": token_address(p, script), "amount": ft.to_string(), "nfts": nfts, "coins": coins})
        })
        .collect()
}

/// The unspent NFTs of a category, a page at a time (by coin), each with its capability, commitment and holder.
pub fn nfts(db: &ChainDb, p: &ChainParams, cat: &[u8; 32], offset: usize, n: usize) -> Vec<Value> {
    let c = p.chain_no;
    let pre = ck(c, cat);
    let rows = db.store(c).read(|r| r.scan_prefix_limit(NFT, &pre, offset.min(MAX_OFFSET) + n)).unwrap_or_default();
    rows.into_iter()
        .skip(offset.min(MAX_OFFSET))
        .filter_map(|(k, v)| {
            let at = pre.len();
            let txid = Hash256(k.get(at..at + 32)?.try_into().ok()?);
            let vout = u32::from_be_bytes(k.get(at + 32..at + 36)?.try_into().ok()?);
            let op = OutPoint { txid, vout };
            let coin = db.coin(p, &op).ok().flatten();
            let amount = coin.as_ref().and_then(|x| cashtoken::token(&x.script)).map(|t| t.amount).unwrap_or(0);
            Some(json!({"txid": txid.to_hex(), "vout": vout, "capability": capability_name(*v.first()?), "commitment": hex::encode(&v[1..]),
                        "amount": amount.to_string(), "owner": coin.map(|x| owner(p, &x.script)).unwrap_or(Value::Null)}))
        })
        .collect()
}

/// A category's activity, newest first: genesis, send, mint (an NFT made by a minting one) and burn.
pub fn activity(db: &ChainDb, c: u16, cat: &[u8; 32], offset: usize, n: usize) -> Vec<Value> {
    let pre = ck(c, cat);
    let rows = db.store(c).read(|r| r.scan_prefix_limit(TXS, &pre, offset.min(MAX_OFFSET) + n)).unwrap_or_default();
    rows.into_iter()
        .skip(offset.min(MAX_OFFSET))
        .filter_map(|(k, v)| {
            let at = pre.len();
            let h = !u32::from_be_bytes(k.get(at..at + 4)?.try_into().ok()?);
            let pos = !u32::from_be_bytes(k.get(at + 4..at + 8)?.try_into().ok()?);
            Some(json!({"height": h, "pos": pos, "txid": Hash256(v.get(..32)?.try_into().ok()?).to_hex(), "kind": kind_name(*v.get(32)?)}))
        })
        .collect()
}

/// What the addresses of these locking scripts hold, per category: fungible amount, NFTs, coins.
pub fn holdings(db: &ChainDb, p: &ChainParams, scripts: &[Vec<u8>]) -> Vec<Value> {
    let c = p.chain_no;
    let mut per: BTreeMap<[u8; 32], (u64, u64, u64)> = BTreeMap::new();
    for s in scripts {
        let pre = ck(c, &script_id(cashtoken::locking(s)));
        for (k, v) in db.store(c).read(|r| r.scan_prefix(ADDR, &pre)).unwrap_or_default() {
            let Some(cat) = k.get(pre.len()..pre.len() + 32).and_then(|x| <[u8; 32]>::try_from(x).ok()) else { continue };
            let (f, n, co) = hold_decode(&v);
            let x = per.entry(cat).or_default();
            x.0 += f;
            x.1 += n;
            x.2 += co;
        }
    }
    per.into_iter()
        .map(|(cat, (f, n, co))| {
            let e = entry(db, c, &cat);
            json!({"category": cat_hex(&cat), "amount": f.to_string(), "nfts": n, "coins": co, "number": e.as_ref().map(|e| e.number),
                   "ft_minted": e.as_ref().map(|e| e.ft_minted.to_string())})
        })
        .collect()
}

/// The coins of a category held by these locking scripts' addresses (from the index): outpoint and token.
pub fn coins_of(db: &ChainDb, p: &ChainParams, cat: &[u8; 32], limit: usize) -> Vec<(OutPoint, Token)> {
    let c = p.chain_no;
    let pre = ck(c, cat);
    db.store(c)
        .read(|r| r.scan_prefix_limit(COIN, &pre, limit))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| {
            let at = pre.len();
            let txid = Hash256(k.get(at..at + 32)?.try_into().ok()?);
            let vout = u32::from_be_bytes(k.get(at + 32..at + 36)?.try_into().ok()?);
            let bitfield = *v.first()?;
            let amount = u64_at(&v, 1) as i64;
            let commitment = v.get(30..)?.to_vec();
            Some((OutPoint { txid, vout }, Token { category: *cat, bitfield, commitment, amount }))
        })
        .collect()
}

/// The tokens a transaction's outputs carry (None where an output carries none), for the Explorer.
pub fn tx_tokens(tx: &Tx) -> Vec<Option<Value>> {
    tx.outputs.iter().map(|o| cashtoken::token(&o.script_pubkey).map(|t| token_json(&t))).collect()
}

#[cfg(test)]
mod tests;
