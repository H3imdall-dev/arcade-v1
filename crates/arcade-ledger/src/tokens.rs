//! PRC-20 (Pepecoin) and DRC-20 (Dogecoin, Flopcoin; "dgb-20" on DigiByte) tokens on ord, as
//! the existing arcades' ord_rules.py token_op + doginal_index.py _tokens/_token_op/_send.
//! Only new single-transaction inscriptions that landed in an output count (on Dogecoin not a
//! reinscription). A transfer inscription's first move sends the amount; invalid ops change
//! nothing. Amounts are kept in base units (amount * 10^dec) as u128 decimal strings.
//!
//! Tables (riding on ord.v1, same commit; C = chain number):
//!   tok.v1.tick    C|tick (lowercase)         -> JSON {shown, id, n, supply, lim, dec, minted, deployer, h}
//!   tok.v1.bal     C|owner (var)|tick         -> JSON {o: overall, t: transferable}
//!   tok.v1.holder  C|tick (var)|owner         -> same as bal (for holder lists)
//!   tok.v1.xfer    C|iid                      -> JSON {tick, amt, owner, reveal}

use crate::ord::{iid_str, Born, Moved, OrdHook};
use arcade_chain::params::ChainParams;
use arcade_chaindb::undo::Logged;
use arcade_chaindb::ChainDb;
use arcade_store::{KeyBuf, Result, TableDef};
use serde_json::{json, Value};

pub const TICK: &str = "tok.v1.tick";
pub const BAL: &str = "tok.v1.bal";
pub const HOLDER: &str = "tok.v1.holder";
pub const XFER: &str = "tok.v1.xfer";

const MAX_SUPPLY: u128 = u64::MAX as u128;

/// The token protocol of a chain: PRC-20 on Pepecoin, DRC-20 on Dogecoin, WJK-20 on
/// Wojakcoin (Martin 2026-11-10). Other chains have
/// their own, found as their ord indexes run; until one is added here a chain has none.
pub fn protocol(p: &ChainParams) -> Option<(&'static str, bool)> {
    match p.net {
        "main" | "test" => Some(("prc-20", false)),
        // dogereg: a Dogecoin-shaped test chain (tests/tokens_long.rs).
        "doge" | "dogetest" | "dogereg" => Some(("drc-20", false)),
        // DGB-20: DigiByte's DRC-20 under its own name ({"p":"dgb-20",...}, the notes on DigiByte since block
        // 20,673,796: deploys of digi, byte, frog and "digi " and their mints), so DRC-20 rules.
        "dgb" => Some(("dgb-20", false)),
        "wjk" => Some(("wjk-20", false)),
        // SHC-20: Shibacoin's DRC-20 under its own name (wonky-ord-shibacoin src/drc20/params.rs: PROTOCOL_LITERAL
        // "shc-20"), so DRC-20 rules.
        "shic" => Some(("shc-20", false)),
        // LTC-20: Litecoin's fork of BRC-20 (ord20-indexer, github.com/ynohtna92/ord20-indexer): read as BRC-20 is.
        "ltc" | "ltctest" | "ltcreg" => Some(("ltc-20", true)),
        // BRC-20 on Bitcoin, as the OPI indexer (github.com/bestinslot-xyz/OPI) reads it: LTC-20's rules, plus
        // [`BRC20_SELF_MINT_FROM`] and no vindicated inscription.
        "btc" | "btctest" => Some(("brc-20", true)),
        _ => None,
    }
}

/// BRC-20's 5-byte ticks: from this Bitcoin block on, a deploy of a 5-byte tick with "self_mint": "true" counts, and
/// only inscriptions whose parent is that deploy inscription mint it ("max" or "lim" "0": as much as a u64 holds).
/// A 5-byte tick at a lower height, or without self_mint, is not an operation.
pub const BRC20_SELF_MINT_FROM: u32 = 837_090;

/// Whether a BRC-20 inscription at `height` may name a 5-byte tick.
pub fn brc20_five(proto: &str, height: u32) -> bool {
    proto == "brc-20" && height >= BRC20_SELF_MINT_FROM
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Num {
    pub m: u128,
    pub scale: u32,
}

/// ^[0-9]+(\.[0-9]+)?$, at most 18 decimals.
pub fn num(s: &str) -> Option<Num> {
    let (i, f) = match s.split_once('.') {
        Some((i, f)) => (i, f),
        None => (s, ""),
    };
    if i.is_empty() || !i.bytes().all(|b| b.is_ascii_digit()) || (s.contains('.') && f.is_empty()) || !f.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if f.len() > 18 {
        return None;
    }
    let digits = format!("{i}{f}");
    let m: u128 = digits.trim_start_matches('0').parse().unwrap_or(0);
    if digits.trim_start_matches('0').len() > 38 {
        return None;
    }
    Some(Num { m, scale: f.len() as u32 })
}

fn p10(n: u32) -> Option<u128> {
    10u128.checked_pow(n)
}

impl Num {
    fn is_whole(&self) -> bool {
        self.m % p10(self.scale).unwrap() == 0
    }
    fn whole(&self) -> u128 {
        self.m / p10(self.scale).unwrap()
    }
    /// value <= x (an integer)?
    fn le_int(&self, x: u128) -> bool {
        match x.checked_mul(p10(self.scale).unwrap()) {
            Some(v) => self.m <= v,
            None => true,
        }
    }
    /// value * 10^dec, which must be integral.
    pub fn units(&self, dec: u32) -> Option<u128> {
        if self.scale <= dec {
            self.m.checked_mul(p10(dec - self.scale)?)
        } else {
            let d = p10(self.scale - dec)?;
            (self.m % d == 0).then(|| self.m / d)
        }
    }
}

pub enum Op {
    /// `self_mint`: "self_mint": "true" (BRC-20's 5-byte ticks; read on no other protocol).
    Deploy { tick: String, max: String, lim: Option<String>, dec: Option<String>, self_mint: bool },
    Mint { tick: String, amt: String },
    Transfer { tick: String, amt: String },
}

/// DRC-20's extended ticks on Dogecoin (github.com/thedoginalsexplorer/drc-20 SPEC.md, its reference indexer's
/// EXTENDED_TICK_ACTIVATION_HEIGHT; announced by DPAY 2026-12-12): a tick of 1, 2, 3, 5 or 6 bytes counts in an
/// inscription from this block on; one at a lower height is not an operation at all. 4-byte ticks count as always.
pub const DRC20_LONG_TICKS_FROM: u32 = 6_495_900;

/// The block from which chain `p`'s DRC-20 reads ticks of 1 to 6 bytes; None where it never does.
pub fn long_ticks_from(p: &ChainParams) -> Option<u32> {
    match p.net {
        "doge" => Some(DRC20_LONG_TICKS_FROM),
        // The Dogecoin-shaped test chain (tests/tokens_long.rs).
        "dogereg" => Some(5),
        _ => None,
    }
}

/// Whether an inscription at `height` on chain `p` may name a DRC-20 tick of 1 to 6 bytes.
pub fn long_ticks(p: &ChainParams, height: u32) -> bool {
    long_ticks_from(p).is_some_and(|h| height >= h)
}

/// A tick's length: 4 bytes for PRC-20 and DRC-20; WJK-20 ticks are 1 to 16 characters
/// (its deploys use 3 to 8: wojak, awojak, ananwojk, wjk, ...; Martin 2026-11-10). With `long` (DRC-20 on
/// Dogecoin from [`DRC20_LONG_TICKS_FROM`]) a DRC-20 tick is 1 to 6 bytes as inscribed (counted before case
/// folding) and holds no "|" (SPEC.md); a 4-byte one is read as before.
fn tick_ok(proto: &str, long: bool, tick: &str) -> bool {
    match proto {
        "wjk-20" => (1..=16).contains(&tick.chars().count()),
        _ if tick.len() == 4 => true,
        "drc-20" if long => (1..=6).contains(&tick.len()) && !tick.contains('|'),
        // With `long` = [`brc20_five`]: whether the 5-byte tick was deployed self_mint is the deploy's to say.
        "brc-20" if long => tick.len() == 5,
        _ => false,
    }
}

/// Whether a DRC-20 tick counts only under the long-tick rule: the ones an arcade on the 4-byte rule left out
/// ([`catch_up_long_ticks`]).
fn long_only(tick: &str) -> bool {
    tick.len() != 4
}

/// [`token_op_at`] under the 4-byte rule.
pub fn token_op(proto: &str, brc: bool, ctype: &str, body: &[u8]) -> Option<Op> {
    token_op_at(proto, brc, false, ctype, body)
}

/// The token operation an inscription's body is, if any; `long`: DRC-20 ticks of 1 to 6 bytes count
/// ([`long_ticks`] at the inscription's height).
pub fn token_op_at(proto: &str, brc: bool, long: bool, ctype: &str, body: &[u8]) -> Option<Op> {
    let text = std::str::from_utf8(body).ok()?;
    if text.chars().count() < 40 && !brc {
        return None;
    }
    if !(ctype.starts_with("text/plain") || ctype.starts_with("application/json")) {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    let o = v.as_object()?;
    if o.get("p")?.as_str()? != proto {
        return None;
    }
    let tick = o.get("tick")?.as_str()?;
    if !tick_ok(proto, long, tick) {
        return None;
    }
    let tick = tick.to_string();
    let opt = |k: &str| -> Option<Option<String>> {
        match o.get(k) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.clone())),
            _ => None,
        }
    };
    match o.get("op")?.as_str()? {
        "deploy" => {
            let self_mint = proto == "brc-20" && o.get("self_mint").and_then(|v| v.as_str()) == Some("true");
            if proto == "brc-20" && tick.len() == 5 && !self_mint {
                return None;
            }
            Some(Op::Deploy { tick, max: o.get("max")?.as_str()?.to_string(), lim: opt("lim")?, dec: opt("dec")?, self_mint })
        }
        "mint" => Some(Op::Mint { tick, amt: o.get("amt")?.as_str()?.to_string() }),
        "transfer" => Some(Op::Transfer { tick, amt: o.get("amt")?.as_str()?.to_string() }),
        _ => None,
    }
}

fn k_tick(c: u16, t: &str) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(t.as_bytes()).done()
}

fn get_json(l: &Logged, table: &str, key: &[u8]) -> Result<Option<Value>> {
    Ok(l.get(table, key)?.and_then(|v| serde_json::from_slice(&v).ok()))
}

fn big(v: &Value) -> u128 {
    v.as_str().and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// An owner as the balance rows name it: its address, or the hex of a script that has none. A script whose hex is
/// over 255 bytes (a bare multisig of long keys) is named by its hash, so what it holds is still counted.
pub fn owner_name(owner: &str) -> std::borrow::Cow<'_, str> {
    use sha2::Digest;
    if owner.len() <= 255 {
        return owner.into();
    }
    format!("script:{}", hex::encode(sha2::Sha256::digest(owner.as_bytes()))).into()
}

fn bal(l: &Logged, c: u16, owner: &str, tick: &str) -> Result<(u128, u128)> {
    let key = KeyBuf::new().u16(c).var(owner_name(owner).as_bytes()).bytes(tick.as_bytes()).done();
    Ok(get_json(l, BAL, &key)?.map(|v| (big(&v["o"]), big(&v["t"]))).unwrap_or((0, 0)))
}

fn set_bal(l: &Logged, c: u16, owner: &str, tick: &str, o: u128, t: u128) -> Result<()> {
    let owner = owner_name(owner);
    if tick.len() > 255 {
        return Ok(());
    }
    let v = json!({"o": o.to_string(), "t": t.to_string()}).to_string();
    let k1 = KeyBuf::new().u16(c).var(owner.as_bytes()).bytes(tick.as_bytes()).done();
    let k2 = KeyBuf::new().u16(c).var(tick.as_bytes()).bytes(owner.as_bytes()).done();
    l.put(BAL, &k1, v.as_bytes())?;
    l.put(HOLDER, &k2, v.as_bytes())
}

pub struct TokensHook {
    /// Shared storage: only ticks in these groups (sha256(tick)[0] % 64); None = all.
    pub groups: Option<Vec<u8>>,
}

pub fn tick_group(tick: &str) -> u8 {
    use sha2::Digest;
    sha2::Sha256::digest(tick.to_lowercase().as_bytes())[0] % 64
}

fn op_tick(op: &Op) -> &str {
    match op {
        Op::Deploy { tick, .. } | Op::Mint { tick, .. } | Op::Transfer { tick, .. } => tick,
    }
}

impl TokensHook {
    fn apply(&self, l: &Logged, c: u16, b: &Born, owner: &str, op: Op) -> Result<()> {
        let tick_of = |t: &str| t.to_lowercase();
        match op {
            Op::Deploy { tick, max, lim, dec, self_mint } => {
                let t = tick_of(&tick);
                if l.get(TICK, &k_tick(c, &t))?.is_some() {
                    return Ok(()); // duplicate tick
                }
                let dec_s = dec.filter(|d| !d.is_empty()).unwrap_or_else(|| "18".into());
                let Some(d) = num(&dec_s) else { return Ok(()) };
                if !d.is_whole() || d.whole() > 18 {
                    return Ok(());
                }
                let dec = d.whole() as u32;
                let Some(mut supply) = num(&max) else { return Ok(()) };
                let lim_s = lim.filter(|x| !x.is_empty()).unwrap_or(max.clone());
                let Some(mut limit) = num(&lim_s) else { return Ok(()) };
                // A self_mint deploy's "0": as much as a u64 holds.
                let all = Num { m: MAX_SUPPLY, scale: 0 };
                if self_mint && supply.m == 0 {
                    supply = all;
                }
                if self_mint && limit.m == 0 {
                    limit = supply;
                }
                for x in [&supply, &limit] {
                    if x.m == 0 || !x.le_int(MAX_SUPPLY) {
                        return Ok(());
                    }
                }
                let (Some(su), Some(li)) = (supply.units(dec), limit.units(dec)) else { return Ok(()) };
                let mut row = json!({"shown": tick, "id": iid_str(b.iid), "n": b.number, "supply": su.to_string(), "lim": li.to_string(),
                                 "dec": dec, "minted": "0", "deployer": owner, "h": b.height});
                if self_mint {
                    row["self_mint"] = json!(true);
                }
                l.put(TICK, &k_tick(c, &t), row.to_string().as_bytes())
            }
            op => {
                let (t, amt, mint) = match op {
                    Op::Mint { tick, amt } => (tick_of(&tick), amt, true),
                    Op::Transfer { tick, amt } => (tick_of(&tick), amt, false),
                    Op::Deploy { .. } => unreachable!(),
                };
                let Some(mut info) = get_json(l, TICK, &k_tick(c, &t))? else { return Ok(()) };
                let dec = info["dec"].as_u64().unwrap_or(18) as u32;
                let Some(a) = num(&amt) else { return Ok(()) };
                if a.scale > dec {
                    return Ok(());
                }
                let Some(mut units) = a.units(dec) else { return Ok(()) };
                let supply = big(&info["supply"]);
                let (o, tr) = bal(l, c, owner, &t)?;
                if mint {
                    // A self_mint tick: minted only by a child of its deploy inscription.
                    if info["self_mint"] == true && b.parent.map(|p| iid_str(&p)).as_deref() != info["id"].as_str() {
                        return Ok(());
                    }
                    let minted = big(&info["minted"]);
                    if units == 0 || units > big(&info["lim"]) || minted >= supply {
                        return Ok(());
                    }
                    units = units.min(supply - minted);
                    set_bal(l, c, owner, &t, o + units, tr)?;
                    info["minted"] = json!((minted + units).to_string());
                    l.put(TICK, &k_tick(c, &t), info.to_string().as_bytes())
                } else {
                    if units == 0 || units > supply || o.saturating_sub(tr) < units {
                        return Ok(());
                    }
                    set_bal(l, c, owner, &t, o, tr + units)?;
                    let x = json!({"tick": t, "amt": units.to_string(), "owner": owner, "reveal": b.txid.to_hex()});
                    l.put(XFER, &KeyBuf::new().u16(c).bytes(b.iid).done(), x.to_string().as_bytes())
                }
            }
        }
    }
}

impl OrdHook for TokensHook {
    fn name(&self) -> &'static str {
        "tokens"
    }
    fn tables(&self) -> Vec<TableDef> {
        vec![TableDef::plain(TICK), TableDef::plain(BAL), TableDef::plain(HOLDER), TableDef::plain(XFER)]
    }
    fn born(&self, l: &Logged, c: u16, b: &Born) -> Result<()> {
        let Some(owner) = &b.landed else { return Ok(()) };
        if b.pieces != 1 || (b.params.net == "doge" && b.reinscription) {
            return Ok(());
        }
        let Some((proto, brc)) = protocol(b.params) else { return Ok(()) };
        // BRC-20 leaves out inscriptions born cursed and numbered after the jubilee (OPI's cursed_for_brc20).
        if proto == "brc-20" && b.vindicated {
            return Ok(());
        }
        let long = long_ticks(b.params, b.height);
        if long && l.get(crate::ord::STATE, &long_mark_key(c))?.is_none() {
            // Read with the long-tick rule from here: never read again (catch_up_long_ticks).
            l.put(crate::ord::STATE, &long_mark_key(c), &b.height.to_be_bytes())?;
        }
        match token_op_at(proto, brc, long || brc20_five(proto, b.height), b.ctype, b.body) {
            Some(op) if self.groups.as_ref().is_none_or(|g| g.contains(&tick_group(op_tick(&op)))) => self.apply(l, c, b, owner, op),
            _ => Ok(()),
        }
    }
    fn moved(&self, l: &Logged, c: u16, m: &Moved) -> Result<()> {
        let xk = KeyBuf::new().u16(c).bytes(m.iid).done();
        let Some(note) = get_json(l, XFER, &xk)? else { return Ok(()) };
        if note["reveal"].as_str() != Some(&m.from_txid.to_hex()) {
            return Ok(());
        }
        let t = note["tick"].as_str().unwrap_or("").to_string();
        let units = big(&note["amt"]);
        let from = note["owner"].as_str().unwrap_or("").to_string();
        let to = m.to.clone().unwrap_or(from.clone());
        let (o, tr) = bal(l, c, &from, &t)?;
        if o < units || tr < units {
            return Ok(()); // nothing happens; the note is kept
        }
        set_bal(l, c, &from, &t, o - units, tr - units)?;
        let (o2, t2) = bal(l, c, &to, &t)?;
        set_bal(l, c, &to, &t, o2 + units, t2)?;
        l.del(XFER, &xk)
    }
}

// ---------------- reads ----------------

/// A live transfer note (inscribed, not moved yet): {tick, amt, owner, reveal}, by its inscription id.
pub fn note(db: &ChainDb, c: u16, iid: &[u8; 36]) -> Option<Value> {
    let raw = db.store(c).read(|r| r.get(XFER, &KeyBuf::new().u16(c).bytes(iid).done())).ok().flatten()?;
    serde_json::from_slice(&raw).ok()
}

pub fn tick(db: &ChainDb, c: u16, t: &str) -> Option<Value> {
    db.store(c).read(|r| r.get(TICK, &k_tick(c, &t.to_lowercase()))).ok()?.and_then(|v| serde_json::from_slice(&v).ok())
}

/// Balances of an owner: [(tick, overall, transferable)] in base units.
pub fn balances(db: &ChainDb, c: u16, owner: &str) -> Vec<(String, String, String)> {
    let pre = KeyBuf::new().u16(c).var(owner_name(owner).as_bytes()).done();
    db.store(c)
        .read(|r| r.scan_prefix(BAL, &pre))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| {
            let v: Value = serde_json::from_slice(&v).ok()?;
            Some((String::from_utf8_lossy(&k[pre.len()..]).into_owned(), v["o"].as_str()?.into(), v["t"].as_str()?.into()))
        })
        .collect()
}

pub fn tick_count(db: &ChainDb, c: u16) -> u64 {
    // Counted with the cursor alone: no row is copied out.
    db.store(c).read(|r| r.sum_prefix(TICK, &KeyBuf::new().u16(c).done(), None, usize::MAX)).map(|(n, _, _)| n).unwrap_or(0)
}

// ---------------- long ticks on an index already past their height ----------------

/// That an arcade's tokens rider has DRC-20's long ticks, in the ord state table (so it goes with the ord index,
/// and with a copy of it): written by the rider at the first inscription it reads from [`long_ticks_from`] on, or by
/// [`catch_up_long_ticks`] when it read the stretch again; the height (u32) where that happened. Without it an ord
/// index past the height was read under the 4-byte rule.
const LONG_MARK: &[u8] = b"tok-long";

fn long_mark_key(c: u16) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(LONG_MARK).done()
}

/// What [`catch_up_long_ticks`] did.
#[derive(Debug, Default, PartialEq)]
pub struct LongCatchUp {
    /// The ord index's height when it ran (the stretch re-read ends there).
    pub upto: u32,
    /// Long-tick operations applied (deploys, mints, transfer notes).
    pub ops: u64,
    /// Transfer notes among them already moved by then, their move applied too.
    pub moved: u64,
    /// Inscriptions in the stretch whose record or bytes weren't here (Shared storage, a copied index): left out.
    pub missing: u64,
}

/// An arcade whose ord index (with the tokens rider) already read past [`long_ticks_from`] under the 4-byte rule left
/// out every DRC-20 operation on a 1-to-6-byte tick in that stretch. Before the ord index runs again, read the
/// stretch's inscriptions for those operations alone, in block order (births by number; a transfer note's first
/// move, when it is in the stretch, after the births of its block), and apply them as the rider would have. Done
/// once: the mark records it (as the rider's own does on an index that reached the height with the rule). Nothing to
/// do when the index hasn't reached the height. Call it with the ord indexer not registered (the stretch must not
/// grow while it runs).
pub fn catch_up_long_ticks(db: &ChainDb, p: &ChainParams, groups: Option<Vec<u8>>) -> Result<Option<LongCatchUp>> {
    let c = p.chain_no;
    let Some(from) = long_ticks_from(p) else { return Ok(None) };
    let Some((proto, brc)) = protocol(p) else { return Ok(None) };
    // No ord index yet, or one not there yet: the rider reads the long ticks itself as it gets there.
    let Some(upto) = db.indexed_to(c, "ord.v1").ok().flatten().filter(|&h| h >= from) else { return Ok(None) };
    if db.store(c).read(|r| r.get(crate::ord::STATE, &long_mark_key(c))).ok().flatten().is_some() {
        return Ok(None);
    }
    let hook = TokensHook { groups };
    let mut out = LongCatchUp { upto, ..Default::default() };
    // The stretch's inscriptions: numbers down from the newest while their height is in it.
    let next = crate::ord::count(db, c);
    let tx_of = |h: &arcade_chain::Hash256| db.tx_raw(p, h).ok().flatten().and_then(|(raw, _)| arcade_chain::Tx::parse_with(&raw, &p.format).ok());
    // (height, 0 = birth / 1 = first move, number) -> what to apply.
    enum Ev {
        Born { iid: [u8; 36], number: u64, height: u32, ctype: String, body: Vec<u8>, txid: arcade_chain::Hash256, landed: Option<String> },
        Moved { iid: [u8; 36], from: arcade_chain::Hash256, txid: arcade_chain::Hash256, to: Option<String> },
    }
    let mut evs: Vec<((u32, u8, u64), Ev)> = Vec::new();
    let mut n = next;
    while n > 1 {
        n -= 1;
        let Some(iid) = db.ord_read(c, |o| o.num(n))? else { out.missing += 1; continue };
        let Ok(iid) = <[u8; 36]>::try_from(iid.as_slice()) else { continue };
        let Some(rec) = db.ord_read(c, |o| o.insc(&iid))?.and_then(|v| serde_json::from_slice::<Value>(&v).ok()) else {
            out.missing += 1;
            continue;
        };
        let h = rec["h"].as_u64().unwrap_or(0) as u32;
        if h < from {
            break;
        }
        if h > upto {
            continue; // read by the rider itself
        }
        // As the rider: one piece, not a Dogecoin reinscription, text or JSON, small.
        let ct = rec["ct"].as_str().unwrap_or("").to_string();
        if rec["pieces"].as_u64().unwrap_or(1) != 1 || rec["re"].is_number() || rec["size"].as_u64().unwrap_or(0) > 4096
            || !(ct.starts_with("text/plain") || ct.starts_with("application/json"))
        {
            continue;
        }
        let Ok(body) = crate::ord::body_of(p, &rec, &tx_of) else { out.missing += 1; continue };
        let Some(op) = token_op_at(proto, brc, true, &ct, &body) else { continue };
        if !long_only(op_tick(&op)) {
            continue; // the 4-byte rule read it already
        }
        let Some(txid) = rec["txs"].get(0).and_then(|t| t.as_str()).and_then(|t| arcade_chain::Hash256::from_hex(t).ok()) else { continue };
        let Some(reveal) = tx_of(&txid) else { out.missing += 1; continue };
        // Where it landed: sat 0 of the reveal's first input, at the start of its first output with a value.
        let landing = reveal.outputs.iter().position(|o| o.value > 0);
        let landed = landing.map(|v| crate::ord::holder(p, &reveal.outputs[v].script_pubkey));
        if let (Op::Transfer { .. }, Some(v)) = (&op, landing) {
            // A transfer note's first move, if it is in the stretch: where offset 0 of that coin goes.
            let op_out = arcade_chain::OutPoint { txid, vout: v as u32 };
            if let Some((b, pos, vin)) = db.spender(p, &op_out).ok().flatten() {
                let mh = db.block_height_of(c, b).ok().flatten().unwrap_or(u32::MAX);
                if mh <= upto {
                    let Some(spend) = db.tx_at(p, b, pos).ok().flatten() else { out.missing += 1; continue };
                    let mut at = 0u64;
                    for i in spend.inputs.iter().take(vin as usize) {
                        at += tx_of(&i.prevout.txid).and_then(|t| t.outputs.get(i.prevout.vout as usize).map(|o| o.value)).unwrap_or(0);
                    }
                    let mut end = 0u64;
                    let mut to = None;
                    for o in &spend.outputs {
                        end += o.value;
                        if at < end {
                            to = Some(crate::ord::holder(p, &o.script_pubkey));
                            break;
                        }
                    }
                    evs.push(((mh, 1, n), Ev::Moved { iid, from: txid, txid: spend.txid, to }));
                }
            }
        }
        evs.push(((h, 0, n), Ev::Born { iid, number: n, height: h, ctype: ct, body, txid, landed }));
    }
    evs.sort_by_key(|(k, _)| *k);
    db.store(c).write(|w| {
        let l = Logged::new(w);
        for (_, ev) in &evs {
            match ev {
                Ev::Born { iid, number, height, ctype, body, txid, landed } => {
                    let b = Born { params: p, iid, number: *number, height: *height, ctype, body, pieces: 1, txid, landed: landed.clone(), at: None, reinscription: false, signer: None,
                                   vindicated: false, parent: None };
                    hook.born(&l, c, &b)?;
                    out.ops += 1;
                }
                Ev::Moved { iid, from, txid, to } => {
                    hook.moved(&l, c, &Moved { params: p, iid, from_txid: from, txid, to: to.clone(), height: 0, tx: None, at: None })?;
                    out.moved += 1;
                }
            }
        }
        w.put(crate::ord::STATE, &long_mark_key(c), &upto.to_be_bytes())
    })?;
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nums() {
        assert_eq!(num("1.50"), Some(Num { m: 150, scale: 2 }));
        assert_eq!(num("1."), None);
        assert_eq!(num(".5"), None);
        assert_eq!(num("69000000000").unwrap().units(18), Some(69_000_000_000u128 * 10u128.pow(18)));
        assert!(num("18446744073709551616").map(|n| !n.le_int(MAX_SUPPLY)).unwrap());
        // DGB-20 on DigiByte: real notes from the chain (a mint of "Digi", the deploy of "byte"), read under DRC-20 rules;
        // a DRC-20 note there is not DigiByte's protocol.
        let dgb = arcade_chain::params::by_key("dgb").unwrap();
        assert_eq!(protocol(dgb), Some(("dgb-20", false)));
        assert!(matches!(token_op("dgb-20", false, "text/plain;charset=utf-8", br#"{"p":"dgb-20","op":"mint","tick":"Digi","amt":"1000"}"#), Some(Op::Mint { .. })));
        assert!(matches!(token_op("dgb-20", false, "text/plain", br#"{"p":"dgb-20","op":"deploy","tick":"byte","max":"21000000","lim":"1000"}"#), Some(Op::Deploy { .. })));
        assert!(token_op("dgb-20", false, "text/plain", br#"{"p":"drc-20","op":"mint","tick":"DIGI","amt":"1000"}"#).is_none());
        let body = br#"{"p":"prc-20","op":"deploy","tick":"lord","max":"69","lim":"1"}"#;
        assert!(matches!(token_op("prc-20", false, "text/plain;charset=utf-8", body), Some(Op::Deploy { .. })));
        // WJK-20: ticks of 1 to 16 characters; PRC-20 keeps 4.
        let mint = br#"{"p":"wjk-20","op":"mint","tick":"wojak","amt":"1000"}"#;
        assert!(matches!(token_op("wjk-20", false, "text/plain", mint), Some(Op::Mint { .. })));
        let deploy = b"{\n  \"p\": \"wjk-20\",\n  \"op\": \"deploy\",\n  \"tick\": \"ananwojk\",\n  \"max\": \"44400000\",\n  \"lim\": \"111\"\n}";
        assert!(matches!(token_op("wjk-20", false, "text/plain", deploy), Some(Op::Deploy { .. })));
        assert!(token_op("wjk-20", false, "text/plain", br#"{"p":"wjk-20","op":"mint","tick":"abcdefghijklmnopq","amt":"1"}"#).is_none());
        assert!(token_op("prc-20", false, "text/plain", br#"{"p":"prc-20","op":"mint","tick":"wojak","amt":"1000"}"#).is_none());
    }

    /// BRC-20 on Bitcoin: 4-byte ticks as LTC-20; a vindicated inscription counts for nothing; 5-byte ticks only from
    /// BRC20_SELF_MINT_FROM, only deployed self_mint ("0" = a u64's worth), and minted only by the deploy's children.
    #[test]
    fn brc20_ticks_self_mint_and_vindicated() {
        let p = arcade_chain::params::by_key("btc").unwrap();
        assert_eq!(protocol(p), Some(("brc-20", true)));
        let ltc = arcade_chain::params::by_key("ltc").unwrap();
        assert_eq!(protocol(ltc), Some(("ltc-20", true)), "LTC-20 unchanged");
        let dir = tempfile::tempdir().unwrap();
        let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        let c = p.chain_no;
        db.add_indexer(c, std::sync::Arc::new(crate::ord::OrdIndexer::new(&["tokens"]))).unwrap();
        let hook = TokensHook { groups: None };
        let txid = arcade_chain::Hash256::ZERO;
        let mut n = 0u64;
        let mut go = |height: u32, who: &str, body: &str, vindicated: bool, parent: Option<[u8; 36]>| -> [u8; 36] {
            n += 1;
            let mut iid = [0u8; 36];
            iid[..8].copy_from_slice(&n.to_be_bytes());
            let b = Born { params: p, iid: &iid, number: n, height, ctype: "text/plain;charset=utf-8", body: body.as_bytes(), pieces: 1,
                           txid: &txid, landed: Some(who.into()), at: None, reinscription: false, signer: None, vindicated, parent };
            db.store(c).write(|w| hook.born(&Logged::new(w), c, &b)).unwrap();
            iid
        };
        let e18 = |x: u128| (x * 10u128.pow(18)).to_string();
        let bal = |who: &str, t: &str| balances(&db, c, who).into_iter().find(|b| b.0 == t).map(|b| b.1);

        go(779_832, "A", r#"{"p":"brc-20","op":"deploy","tick":"ordi","max":"21000000","lim":"1000"}"#, false, None);
        go(779_900, "A", r#"{"p":"brc-20","op":"mint","tick":"ordi","amt":"1000"}"#, false, None);
        go(824_600, "A", r#"{"p":"brc-20","op":"mint","tick":"ordi","amt":"1000"}"#, true, None);
        assert_eq!(bal("A", "ordi"), Some(e18(1000)), "the vindicated mint counts for nothing");
        assert!(go(800_000, "B", r#"{"p":"ltc-20","op":"mint","tick":"ordi","amt":"1"}"#, false, None) != [0; 36]);
        assert_eq!(bal("B", "ordi"), None, "another protocol's note");

        go(837_000, "A", r#"{"p":"brc-20","op":"deploy","tick":"early","max":"0","self_mint":"true"}"#, false, None);
        assert!(tick(&db, c, "early").is_none(), "5-byte before the height");
        go(840_000, "A", r#"{"p":"brc-20","op":"deploy","tick":"plain","max":"100","lim":"10"}"#, false, None);
        assert!(tick(&db, c, "plain").is_none(), "5-byte without self_mint");
        let dep = go(840_000, "A", r#"{"p":"brc-20","op":"deploy","tick":"Dummy","max":"0","self_mint":"true"}"#, false, None);
        let row = tick(&db, c, "dummy").unwrap();
        assert_eq!(row["supply"], json!(e18(u64::MAX as u128)), "max 0: a u64's worth");
        assert_eq!(row["lim"], row["supply"]);
        go(840_001, "B", r#"{"p":"brc-20","op":"mint","tick":"dummy","amt":"5"}"#, false, None);
        go(840_001, "B", r#"{"p":"brc-20","op":"mint","tick":"dummy","amt":"5"}"#, false, Some([9; 36]));
        assert_eq!(bal("B", "dummy"), None, "no parent, or another parent: no mint");
        go(840_002, "A", r#"{"p":"brc-20","op":"mint","tick":"dummy","amt":"5"}"#, false, Some(dep));
        assert_eq!(bal("A", "dummy"), Some(e18(5)), "a child of the deploy mints");
        // 4-byte ticks never need self_mint, and a 6-byte one is not BRC-20.
        go(840_003, "A", r#"{"p":"brc-20","op":"deploy","tick":"sixsix","max":"0","self_mint":"true"}"#, false, None);
        assert!(tick(&db, c, "sixsix").is_none());
    }
}
