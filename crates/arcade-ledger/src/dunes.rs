//! Dunes, Dogecoin's runes-style fungible tokens (docs/DUNES.md).
//!
//! A transaction carries at most one dunestone: the first output whose script is `OP_RETURN`,
//! then the push `"D"`, then data pushes, concatenated and read as 128-bit varints. Balances live
//! on coins. The rules are those of the reference indexer (ord-with-dunes: `src/dunes/*`,
//! `src/index/updater/dune_updater.rs`), quirks included (docs/DUNES.md, Rules), so balances agree with every
//! other dunes indexer:
//!
//! * R1: an edict naming output == the number of outputs ("split") is skipped;
//! * R2: varints saturate and never fail; a truncated last integer counts as read;
//! * R3: an `OP_RETURN` whose next element isn't the push `"D"` is skipped for the next output;
//! * R4: a script that can't be parsed while looking (a push running off its end) means no
//!   dunestone at all;
//! * R5: an edict id delta overflow saturates, and the edict is then checked as any other.
//!
//! Tables (add-on, undo-logged with each block; journaled as family DUNES; C = chain number):
//!   dune.v2.meta     C|id u128            -> entry (binary v1)
//!   dune.v2.name     C|dune u128          -> id u128
//!   dune.v2.num      C|number u64         -> id u128
//!   dune.v2.out      C|txid|vout u32      -> varint pairs (id, amount), by id
//!   dune.v2.hold     C|id u128|txid|vout  -> amount varint
//!   dune.v2.etch_tx  C|txid               -> id u128
//!   dune.v2.ev       C|height|tx|n        -> kind u8|id u128|txid 32|amount varint[|vout varint]
//!   dune.v2.by_dune  C|id u128|!height|!tx|!n -> ()   (each number's bits flipped: a dune's newest event first)
//!   dune.v2.stat     C|id u128            -> holders u64|events u64 (the coins holding it; its by_dune rows)
//!   dune.v2.state    C|"count" / "reserved" -> u64
//! An id is `height << 16 | tx index` (text `BLOCK:TX`); txids are in internal byte order.
//!
//! Version 2 (2026-12-07, the review of the first index; an arcade that ran `dune.v1` builds this one afresh, see
//! [`V1_INDEX`]). What changed, and why:
//! * A transfer event is written only for what an edict put on an output. Balances that only pass through to the
//!   default or pointer output leave no event: version 1 wrote two rows per dune on the coin for every spend, so
//!   one coin holding 100,000 cheaply etched dunes made each 200-byte spend of it cost 200,000 event rows, kept
//!   for good. The balances themselves (`out`, `hold`) still move with the coin, as they must.
//! * `stat` keeps each dune's holder and event counts, so no reader counts rows; `by_dune` sorts newest first, so
//!   a page of a dune's activity is a seek, not a read of every key.
//! * A bulk build reads coinbases ([`Bulk::coinbase`]), as the walk and the reference do; a `dune.v1` built in
//!   bulk never did.

use crate::address::address_of;
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, OutPoint, Tx};
use arcade_chaindb::undo::Logged;
use arcade_chaindb::{BlockCtx, Bulk, ChainDb, Indexer, SparseCtx};
use arcade_store::key::be_u32;
use arcade_store::{KeyBuf, Result, TableDef};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Dogecoin mainnet's first dunes height (ord-with-dunes `Chain::first_dune_height`).
pub const START_DOGE: u32 = 5_084_000;
pub const INDEX: &str = "dune.v2";
pub const META: &str = "dune.v2.meta";
pub const NAME: &str = "dune.v2.name";
pub const NUM: &str = "dune.v2.num";
pub const OUT: &str = "dune.v2.out";
pub const HOLD: &str = "dune.v2.hold";
pub const ETCH_TX: &str = "dune.v2.etch_tx";
pub const EV: &str = "dune.v2.ev";
pub const BY_DUNE: &str = "dune.v2.by_dune";
pub const STAT: &str = "dune.v2.stat";
pub const STATE: &str = "dune.v2.state";
pub const TABLES: &[&str] = &[META, NAME, NUM, OUT, HOLD, ETCH_TX, EV, BY_DUNE, STAT, STATE];
/// The first index (2026-12-04 to 2026-12-07) and its tables: never read. An arcade that ran it builds
/// [`INDEX`] from the first dune height again and deletes these rows (arcaded::chains, where the index is added).
pub const V1_INDEX: &str = "dune.v1";
pub const V1_TABLES: &[&str] =
    &["dune.v1.meta", "dune.v1.name", "dune.v1.num", "dune.v1.out", "dune.v1.hold", "dune.v1.etch_tx", "dune.v1.ev", "dune.v1.by_dune", "dune.v1.state"];
/// The rows a reader skips for an `offset` at most ([`holders`], [`events`]): a deeper page is asked for by
/// the last row seen ([`holders_after`], [`events_before`]), which is a seek whatever its depth.
pub const MAX_OFFSET: usize = 10_000;

pub const CLAIM_BIT: u128 = 1 << 48;
pub const MAX_DIVISIBILITY: u8 = 38;
pub const MAX_LIMIT: u128 = u64::MAX as u128;
pub const MAX_SPACERS: u32 = 0x07ff_ffff;
pub const RESERVED: u128 = 6_402_364_363_415_443_603_228_541_259_936_211_926;
/// The reference uses the bitcoin crate's SUBSIDY_HALVING_INTERVAL (210,000) times ten.
const HALVING_10X: u32 = 2_100_000;
/// The largest push a script element may hold (the payload is pushed in pieces of this size).
const MAX_PUSH: usize = 520;
const STEPS: [u128; 28] = [
    0,
    26,
    702,
    18278,
    475254,
    12356630,
    321272406,
    8353082582,
    217180147158,
    5646683826134,
    146813779479510,
    3817158266467286,
    99246114928149462,
    2580398988131886038,
    67090373691429037014,
    1744349715977154962390,
    45353092615406029022166,
    1179180408000556754576342,
    30658690608014475618984918,
    797125955808376366093607894,
    20725274851017785518433805270,
    538857146126462423479278937046,
    14010285799288023010461252363222,
    364267430781488598271992561443798,
    9470953200318703555071806597538774,
    246244783208286292431866971536008150,
    6402364363415443603228541259936211926,
    166461473448801533683942072758341510102,
];

// Tags (reference `tag.rs`).
const BODY: u128 = 0;
const FLAGS: u128 = 2;
const DUNE: u128 = 4;
const LIMIT: u128 = 6;
const OFFSET_END: u128 = 8;
const POINTER: u128 = 12;
const HEIGHT_START: u128 = 14;
const OFFSET_START: u128 = 16;
const HEIGHT_END: u128 = 18;
const CAP: u128 = 20;
const PREMINE: u128 = 22;
const DIVISIBILITY: u128 = 1;
const SPACERS: u128 = 3;
const SYMBOL: u128 = 5;
// Flags (reference `flag.rs`).
const FLAG_ETCHING: u128 = 1 << 0;
const FLAG_TERMS: u128 = 1 << 1;
const FLAG_TURBO: u128 = 1 << 2;

// ---------------- the protocol ----------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Terms {
    pub cap: Option<u128>,
    pub limit: Option<u128>,
    pub height: (Option<u64>, Option<u64>),
    pub offset: (Option<u64>, Option<u64>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Etching {
    pub divisibility: Option<u8>,
    pub dune: Option<u128>,
    pub spacers: Option<u32>,
    pub symbol: Option<char>,
    pub terms: Option<Terms>,
    pub premine: Option<u128>,
    pub turbo: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edict {
    pub id: u128,
    pub amount: u128,
    pub output: u128,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dunestone {
    pub edicts: Vec<Edict>,
    pub etching: Option<Etching>,
    pub pointer: Option<u32>,
    pub cenotaph: bool,
}

/// The reference's varint: order-preserving, saturating, never fails. (value, bytes read).
pub fn varint_decode(b: &[u8]) -> (u128, usize) {
    let mut n = 0u128;
    let mut i = 0;
    loop {
        let Some(&x) = b.get(i) else { return (n, i) };
        let x = x as u128;
        n = n.saturating_mul(128);
        if x < 128 {
            return (n.saturating_add(x), i + 1);
        }
        n = n.saturating_add(x - 127);
        i += 1;
    }
}

pub fn varint_put(mut n: u128, o: &mut Vec<u8>) {
    let mut b = [0u8; 19];
    let mut i = 18;
    loop {
        let mut x = (n & 127) as u8;
        if i < 18 {
            x |= 128;
        }
        b[i] = x;
        if n < 128 {
            break;
        }
        n = n / 128 - 1;
        i -= 1;
    }
    o.extend_from_slice(&b[i..]);
}

/// One script element as rust-bitcoin's `instructions()` reads it: a push (its bytes), another
/// opcode, or an error (a push running off the script's end).
enum Ins<'a> {
    Push(&'a [u8]),
    Op(u8),
}

fn next_ins<'a>(s: &'a [u8], p: &mut usize) -> Option<std::result::Result<Ins<'a>, ()>> {
    let op = *s.get(*p)?;
    *p += 1;
    let n = match op {
        0..=75 => op as usize,
        76 => match s.get(*p) {
            Some(&n) => {
                *p += 1;
                n as usize
            }
            None => return Some(Err(())),
        },
        77 => match s.get(*p..*p + 2) {
            Some(x) => {
                *p += 2;
                u16::from_le_bytes([x[0], x[1]]) as usize
            }
            None => return Some(Err(())),
        },
        78 => match s.get(*p..*p + 4) {
            Some(x) => {
                *p += 4;
                u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as usize
            }
            None => return Some(Err(())),
        },
        _ => return Some(Ok(Ins::Op(op))),
    };
    match p.checked_add(n).and_then(|end| s.get(*p..end).map(|d| (end, d))) {
        Some((end, d)) => {
            *p = end;
            Some(Ok(Ins::Push(d)))
        }
        None => Some(Err(())),
    }
}

pub fn is_op_return(script: &[u8]) -> bool {
    script.first() == Some(&0x6a)
}

/// The payload of the first dunestone output (reference `Dunestone::payload`): Err when a script
/// can't be read while looking (R4), Ok(None) when there is none.
fn payload(tx: &Tx) -> std::result::Result<Option<Vec<u8>>, ()> {
    for o in &tx.outputs {
        let s = &o.script_pubkey;
        let mut p = 0;
        match next_ins(s, &mut p).transpose()? {
            Some(Ins::Op(0x6a)) => {}
            _ => continue,
        }
        match next_ins(s, &mut p).transpose()? {
            Some(Ins::Push(b"D")) => {}
            _ => continue,
        }
        let mut out = Vec::new();
        while let Some(r) = next_ins(s, &mut p) {
            if let Ins::Push(d) = r? {
                out.extend_from_slice(d);
            }
        }
        return Ok(Some(out));
    }
    Ok(None)
}

/// Whether a transaction may carry a dunestone by its own bytes (a superset of [`payload`]): an
/// output that is `OP_RETURN` then a one-byte push of `D` in any push encoding.
pub fn candidate(tx: &Tx) -> bool {
    tx.outputs.iter().any(|o| {
        let s = o.script_pubkey.as_slice();
        s.first() == Some(&0x6a)
            && (s.get(1..3) == Some(&[1, b'D'][..])
                || s.get(1..4) == Some(&[0x4c, 1, b'D'][..])
                || s.get(1..5) == Some(&[0x4d, 1, 0, b'D'][..])
                || s.get(1..7) == Some(&[0x4e, 1, 0, 0, 0, b'D'][..]))
    })
}

impl Dunestone {
    /// The reference's `Dunestone::from_transaction`.
    pub fn from_tx(tx: &Tx) -> Option<Dunestone> {
        let data = payload(tx).ok()??;
        let mut ints = Vec::new();
        let mut i = 0;
        while i < data.len() {
            let (n, len) = varint_decode(&data[i..]);
            ints.push(n);
            i += len;
        }
        // Message::from_integers
        let mut edicts = Vec::new();
        let mut fields: BTreeMap<u128, u128> = BTreeMap::new();
        let mut cenotaph = false;
        let mut i = 0;
        while i < ints.len() {
            let tag = ints[i];
            if tag == BODY {
                let mut id = 0u128;
                for ch in ints[i + 1..].chunks_exact(3) {
                    id = id.saturating_add(ch[0]);
                    match edict_of(tx, id, ch[1], ch[2]) {
                        Some(e) => edicts.push(e),
                        None => cenotaph = true,
                    }
                }
                break;
            }
            let Some(&value) = ints.get(i + 1) else { break };
            fields.entry(tag).or_insert(value);
            i += 2;
        }
        let mut take = |t: u128| fields.remove(&t);
        let pointer = take(POINTER).and_then(|x| u32::try_from(x).ok());
        let divisibility = take(DIVISIBILITY).and_then(|x| u8::try_from(x).ok()).filter(|x| *x <= MAX_DIVISIBILITY);
        let limit = take(LIMIT).map(|x| x.min(MAX_LIMIT));
        let dune = take(DUNE);
        let cap = take(CAP);
        let premine = take(PREMINE);
        if premine.unwrap_or(0) > 0 {
            edicts.push(Edict { id: 0, amount: premine.unwrap_or(0), output: 1 });
        }
        let spacers = take(SPACERS).and_then(|x| u32::try_from(x).ok()).filter(|x| *x <= MAX_SPACERS);
        let symbol = take(SYMBOL).and_then(|x| u32::try_from(x).ok()).and_then(char::from_u32);
        let height = (take(HEIGHT_START).and_then(|x| u64::try_from(x).ok()), take(HEIGHT_END).and_then(|x| u64::try_from(x).ok()));
        let offset = (take(OFFSET_START).and_then(|x| u64::try_from(x).ok()), take(OFFSET_END).and_then(|x| u64::try_from(x).ok()));
        let mut flags = take(FLAGS).unwrap_or(0);
        let mut flag = |m: u128| {
            let set = flags & m != 0;
            flags &= !m;
            set
        };
        let etch = flag(FLAG_ETCHING);
        let terms = flag(FLAG_TERMS);
        let turbo = flag(FLAG_TURBO);
        let overflow = cap.unwrap_or(0).checked_mul(limit.unwrap_or(0)).and_then(|x| premine.unwrap_or(0).checked_add(x)).is_none();
        let etching = etch.then_some(Etching {
            divisibility,
            dune,
            spacers,
            symbol,
            terms: terms.then_some(Terms { cap, limit, height, offset }),
            premine,
            turbo,
        });
        // The deadline tag (10) is not taken: present, it is an unknown even tag (as the reference).
        Some(Dunestone { cenotaph: cenotaph || overflow || flags != 0 || fields.keys().any(|t| t % 2 == 0), pointer, edicts, etching })
    }
}

/// Reference `Edict::from_integers`.
fn edict_of(tx: &Tx, id: u128, amount: u128, output: u128) -> Option<Edict> {
    let height = u64::try_from(id >> 16).ok()?;
    let index = id & 0xffff;
    if height == 0 && index > 0 {
        return None;
    }
    if output > tx.outputs.len() as u128 {
        return None;
    }
    Some(Edict { id, amount, output })
}

pub fn claim(id: u128) -> Option<u128> {
    (id & CLAIM_BIT != 0).then_some(id ^ CLAIM_BIT)
}

/// The shortest name an etching may take at `height` (reference `Dune::minimum_at_height`).
pub fn minimum_at(height: u32) -> u128 {
    let offset = height.saturating_add(1);
    let interval = HALVING_10X / 12;
    let start = START_DOGE;
    let end = start + HALVING_10X;
    if offset < start {
        return STEPS[12];
    }
    if offset >= end {
        return 0;
    }
    let progress = offset - start;
    let length = 12u32.saturating_sub(progress / interval) as usize;
    let a = STEPS[length];
    let b = STEPS[length - 1];
    a - ((a - b) * (progress % interval) as u128 / interval as u128)
}

pub fn dune_name(n: u128) -> String {
    if n == u128::MAX {
        return "BCGDENLQRQWDSLRUGSNLBTMFIJAV".into();
    }
    let mut n = n + 1;
    let mut s = Vec::new();
    while n > 0 {
        s.push((b'A' + ((n - 1) % 26) as u8) as char);
        n = (n - 1) / 26;
    }
    s.iter().rev().collect()
}

pub fn spaced_name(d: u128, spacers: u32) -> String {
    let s = dune_name(d);
    let len = s.chars().count();
    let mut o = String::new();
    for (i, ch) in s.chars().enumerate() {
        o.push(ch);
        if i + 1 < len && i < 32 && spacers & (1 << i) != 0 {
            o.push('•');
        }
    }
    o
}

/// A name (spacers, dots and spaces ignored) as its number (reference `Dune::from_str`).
pub fn name_value(s: &str) -> Option<u128> {
    let mut x = 0u128;
    let mut any = false;
    for (i, c) in s.chars().filter(|c| !matches!(c, '•' | '.' | ' ')).map(|c| c.to_ascii_uppercase()).enumerate() {
        if i > 0 {
            x = x.checked_add(1)?;
        }
        x = x.checked_mul(26)?;
        if !c.is_ascii_uppercase() {
            return None;
        }
        x = x.checked_add(c as u128 - 'A' as u128)?;
        any = true;
    }
    any.then_some(x)
}

pub fn id_text(id: u128) -> String {
    format!("{}:{}", id >> 16, id & 0xffff)
}

pub fn parse_id(s: &str) -> Option<u128> {
    let (a, b) = s.trim().split_once(':')?;
    Some((a.parse::<u64>().ok()? as u128) << 16 | b.parse::<u16>().ok()? as u128)
}

/// What a dunestone does to a transaction's balances (the reference's allocation, without the
/// table writes): shared by the index and by checks of a send before it is signed.
#[derive(Debug, Default, Clone)]
pub struct Outcome {
    /// Per output, the dunes it receives (OP_RETURN outputs' moved to `burned`).
    pub allocated: Vec<BTreeMap<u128, u128>>,
    /// Per output, the part of `allocated` an edict put there (a transfer, a mint's or a premine's landing): what
    /// the index writes transfer events for. The rest of `allocated` came to the default or pointer output
    /// without an edict naming it.
    pub directed: Vec<BTreeMap<u128, u128>>,
    pub burned: BTreeMap<u128, u128>,
    /// Per dune minted: the amount.
    pub minted: BTreeMap<u128, u128>,
    /// The etching's premine (the id-0 edicts' amounts) and what of its u128::MAX was left.
    pub premine: u128,
    pub etch_left: u128,
    pub cenotaph: bool,
}

/// `unallocated`: the dunes of the coins spent. `mintable`: per dune claimed, its mint amount
/// (claims of mintable dunes only). `etch`: the new dune's id when the etching is valid.
pub fn apply(tx: &Tx, stone: Option<&Dunestone>, mut unallocated: BTreeMap<u128, u128>, mut mintable: BTreeMap<u128, u128>, etch: Option<u128>) -> Outcome {
    let n = tx.outputs.len();
    let mut allocated: Vec<BTreeMap<u128, u128>> = vec![BTreeMap::new(); n];
    let mut directed: Vec<BTreeMap<u128, u128>> = vec![BTreeMap::new(); n];
    let cenotaph = stone.is_some_and(|s| s.cenotaph);
    let pointer = stone.and_then(|s| s.pointer).and_then(|x| usize::try_from(x).ok());
    let mut etch_left = u128::MAX;
    let mut premine = 0u128;
    let limits = mintable.clone();
    if let Some(st) = stone.filter(|_| !cenotaph) {
        for e in &st.edicts {
            let Ok(output) = usize::try_from(e.output) else { continue };
            // R1: the reference skips output == n too, so its split branch never runs.
            if output >= n {
                continue;
            }
            let (balance, id) = if e.id == 0 {
                match etch {
                    Some(id) => {
                        premine = premine.wrapping_add(e.amount);
                        (&mut etch_left, id)
                    }
                    None => continue,
                }
            } else if let Some(c) = claim(e.id) {
                match mintable.get_mut(&c) {
                    Some(b) => (b, c),
                    None => continue,
                }
            } else {
                match unallocated.get_mut(&e.id) {
                    Some(b) => (b, e.id),
                    None => continue,
                }
            };
            let amount = if e.amount == 0 { *balance } else { e.amount.min(*balance) };
            if amount > 0 {
                *balance -= amount;
                let a = allocated[output].entry(id).or_default();
                *a = a.wrapping_add(amount);
                let d = directed[output].entry(id).or_default();
                *d = d.wrapping_add(amount);
            }
        }
    }
    let minted: BTreeMap<u128, u128> = mintable.iter().map(|(id, left)| (*id, limits[id] - left)).filter(|(_, m)| *m > 0).collect();
    let mut burned: BTreeMap<u128, u128> = BTreeMap::new();
    let mut burn = |id: u128, b: u128| {
        let x = burned.entry(id).or_default();
        *x = x.wrapping_add(b);
    };
    if cenotaph {
        for (id, b) in unallocated {
            burn(id, b);
        }
    } else {
        let vout = pointer.filter(|v| *v < n).or_else(|| tx.outputs.iter().position(|o| !is_op_return(&o.script_pubkey)));
        match vout {
            Some(v) => {
                for (id, b) in unallocated {
                    if b > 0 {
                        let a = allocated[v].entry(id).or_default();
                        *a = a.wrapping_add(b);
                    }
                }
            }
            None => {
                for (id, b) in unallocated {
                    if b > 0 {
                        burn(id, b);
                    }
                }
            }
        }
    }
    for (v, o) in tx.outputs.iter().enumerate() {
        if is_op_return(&o.script_pubkey) {
            for (id, b) in std::mem::take(&mut allocated[v]) {
                burn(id, b);
            }
            directed[v].clear();
        }
    }
    Outcome { allocated, directed, burned, minted, premine, etch_left, cenotaph }
}

// ---------------- entries ----------------

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub block: u64,
    pub burned: u128,
    pub divisibility: u8,
    pub etching: Hash256,
    pub terms: Option<Terms>,
    pub mints: u128,
    pub number: u64,
    pub premine: u128,
    pub dune: u128,
    pub spacers: u32,
    /// Minted (the reference's `supply`: what the id-0 edicts allocated less the premine, plus mints).
    pub supply: u128,
    pub symbol: Option<char>,
    pub timestamp: u64,
    pub turbo: bool,
}

impl Entry {
    pub fn start(&self) -> Option<u64> {
        let t = self.terms?;
        let r = t.offset.0.map(|x| self.block.saturating_add(x));
        match (r, t.height.0) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }
    pub fn end(&self) -> Option<u64> {
        let t = self.terms?;
        let r = t.offset.1.map(|x| self.block.saturating_add(x));
        match (r, t.height.1) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    /// The mint amount at `height`, or why not (reference `DuneEntry::mintable`).
    pub fn mintable(&self, height: u64) -> std::result::Result<u128, String> {
        let Some(t) = self.terms else { return Err("no open mint".into()) };
        if let Some(s) = self.start() {
            if height < s {
                return Err(format!("opens at block {s}"));
            }
        }
        if let Some(e) = self.end() {
            if height >= e {
                return Err(format!("closed at block {e}"));
            }
        }
        let cap = t.cap.unwrap_or(u128::MAX);
        if self.mints >= cap {
            return Err(format!("all {cap} mints done"));
        }
        Ok(t.limit.unwrap_or(0))
    }
}

fn put_o128(o: &mut Vec<u8>, v: Option<u128>) {
    o.push(v.is_some() as u8);
    if let Some(x) = v {
        o.extend(x.to_be_bytes());
    }
}
fn put_o64(o: &mut Vec<u8>, v: Option<u64>) {
    o.push(v.is_some() as u8);
    if let Some(x) = v {
        o.extend(x.to_be_bytes());
    }
}

pub fn entry_encode(e: &Entry) -> Vec<u8> {
    let mut o = Vec::with_capacity(180);
    o.push(1);
    o.extend(e.block.to_be_bytes());
    o.extend(e.burned.to_be_bytes());
    o.push(e.divisibility);
    o.extend(e.etching.0);
    o.push(e.terms.is_some() as u8);
    if let Some(t) = e.terms {
        put_o128(&mut o, t.cap);
        put_o128(&mut o, t.limit);
        put_o64(&mut o, t.height.0);
        put_o64(&mut o, t.height.1);
        put_o64(&mut o, t.offset.0);
        put_o64(&mut o, t.offset.1);
    }
    o.extend(e.mints.to_be_bytes());
    o.extend(e.number.to_be_bytes());
    o.extend(e.premine.to_be_bytes());
    o.extend(e.dune.to_be_bytes());
    o.extend(e.spacers.to_be_bytes());
    o.extend(e.supply.to_be_bytes());
    o.extend(e.symbol.map(|x| x as u32).unwrap_or(u32::MAX).to_be_bytes());
    o.extend(e.timestamp.to_be_bytes());
    o.push(e.turbo as u8);
    o
}

pub fn entry_decode(b: &[u8]) -> Option<Entry> {
    struct R<'a>(&'a [u8], usize);
    impl<'a> R<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let v = self.0.get(self.1..self.1 + n)?;
            self.1 += n;
            Some(v)
        }
        fn u8(&mut self) -> Option<u8> {
            Some(self.take(1)?[0])
        }
        fn u32(&mut self) -> Option<u32> {
            Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
        }
        fn u64(&mut self) -> Option<u64> {
            Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
        }
        fn u128(&mut self) -> Option<u128> {
            Some(u128::from_be_bytes(self.take(16)?.try_into().ok()?))
        }
        fn o64(&mut self) -> Option<Option<u64>> {
            Some(if self.u8()? != 0 { Some(self.u64()?) } else { None })
        }
        fn o128(&mut self) -> Option<Option<u128>> {
            Some(if self.u8()? != 0 { Some(self.u128()?) } else { None })
        }
    }
    let mut r = R(b, 0);
    if r.u8()? != 1 {
        return None;
    }
    let block = r.u64()?;
    let burned = r.u128()?;
    let divisibility = r.u8()?;
    let etching = Hash256(r.take(32)?.try_into().ok()?);
    let terms = if r.u8()? != 0 {
        Some(Terms { cap: r.o128()?, limit: r.o128()?, height: (r.o64()?, r.o64()?), offset: (r.o64()?, r.o64()?) })
    } else {
        None
    };
    let mints = r.u128()?;
    let number = r.u64()?;
    let premine = r.u128()?;
    let dune = r.u128()?;
    let spacers = r.u32()?;
    let supply = r.u128()?;
    let sym = r.u32()?;
    let timestamp = r.u64()?;
    let turbo = r.u8()? != 0;
    Some(Entry { block, burned, divisibility, etching, terms, mints, number, premine, dune, spacers, supply, symbol: (sym != u32::MAX).then(|| char::from_u32(sym)).flatten(), timestamp, turbo })
}

pub fn balance_decode(b: &[u8]) -> Vec<(u128, u128)> {
    let mut p = 0;
    let mut v = Vec::new();
    while p < b.len() {
        let (a, n) = varint_decode(&b[p..]);
        p += n;
        let (x, n) = varint_decode(&b[p..]);
        p += n;
        v.push((a, x));
    }
    v
}

pub fn balance_encode(v: &BTreeMap<u128, u128>) -> Vec<u8> {
    let mut o = Vec::new();
    for (id, n) in v {
        varint_put(*id, &mut o);
        varint_put(*n, &mut o);
    }
    o
}

// ---------------- keys ----------------

fn ck(c: u16, tail: &[u8]) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(tail).done()
}
pub fn out_key(c: u16, op: &OutPoint) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(&op.txid.0).u32(op.vout).done()
}
fn hold_key(c: u16, id: u128, op: &OutPoint) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(&id.to_be_bytes()).bytes(&op.txid.0).u32(op.vout).done()
}
fn ev_key(c: u16, h: u32, tx: u32, n: u32) -> Vec<u8> {
    KeyBuf::new().u16(c).u32(h).u32(tx).u32(n).done()
}
/// Height, position and event number with their bits flipped, so a dune's rows sort newest first and a page of
/// its activity is read from a seek (the store has no backward scan).
fn by_dune_key(c: u16, id: u128, h: u32, tx: u32, n: u32) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(&id.to_be_bytes()).u32(!h).u32(!tx).u32(!n).done()
}
fn stat_decode(v: Option<&[u8]>) -> (u64, u64) {
    let g = |at: usize| v.and_then(|v| v.get(at..at + 8)).map(|b| u64::from_be_bytes(b.try_into().unwrap())).unwrap_or(0);
    (g(0), g(8))
}
fn stat_encode(holders: u64, events: u64) -> Vec<u8> {
    [holders.to_be_bytes(), events.to_be_bytes()].concat()
}

// ---------------- the index ----------------

pub const EV_ETCH: u8 = 1;
pub const EV_MINT: u8 = 2;
pub const EV_TRANSFER: u8 = 3;
pub const EV_BURN: u8 = 4;
pub const EV_CENOTAPH: u8 = 5;

fn kind_name(k: u8) -> &'static str {
    match k {
        EV_ETCH => "etch",
        EV_MINT => "mint",
        EV_TRANSFER => "transfer",
        EV_BURN => "burn",
        EV_CENOTAPH => "cenotaph",
        _ => "?",
    }
}

/// The counters a block reads and writes back.
struct St {
    count: u64,
    reserved: u64,
    read: (Option<u64>, Option<u64>),
    /// Per dune the block touches: the change in the coins holding it, and the events it got (STAT, written
    /// once at the block's end; nothing in the block's own code reads it).
    stat: BTreeMap<u128, (i64, u64)>,
}

impl St {
    fn read(l: &Logged, c: u16) -> Result<St> {
        let g = |n: &[u8]| -> Result<Option<u64>> { Ok(l.get(STATE, &ck(c, n))?.and_then(|v| v.get(..8).map(|b| u64::from_be_bytes(b.try_into().unwrap())))) };
        let (a, b) = (g(b"count")?, g(b"reserved")?);
        Ok(St { count: a.unwrap_or(0), reserved: b.unwrap_or(0), read: (a, b), stat: BTreeMap::new() })
    }
    /// Written only when changed, so a block that does nothing writes nothing (walk and bulk alike).
    fn write(&self, l: &Logged, c: u16) -> Result<()> {
        if self.read.0 != Some(self.count) && !(self.read.0.is_none() && self.count == 0) {
            l.put(STATE, &ck(c, b"count"), &self.count.to_be_bytes())?;
        }
        if self.read.1 != Some(self.reserved) && !(self.read.1.is_none() && self.reserved == 0) {
            l.put(STATE, &ck(c, b"reserved"), &self.reserved.to_be_bytes())?;
        }
        // A dune whose holders only changed coins (a balance passing through) has no change here: no row written.
        for (id, (holders, events)) in &self.stat {
            if *holders == 0 && *events == 0 {
                continue;
            }
            let k = ck(c, &id.to_be_bytes());
            let (h, e) = stat_decode(l.get(STAT, &k)?.as_deref());
            l.put(STAT, &k, &stat_encode(h.saturating_add_signed(*holders), e.saturating_add(*events)))?;
        }
        Ok(())
    }
}

fn get_entry(l: &Logged, c: u16, id: u128) -> Result<Option<Entry>> {
    Ok(l.get(META, &ck(c, &id.to_be_bytes()))?.and_then(|v| entry_decode(&v)))
}

/// One transaction's events as they are written: its place, and the number of the next one.
struct Events<'a> {
    c: u16,
    h: u32,
    tx: u32,
    n: u32,
    txid: &'a Hash256,
}

/// An event, with the output it landed on (a transfer's: the Activity tab shows who got it).
fn put_event(l: &Logged, st: &mut St, at: &mut Events, kind: u8, id: u128, amount: u128, vout: Option<u32>) -> Result<()> {
    let (c, h, tx, txid) = (at.c, at.h, at.tx, at.txid);
    let n = &mut at.n;
    let mut v = vec![kind];
    v.extend_from_slice(&id.to_be_bytes());
    v.extend_from_slice(&txid.0);
    varint_put(amount, &mut v);
    if let Some(o) = vout {
        varint_put(o as u128, &mut v);
    }
    l.put(EV, &ev_key(c, h, tx, *n), &v)?;
    if kind != EV_CENOTAPH {
        l.put(BY_DUNE, &by_dune_key(c, id, h, tx, *n), b"")?;
        st.stat.entry(id).or_default().1 += 1;
    }
    *n += 1;
    Ok(())
}

pub struct DunesIndexer;

impl DunesIndexer {
    /// One transaction at position `pos` of the block at `h` (the walk and the bulk build alike).
    #[allow(clippy::too_many_arguments)]
    fn connect_tx(&self, l: &Logged, c: u16, h: u32, pos: usize, tx: &Tx, minimum: u128, st: &mut St, time: &dyn Fn() -> Result<u64>) -> Result<()> {
        let stone = Dunestone::from_tx(tx);
        // The dunes of the coins it spends.
        let mut unallocated: BTreeMap<u128, u128> = BTreeMap::new();
        for i in &tx.inputs {
            let k = out_key(c, &i.prevout);
            if let Some(v) = l.get(OUT, &k)? {
                l.del(OUT, &k)?;
                for (id, n) in balance_decode(&v) {
                    l.del(HOLD, &hold_key(c, id, &i.prevout))?;
                    st.stat.entry(id).or_default().0 -= 1;
                    let u = unallocated.entry(id).or_default();
                    *u = u.wrapping_add(n);
                }
            }
        }
        if stone.is_none() && unallocated.is_empty() {
            return Ok(());
        }
        // An etching: valid when its name (if any) is long enough, not reserved and not taken.
        let mut etch: Option<(u128, u128, Etching)> = None;
        if let Some(e) = stone.as_ref().and_then(|s| s.etching) {
            let taken = match e.dune {
                Some(d) => l.get(NAME, &ck(c, &d.to_be_bytes()))?.is_some(),
                None => false,
            };
            if !(e.dune.is_some_and(|d| d < minimum || d >= RESERVED) || taken) {
                let dune = match e.dune {
                    Some(d) => d,
                    None => {
                        let d = RESERVED.saturating_add(st.reserved as u128);
                        st.reserved += 1;
                        d
                    }
                };
                if pos <= u16::MAX as usize {
                    etch = Some(((h as u128) << 16 | pos as u128, dune, e));
                }
            }
        }
        let cenotaph = stone.as_ref().is_some_and(|s| s.cenotaph);
        let mut mintable: BTreeMap<u128, u128> = BTreeMap::new();
        if let Some(s) = stone.as_ref().filter(|_| !cenotaph) {
            let mut claims: Vec<u128> = s.edicts.iter().filter_map(|e| claim(e.id)).collect();
            claims.sort();
            claims.dedup();
            for id in claims {
                if u64::try_from(id >> 16).is_err() {
                    continue;
                }
                if let Some(e) = get_entry(l, c, id)? {
                    if let Ok(n) = e.mintable(h as u64) {
                        mintable.insert(id, n);
                    }
                }
            }
        }
        let out = apply(tx, stone.as_ref(), unallocated, mintable, etch.map(|e| e.0));
        let txid = &tx.txid;
        let mut ev = Events { c, h, tx: pos as u32, n: 0, txid };
        for (id, m) in &out.minted {
            if let Some(mut e) = get_entry(l, c, *id)? {
                e.supply = e.supply.wrapping_add(*m);
                e.mints = e.mints.wrapping_add(1);
                l.put(META, &ck(c, &id.to_be_bytes()), &entry_encode(&e))?;
                put_event(l, st, &mut ev, EV_MINT, *id, *m, None)?;
            }
        }
        if let Some((id, dune, e)) = etch {
            let ent = Entry {
                block: h as u64,
                burned: 0,
                divisibility: e.divisibility.unwrap_or(0),
                etching: *txid,
                terms: e.terms.filter(|_| !cenotaph).map(|t| Terms { limit: t.limit.map(|x| x.min(MAX_LIMIT)), ..t }),
                mints: 0,
                number: st.count,
                premine: out.premine,
                dune,
                spacers: e.spacers.unwrap_or(0),
                supply: u128::MAX.wrapping_sub(out.etch_left).wrapping_sub(out.premine),
                symbol: e.symbol,
                timestamp: time()?,
                turbo: e.turbo,
            };
            l.put(NAME, &ck(c, &dune.to_be_bytes()), &id.to_be_bytes())?;
            l.put(NUM, &KeyBuf::new().u16(c).u64(st.count).done(), &id.to_be_bytes())?;
            l.put(ETCH_TX, &ck(c, &txid.0), &id.to_be_bytes())?;
            l.put(META, &ck(c, &id.to_be_bytes()), &entry_encode(&ent))?;
            st.count += 1;
            put_event(l, st, &mut ev, EV_ETCH, id, ent.premine, None)?;
        }
        if out.cenotaph {
            put_event(l, st, &mut ev, EV_CENOTAPH, 0, 0, None)?;
        }
        for (vout, bals) in out.allocated.iter().enumerate() {
            if bals.is_empty() {
                continue;
            }
            let op = OutPoint { txid: *txid, vout: vout as u32 };
            l.put(OUT, &out_key(c, &op), &balance_encode(bals))?;
            for (id, n) in bals {
                let mut v = Vec::new();
                varint_put(*n, &mut v);
                l.put(HOLD, &hold_key(c, *id, &op), &v)?;
                st.stat.entry(*id).or_default().0 += 1;
            }
            // An event only for what an edict put here (docs/DUNES.md, Events): the events of a transaction are
            // then at most its edicts, however many dunes ride on the coins it spends.
            for (id, n) in &out.directed[vout] {
                put_event(l, st, &mut ev, EV_TRANSFER, *id, *n, Some(vout as u32))?;
            }
        }
        for (id, n) in &out.burned {
            if let Some(mut e) = get_entry(l, c, *id)? {
                e.burned = e.burned.wrapping_add(*n);
                l.put(META, &ck(c, &id.to_be_bytes()), &entry_encode(&e))?;
            }
            if *n > 0 {
                put_event(l, st, &mut ev, EV_BURN, *id, *n, None)?;
            }
        }
        Ok(())
    }
}

impl Indexer for DunesIndexer {
    fn name(&self) -> &'static str {
        INDEX
    }
    /// Its tables are journaled as family DUNES (14; docs/DUNES.md, Journal family).
    fn journals(&self) -> Vec<(u8, Vec<&'static str>)> {
        vec![(arcade_chaindb::journal::DUNES, TABLES.to_vec())]
    }
    fn tables(&self) -> Vec<TableDef> {
        TABLES.iter().map(|t| TableDef::plain(t)).collect()
    }
    fn start_height(&self, p: &ChainParams) -> u32 {
        if p.net == "doge" { START_DOGE } else { u32::MAX }
    }
    fn connect(&self, ctx: &BlockCtx) -> Result<()> {
        if ctx.params.net != "doge" {
            return Ok(());
        }
        let (c, h) = (ctx.params.chain_no, ctx.height);
        let mut st = St::read(ctx.l, c)?;
        let minimum = minimum_at(h);
        let t = ctx.block.header.time as u64;
        for (pos, tx) in ctx.block.txs.iter().enumerate() {
            self.connect_tx(ctx.l, c, h, pos, tx, minimum, &mut st, &|| Ok(t))?;
        }
        st.write(ctx.l, c)
    }
    fn bulk(&self) -> Option<&dyn Bulk> {
        Some(self)
    }
}

/// The bulk build (docs/DUNES.md, Bulk build): the same per-transaction code over the transactions that carry a
/// dunestone or spend a coin holding dunes.
impl Bulk for DunesIndexer {
    fn candidate(&self, _p: &ChainParams, tx: &Tx) -> bool {
        candidate(tx)
    }
    /// A coinbase may carry a dunestone like any transaction (the reference reads every transaction of a block,
    /// the walk reads position 0): one that etches takes a dune number, and a reserved name when it gives none,
    /// so a build that missed it would number and name every later dune differently, for good.
    fn coinbase(&self, _p: &ChainParams) -> bool {
        true
    }
    fn live_table(&self) -> &'static str {
        OUT
    }
    /// Only the id, the coins spent and the outputs are read.
    fn slim(&self, _p: &ChainParams) -> bool {
        true
    }
    fn connect_sparse(&self, ctx: &SparseCtx) -> Result<()> {
        if ctx.params.net != "doge" {
            return Ok(());
        }
        let (c, h) = (ctx.params.chain_no, ctx.height);
        let mut st = St::read(ctx.l, c)?;
        let minimum = minimum_at(h);
        // The block's time, for an etching only (rare): read from the whole block.
        let time = || -> Result<u64> { Ok((ctx.whole)()?.0.header.time as u64) };
        for (pos, tx) in ctx.txs {
            self.connect_tx(ctx.l, c, h, *pos as usize, tx, minimum, &mut st, &time)?;
        }
        st.write(ctx.l, c)
    }
}

// ---------------- reads ----------------

fn rd_get(db: &ChainDb, c: u16, table: &str, key: &[u8]) -> Option<Vec<u8>> {
    db.store(c).read(|r| r.get(table, key)).ok().flatten()
}

pub fn count(db: &ChainDb, c: u16) -> u64 {
    rd_get(db, c, STATE, &ck(c, b"count")).and_then(|v| v.get(..8).map(|b| u64::from_be_bytes(b.try_into().unwrap()))).unwrap_or(0)
}

pub fn entry(db: &ChainDb, c: u16, id: u128) -> Option<Entry> {
    rd_get(db, c, META, &ck(c, &id.to_be_bytes())).and_then(|v| entry_decode(&v))
}

/// A dune by id (`BLOCK:TX`) or name (spacers and dots ignored).
pub fn resolve(db: &ChainDb, c: u16, q: &str) -> Option<u128> {
    if let Some(id) = parse_id(q) {
        return Some(id);
    }
    let n = name_value(q)?;
    let v = rd_get(db, c, NAME, &ck(c, &n.to_be_bytes()))?;
    Some(u128::from_be_bytes(v.get(..16)?.try_into().ok()?))
}

/// A dune's counts as connect keeps them (STAT): (coins holding it, its events).
fn stat(db: &ChainDb, c: u16, id: u128) -> (u64, u64) {
    stat_decode(rd_get(db, c, STAT, &ck(c, &id.to_be_bytes())).as_deref())
}

/// The dune etched by transaction `txid`, if it etched one (as the index read it).
pub fn etched_by(db: &ChainDb, c: u16, txid: &Hash256) -> Option<u128> {
    let v = rd_get(db, c, ETCH_TX, &ck(c, &txid.0))?;
    Some(u128::from_be_bytes(v.get(..16)?.try_into().ok()?))
}

/// Holders of a dune: the count of coins holding it (kept with each block: one read).
pub fn holder_count(db: &ChainDb, c: u16, id: u128) -> u64 {
    stat(db, c, id).0
}

/// A dune's events (the rows [`events`] pages through; kept with each block: one read).
pub fn event_count(db: &ChainDb, c: u16, id: u128) -> u64 {
    stat(db, c, id).1
}

pub fn entry_json(id: u128, e: &Entry, height: Option<u32>) -> Value {
    let created = e.premine.wrapping_add(e.supply);
    let open = height.map(|h| e.mintable(h as u64 + 1));
    json!({
        "id": id_text(id), "name": dune_name(e.dune), "spaced_name": spaced_name(e.dune, e.spacers), "number": e.number,
        "block": e.block, "timestamp": e.timestamp, "etching": e.etching.to_hex(), "divisibility": e.divisibility,
        "symbol": e.symbol.map(|x| x.to_string()), "spacers": e.spacers, "premine": e.premine.to_string(),
        "minted": e.supply.to_string(), "burned": e.burned.to_string(), "supply": created.to_string(),
        "circulating": created.saturating_sub(e.burned).to_string(), "mints": e.mints.to_string(), "turbo": e.turbo,
        "mint_start": e.start(), "mint_end": e.end(),
        "mint_open": open.as_ref().map(|r| r.is_ok()), "mint_why": open.and_then(|r| r.err()),
        "terms": e.terms.map(|t| json!({"cap": t.cap.map(|x| x.to_string()), "limit": t.limit.map(|x| x.to_string()),
            "height_start": t.height.0, "height_end": t.height.1, "offset_start": t.offset.0, "offset_end": t.offset.1})),
    })
}

/// Newest first: dunes numbered below `count - offset`, 200 a page at most (a read by number each, and one of
/// its counts: nothing is scanned).
pub fn list(db: &ChainDb, c: u16, offset: u64, n: usize, height: Option<u32>) -> Vec<Value> {
    let total = count(db, c);
    let mut out = Vec::new();
    let mut i = total.saturating_sub(offset);
    while i > 0 && out.len() < n.min(200) {
        i -= 1;
        let Some(v) = rd_get(db, c, NUM, &KeyBuf::new().u16(c).u64(i).done()) else { continue };
        let Some(id) = v.get(..16).and_then(|b| b.try_into().ok()).map(u128::from_be_bytes) else { continue };
        if let Some(e) = entry(db, c, id) {
            let mut j = entry_json(id, &e, height);
            j["holders"] = json!(holder_count(db, c, id));
            out.push(j);
        }
    }
    out
}

/// Most dunes [`list_open`] reads in one call (newest first): it answers a public command, so it never walks the
/// whole table (as explorer.tokens' open list).
pub const OPEN_SCAN: u64 = 20_000;

/// The dunes whose mint is open in the block after `height`, newest first, whose name holds `q` (letters, spacers
/// ignored; empty: all): a page of them from `offset`, how many there are among the newest [`OPEN_SCAN`] dunes, and
/// whether older ones were left unread (then that count is a floor).
pub fn list_open(db: &ChainDb, c: u16, height: u32, q: &str, offset: usize, n: usize) -> (Vec<Value>, usize, bool) {
    let want: String = q.chars().filter(|c| c.is_ascii_alphabetic()).map(|c| c.to_ascii_uppercase()).collect();
    let mut out = Vec::new();
    let mut found = 0usize;
    let mut i = count(db, c);
    let stop = i.saturating_sub(OPEN_SCAN);
    while i > stop {
        i -= 1;
        let Some(v) = rd_get(db, c, NUM, &KeyBuf::new().u16(c).u64(i).done()) else { continue };
        let Some(id) = v.get(..16).and_then(|b| b.try_into().ok()).map(u128::from_be_bytes) else { continue };
        let Some(e) = entry(db, c, id) else { continue };
        if e.mintable(height as u64 + 1).is_err() || (!want.is_empty() && !dune_name(e.dune).contains(&want)) {
            continue;
        }
        if found >= offset && out.len() < n.min(200) {
            let mut j = entry_json(id, &e, Some(height));
            j["holders"] = json!(holder_count(db, c, id));
            out.push(j);
        }
        found += 1;
    }
    (out, found, stop > 0)
}

/// The dunes on one coin: (id, amount).
pub fn balances_on(db: &ChainDb, c: u16, op: &OutPoint) -> Vec<(u128, u128)> {
    rd_get(db, c, OUT, &out_key(c, op)).map(|v| balance_decode(&v)).unwrap_or_default()
}

pub fn carries(db: &ChainDb, c: u16, op: &OutPoint) -> Result<bool> {
    db.store(c).read(|r| Ok(r.get(OUT, &out_key(c, op))?.is_some()))
}

fn dune_brief(db: &ChainDb, c: u16, id: u128) -> Value {
    match entry(db, c, id) {
        Some(e) => json!({"id": id_text(id), "name": dune_name(e.dune), "spaced_name": spaced_name(e.dune, e.spacers),
            "symbol": e.symbol.map(|x| x.to_string()), "divisibility": e.divisibility}),
        None => json!({"id": id_text(id)}),
    }
}

/// The dunes on the coins of `scripts` (an address's), summed: [{id, spaced_name, symbol, divisibility, amount, coins}].
pub fn script_balances(db: &ChainDb, p: &ChainParams, scripts: &[Vec<u8>]) -> Result<Vec<Value>> {
    let c = p.chain_no;
    let mut sums: BTreeMap<u128, (u128, u32)> = BTreeMap::new();
    for s in scripts {
        for (op, _, _) in db.coins_for_script(p, s)? {
            for (id, n) in balances_on(db, c, &op) {
                let x = sums.entry(id).or_default();
                x.0 = x.0.saturating_add(n);
                x.1 += 1;
            }
        }
    }
    Ok(sums
        .into_iter()
        .map(|(id, (n, coins))| {
            let mut v = dune_brief(db, c, id);
            v["amount"] = json!(n.to_string());
            v["coins"] = json!(coins);
            v
        })
        .collect())
}

/// Coins holding one dune: owner, amount, coin. `offset`/`n` page them in key order; `n` is at most 500 and an
/// `offset` past [`MAX_OFFSET`] answers nothing ([`holders_after`] reads on from the last coin seen).
pub fn holders(db: &ChainDb, p: &ChainParams, id: u128, offset: usize, n: usize) -> Result<Vec<Value>> {
    if offset > MAX_OFFSET {
        return Ok(Vec::new());
    }
    holders_page(db, p, id, None, offset, n)
}

/// The coins holding one dune after the coin `after` in key order (None: from the first), `n` at most (500):
/// a seek, whatever the page.
pub fn holders_after(db: &ChainDb, p: &ChainParams, id: u128, after: Option<&OutPoint>, n: usize) -> Result<Vec<Value>> {
    holders_page(db, p, id, after, 0, n)
}

fn holders_page(db: &ChainDb, p: &ChainParams, id: u128, after: Option<&OutPoint>, offset: usize, n: usize) -> Result<Vec<Value>> {
    let c = p.chain_no;
    let pre = ck(c, &id.to_be_bytes());
    let after = after.map(|op| hold_key(c, id, op));
    let (offset, want) = (offset.min(MAX_OFFSET), n.min(500));
    let t = pre.len();
    let keys: Vec<(OutPoint, u128)> = db
        .store(c)
        .read(|r| r.scan_after(HOLD, &pre, after.as_deref(), offset + want))?
        .iter()
        .skip(offset)
        .filter_map(|(k, v)| Some((OutPoint { txid: Hash256(k.get(t..t + 32)?.try_into().ok()?), vout: be_u32(k, t + 32) }, varint_decode(v).0)))
        .collect();
    let mut out = Vec::new();
    for (op, amount) in keys {
        let coin = db.coin(p, &op)?;
        out.push(json!({
            "txid": op.txid.to_hex(), "vout": op.vout, "amount": amount.to_string(),
            "value": coin.as_ref().map(|x| x.value), "height": coin.as_ref().map(|x| x.height),
            "owner": coin.as_ref().and_then(|x| address_of(&x.script, p)),
        }));
    }
    Ok(out)
}

fn ev_json(k: &[u8], v: &[u8], c_len: usize) -> Option<Value> {
    let h = be_u32(k, c_len);
    let tx = be_u32(k, c_len + 4);
    let kind = *v.first()?;
    let id = u128::from_be_bytes(v.get(1..17)?.try_into().ok()?);
    let txid = Hash256(v.get(17..49)?.try_into().ok()?);
    let rest = v.get(49..)?;
    let (amount, used) = varint_decode(rest);
    // `n`: the event's number in its transaction; with height and tx_index, the place [`events_before`] reads on from.
    let mut j = json!({"kind": kind_name(kind), "id": id_text(id), "height": h, "tx_index": tx, "n": be_u32(k, c_len + 8), "txid": txid.to_hex(), "amount": amount.to_string()});
    // A transfer's output (events written since the Activity tab shows who got it).
    if rest.len() > used {
        j["vout"] = json!(varint_decode(&rest[used..]).0 as u64);
    }
    Some(j)
}

/// One dune's events, newest first: (how many it has, a page of them). `n` is at most 200 and an `offset` past
/// [`MAX_OFFSET`] answers no rows ([`events_before`] reads on from the last event seen).
pub fn events(db: &ChainDb, c: u16, id: u128, offset: usize, n: usize) -> Result<(u64, Vec<Value>)> {
    let total = event_count(db, c, id);
    if offset > MAX_OFFSET {
        return Ok((total, Vec::new()));
    }
    Ok((total, events_page(db, c, id, None, offset, n)?))
}

/// A dune's events older than the one at `before` (its `height`, `tx_index` and `n`; None: from the newest),
/// newest first, `n` at most (200): a seek, whatever the page.
pub fn events_before(db: &ChainDb, c: u16, id: u128, before: Option<(u32, u32, u32)>, n: usize) -> Result<Vec<Value>> {
    events_page(db, c, id, before, 0, n)
}

fn events_page(db: &ChainDb, c: u16, id: u128, before: Option<(u32, u32, u32)>, offset: usize, n: usize) -> Result<Vec<Value>> {
    let pre = ck(c, &id.to_be_bytes());
    let after = before.map(|(h, tx, k)| by_dune_key(c, id, h, tx, k));
    let (offset, want) = (offset.min(MAX_OFFSET), n.min(200));
    db.store(c).read(|r| {
        let mut out = Vec::new();
        for (k, _) in r.scan_after(BY_DUNE, &pre, after.as_deref(), offset + want)?.iter().skip(offset) {
            if k.len() < pre.len() + 12 {
                continue;
            }
            let t = pre.len();
            let ek = ev_key(c, !be_u32(k, t), !be_u32(k, t + 4), !be_u32(k, t + 8));
            if let Some(j) = r.get(EV, &ek)?.and_then(|v| ev_json(&ek, &v, 2)) {
                out.push(j);
            }
        }
        Ok(out)
    })
}

/// The events of one transaction (its block and position), in order.
pub fn tx_events(db: &ChainDb, c: u16, h: u32, pos: u32) -> Vec<Value> {
    let pre = KeyBuf::new().u16(c).u32(h).u32(pos).done();
    db.store(c)
        .read(|r| r.scan_prefix(EV, &pre))
        .unwrap_or_default()
        .iter()
        .filter_map(|(k, v)| ev_json(k, v, 2))
        .collect()
}

/// A transaction's dunestone, read for people (the Explorer's tx page).
pub fn decode_json(tx: &Tx) -> Option<Value> {
    let s = Dunestone::from_tx(tx)?;
    Some(json!({
        "cenotaph": s.cenotaph, "pointer": s.pointer,
        "edicts": s.edicts.iter().map(|e| {
            let (kind, id) = match claim(e.id) { Some(c) => ("mint", c), None if e.id == 0 => ("etched", 0), None => ("transfer", e.id) };
            json!({"kind": kind, "id": id_text(id), "amount": e.amount.to_string(), "output": e.output.to_string()})
        }).collect::<Vec<_>>(),
        "etching": s.etching.map(|e| json!({
            "name": e.dune.map(dune_name), "spaced_name": e.dune.map(|d| spaced_name(d, e.spacers.unwrap_or(0))),
            "divisibility": e.divisibility, "symbol": e.symbol.map(|x| x.to_string()), "premine": e.premine.map(|x| x.to_string()),
            "turbo": e.turbo,
            "terms": e.terms.map(|t| json!({"cap": t.cap.map(|x| x.to_string()), "limit": t.limit.map(|x| x.to_string()),
                "height_start": t.height.0, "height_end": t.height.1, "offset_start": t.offset.0, "offset_end": t.offset.1})),
        })),
    }))
}

// ---------------- sends ----------------

fn push_data(o: &mut Vec<u8>, d: &[u8]) {
    match d.len() {
        n if n <= 75 => o.push(n as u8),
        n if n <= 255 => o.extend_from_slice(&[0x4c, n as u8]),
        n => o.extend_from_slice(&[0x4d, (n & 0xff) as u8, (n >> 8) as u8]),
    }
    o.extend_from_slice(d);
}

/// The dunestone script of a transfer (reference `Dunestone::encipher`, as dunes-cli's
/// `constructScript` uses it for a send): the pointer, then the body with the edicts sorted by id,
/// each id as the delta from the one before. `edicts`: (id, amount, output).
/// A dunestone's payload (its varints) as the output script: `OP_RETURN`, the push `"D"`, then the payload in pushes.
fn stone_script(payload: &[u8]) -> Vec<u8> {
    let mut s = vec![0x6a];
    push_data(&mut s, b"D");
    for ch in payload.chunks(MAX_PUSH) {
        push_data(&mut s, ch);
    }
    s
}

/// The dunestone script of an etching (reference `Dunestone::encipher` with an etching): the flags (Etching, and
/// Terms when it has mint terms, Turbo when asked), then each field it has. A premine is not an edict here: the
/// parser makes it one to output 1 (so the etching transaction's output 1 receives it). Fields left at their default
/// (no spacers, divisibility 0, no premine) are not written.
pub fn etch_script(e: &Etching) -> Vec<u8> {
    let mut p = Vec::new();
    let mut put = |t: u128, v: u128| {
        varint_put(t, &mut p);
        varint_put(v, &mut p);
    };
    let mut flags = FLAG_ETCHING;
    if e.terms.is_some() {
        flags |= FLAG_TERMS;
    }
    if e.turbo {
        flags |= FLAG_TURBO;
    }
    put(FLAGS, flags);
    if let Some(d) = e.dune {
        put(DUNE, d);
    }
    if let Some(s) = e.spacers.filter(|s| *s != 0) {
        put(SPACERS, s as u128);
    }
    if let Some(c) = e.symbol {
        put(SYMBOL, c as u128);
    }
    if let Some(d) = e.divisibility.filter(|d| *d != 0) {
        put(DIVISIBILITY, d as u128);
    }
    if let Some(n) = e.premine.filter(|n| *n != 0) {
        put(PREMINE, n);
    }
    if let Some(t) = e.terms {
        if let Some(x) = t.limit {
            put(LIMIT, x);
        }
        if let Some(x) = t.cap {
            put(CAP, x);
        }
        if let Some(x) = t.height.0 {
            put(HEIGHT_START, x as u128);
        }
        if let Some(x) = t.height.1 {
            put(HEIGHT_END, x as u128);
        }
        if let Some(x) = t.offset.0 {
            put(OFFSET_START, x as u128);
        }
        if let Some(x) = t.offset.1 {
            put(OFFSET_END, x as u128);
        }
    }
    stone_script(&p)
}

/// The dunestone script of one mint of dune `id` (reference: an edict whose id carries [`CLAIM_BIT`]): `amount` of
/// it to output `output`. One mint per transaction: a dune's mint amount is claimed once in a transaction.
pub fn mint_script(id: u128, amount: u128, output: u32) -> Vec<u8> {
    transfer_script(&[(CLAIM_BIT | id, amount, output)], None)
}

/// A name typed for an etching: letters A to Z, with "•" (or "." or a space) between letters as spacers. Its number
/// and spacers, or why it can't be one (empty, a spacer first, last or doubled, another character, too long).
pub fn etch_name(s: &str) -> std::result::Result<(u128, u32), String> {
    let mut letters = String::new();
    let mut spacers = 0u32;
    let mut last_spacer = false;
    for ch in s.trim().chars() {
        match ch {
            '•' | '·' | '.' | ' ' => {
                if letters.is_empty() || last_spacer {
                    return Err("a spacer (•) goes only between two letters".into());
                }
                let i = letters.chars().count() - 1;
                if i >= 27 {
                    return Err("too many letters for spacers".into());
                }
                spacers |= 1 << i;
                last_spacer = true;
            }
            c if c.is_ascii_alphabetic() => {
                letters.push(c.to_ascii_uppercase());
                last_spacer = false;
            }
            c => return Err(format!("{c:?} isn't a letter: a dune name is A to Z, with • between words")),
        }
    }
    if letters.is_empty() {
        return Err("type a name".into());
    }
    if last_spacer {
        return Err("a spacer (•) goes only between two letters".into());
    }
    let v = name_value(&letters).ok_or("that name is too long")?;
    Ok((v, spacers))
}

/// Whether a dune named `value` can be etched in a block at `height` here: not shorter than the minimum at that height,
/// not in the reserved range, not etched already. Err: why not (as a person reads it).
pub fn etch_name_free(db: &ChainDb, c: u16, value: u128, height: u32) -> std::result::Result<(), String> {
    let min = minimum_at(height);
    if value < min {
        // The shortest names allowed now: every name longer than the minimum's, and those of its length from it on.
        let m = dune_name(min);
        let n = m.chars().count();
        return Err(format!("too short for block {height}: names of {} letters or more can be etched now, and {n}-letter names from {m} on", n + 1));
    }
    if value >= RESERVED {
        return Err("that name is in the reserved range (names given out to unnamed etchings)".into());
    }
    if rd_get(db, c, NAME, &ck(c, &value.to_be_bytes())).is_some() {
        return Err("taken: a dune with this name was etched already".into());
    }
    Ok(())
}

pub fn transfer_script(edicts: &[(u128, u128, u32)], pointer: Option<u32>) -> Vec<u8> {
    let mut payload = Vec::new();
    if let Some(p) = pointer {
        varint_put(POINTER, &mut payload);
        varint_put(p as u128, &mut payload);
    }
    if !edicts.is_empty() {
        varint_put(BODY, &mut payload);
        let mut e = edicts.to_vec();
        e.sort_by_key(|x| x.0);
        let mut last = 0u128;
        for (id, amount, output) in e {
            varint_put(id - last, &mut payload);
            varint_put(amount, &mut payload);
            varint_put(output as u128, &mut payload);
            last = id;
        }
    }
    stone_script(&payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::TxOut;

    fn tx_with(script: Vec<u8>, outputs: usize) -> Tx {
        let mut outs = vec![TxOut { value: 100_000, script_pubkey: vec![0x51] }; outputs.max(1)];
        outs[0].script_pubkey = script;
        Tx { version: 1, time: None, inputs: Vec::new(), outputs: outs, lock_time: 0, txid: Hash256([0; 32]), raw: Vec::new(), hogex: false }
    }
    fn stone_script(ints: &[u128]) -> Vec<u8> {
        let mut data = Vec::new();
        for n in ints {
            varint_put(*n, &mut data);
        }
        let mut s = vec![0x6a];
        push_data(&mut s, b"D");
        push_data(&mut s, &data);
        s
    }
    fn tx_of(ints: &[u128], outputs: usize) -> Tx {
        tx_with(stone_script(ints), outputs)
    }

    /// An etching written by [`etch_script`] reads back, by the index's own parser, as exactly that etching, with its
    /// premine as an edict to output 1; and one without terms, spacers or premine too.
    #[test]
    fn an_etching_written_reads_back_the_same() {
        let (dune, spacers) = etch_name("DOGE•ON•MARS").unwrap();
        let full = Etching {
            divisibility: Some(8),
            dune: Some(dune),
            spacers: Some(spacers),
            symbol: Some('🐕'),
            terms: Some(Terms { cap: Some(21_000), limit: Some(1_000 * 100_000_000), height: (Some(6_500_000), Some(7_000_000)), offset: (None, Some(100_000)) }),
            premine: Some(5_000 * 100_000_000),
            turbo: false,
        };
        let script = etch_script(&full);
        assert!(script.len() <= 83, "fits what Dogecoin nodes relay: {} bytes", script.len());
        let stone = Dunestone::from_tx(&tx_with(script, 3)).unwrap();
        assert!(!stone.cenotaph);
        assert_eq!(stone.etching, Some(full));
        assert_eq!(stone.edicts, vec![Edict { id: 0, amount: 5_000 * 100_000_000, output: 1 }]);
        assert_eq!(spaced_name(dune, spacers), "DOGE•ON•MARS");

        let plain = Etching { dune: Some(name_value("PLAINDUNE").unwrap()), symbol: Some('P'), ..Default::default() };
        let stone = Dunestone::from_tx(&tx_with(etch_script(&plain), 2)).unwrap();
        assert!(!stone.cenotaph);
        assert_eq!(stone.etching, Some(Etching { divisibility: None, spacers: None, premine: None, ..plain }));
        assert!(stone.edicts.is_empty());
    }

    /// A mint written by [`mint_script`] is one claim of the dune to output 1: by the index's rules the recipient's
    /// output gets the mint amount, once, and nothing burns.
    #[test]
    fn a_mint_written_claims_the_mint_amount_to_output_1() {
        let id = (5_100_000u128 << 16) | 42;
        let tx = tx_with(mint_script(id, 1_000, 1), 3);
        let stone = Dunestone::from_tx(&tx).unwrap();
        assert!(!stone.cenotaph);
        assert_eq!(stone.edicts, vec![Edict { id: CLAIM_BIT | id, amount: 1_000, output: 1 }]);
        let mut mintable = BTreeMap::new();
        mintable.insert(id, 1_000u128);
        let out = apply(&tx, Some(&stone), BTreeMap::new(), mintable, None);
        assert_eq!(out.minted.get(&id), Some(&1_000));
        assert_eq!(out.allocated[1].get(&id), Some(&1_000));
        assert!(out.burned.is_empty() && !out.cenotaph);
        // A closed mint (not in `mintable`) claims nothing.
        let out = apply(&tx, Some(&stone), BTreeMap::new(), BTreeMap::new(), None);
        assert!(out.minted.is_empty() && out.allocated.iter().all(|m| m.is_empty()));
    }

    #[test]
    fn etch_names_take_letters_and_inner_spacers_only() {
        assert_eq!(etch_name("doge coin").unwrap(), (name_value("DOGECOIN").unwrap(), 1 << 3));
        assert_eq!(etch_name("A·B.C").unwrap(), (name_value("ABC").unwrap(), 0b11));
        assert_eq!(etch_name(" WOOF ").unwrap(), (name_value("WOOF").unwrap(), 0));
        for bad in ["", "•DOGE", "DOGE•", "DO••GE", "DOGE1", "DOGE-COIN", "ÄBC"] {
            assert!(etch_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn varints_round_trip_and_saturate() {
        for n in [0, 1, 127, 128, 255, 256, 16384, u64::MAX as u128, u128::MAX] {
            let mut v = Vec::new();
            varint_put(n, &mut v);
            assert_eq!(varint_decode(&v), (n, v.len()));
        }
        // R2: a truncated varint is what it read so far, and never fails.
        assert_eq!(varint_decode(&[128]), (1, 1));
        assert_eq!(varint_decode(&[]), (0, 0));
        // Too long: saturates at u128::MAX.
        assert_eq!(varint_decode(&[255; 40]).0, u128::MAX);
    }

    #[test]
    fn a_truncated_varint_is_no_cenotaph() {
        // R2: [128] reads as the integer 1 (tag 1, divisibility, with no value after it): not a cenotaph.
        let mut t = tx_of(&[], 2);
        t.outputs[0].script_pubkey = vec![0x6a, 1, b'D', 1, 128];
        let s = Dunestone::from_tx(&t).unwrap();
        assert!(!s.cenotaph);
    }

    #[test]
    fn names_and_ids() {
        assert_eq!(dune_name(0), "A");
        assert_eq!(dune_name(25), "Z");
        assert_eq!(dune_name(26), "AA");
        assert_eq!(dune_name(u128::MAX), "BCGDENLQRQWDSLRUGSNLBTMFIJAV");
        for n in [0u128, 1, 26, 27, 12345678, STEPS[12], RESERVED - 1] {
            assert_eq!(name_value(&dune_name(n)), Some(n));
        }
        assert_eq!(name_value("WHO•LET.THE dunes"), name_value("WHOLETTHEDUNES"));
        assert_eq!(name_value("BCGDENLQRQWDSLRUGSNLBTMFIJAW"), None);
        assert_eq!(spaced_name(name_value("AB").unwrap(), 1), "A•B");
        assert_eq!(id_text((5_084_000u128 << 16) | 7), "5084000:7");
        assert_eq!(parse_id("5084000:7"), Some((5_084_000u128 << 16) | 7));
    }

    #[test]
    fn the_minimum_name_shrinks_from_the_start() {
        assert_eq!(minimum_at(0), STEPS[12]);
        assert_eq!(minimum_at(START_DOGE - 2), STEPS[12]);
        assert_eq!(minimum_at(START_DOGE - 1), STEPS[12]);
        assert!(minimum_at(START_DOGE + 1) < STEPS[12]);
        assert_eq!(minimum_at(START_DOGE - 1 + HALVING_10X / 12), STEPS[11]);
        assert_eq!(minimum_at(START_DOGE - 1 + HALVING_10X), 0);
    }

    /// The reference's rule worked out by hand (not chain data): from block 5,084,000 the shortest name allowed
    /// loses a letter every 175,000 blocks, twelve times (2,100,000 blocks in all), sliding evenly within a step.
    /// The rule is asked with the block's height plus one, so a step is reached one block early.
    #[test]
    fn the_minimum_name_steps_down_every_175_000_blocks_twelve_times() {
        const STEP: u32 = 175_000;
        assert_eq!(HALVING_10X, 12 * STEP);
        // Thirteen letters (the first name of that length) until the first step is done, then one fewer a step.
        assert_eq!(dune_name(STEPS[12]), "AAAAAAAAAAAAA");
        for k in 0..12u32 {
            let m = minimum_at(START_DOGE - 1 + k * STEP);
            assert_eq!(m, STEPS[12 - k as usize], "step {k}");
            assert_eq!(dune_name(m).len(), 13 - k as usize, "step {k}");
        }
        // Within a step: half way, and its last block.
        assert_eq!(minimum_at(START_DOGE - 1 + STEP / 2), 51_531_636_597_308_374);
        assert_eq!(minimum_at(START_DOGE - 1 + STEP - 1), 3_817_703_574_791_068);
        assert_eq!(minimum_at(START_DOGE - 1 + 6 * STEP), 321_272_406);
        assert_eq!(dune_name(minimum_at(START_DOGE - 1 + 11 * STEP)), "AA");
        // The last block of the last step still asks for more than "A"; after it any name goes.
        assert_eq!(minimum_at(START_DOGE - 1 + 12 * STEP - 1), 1);
        assert_eq!(minimum_at(START_DOGE - 1 + 12 * STEP), 0);
        assert_eq!(minimum_at(u32::MAX), 0);
    }

    /// The varint is the base-128 one with the "minus one" carry (each byte but the last has its top bit set, and
    /// every byte but the last counts one more), so every integer has one encoding. These bytes follow from that
    /// rule alone.
    #[test]
    fn varint_bytes_at_the_edges() {
        let enc = |n: u128| {
            let mut v = Vec::new();
            varint_put(n, &mut v);
            v
        };
        for (n, bytes) in [
            (0u128, vec![0x00]),
            (1, vec![0x01]),
            (127, vec![0x7f]),
            (128, vec![0x80, 0x00]),
            (255, vec![0x80, 0x7f]),
            (256, vec![0x81, 0x00]),
            (16_383, vec![0xfe, 0x7f]),
            (16_384, vec![0xff, 0x00]),
            (16_511, vec![0xff, 0x7f]),
            (16_512, vec![0x80, 0x80, 0x00]),
            (65_535, vec![0x82, 0xfe, 0x7f]),
            (1 << 32, vec![0x8e, 0xfe, 0xfe, 0xff, 0x00]),
        ] {
            assert_eq!(enc(n), bytes, "{n}");
            assert_eq!(varint_decode(&bytes), (n, bytes.len()), "{n}");
        }
        // The largest: 19 bytes, read back whole; a longer one saturates instead of wrapping (R2).
        let max = enc(u128::MAX);
        assert_eq!(max.len(), 19);
        assert_eq!(varint_decode(&max), (u128::MAX, 19));
        let mut over = vec![0xff; 19];
        over.push(0x7f);
        assert_eq!(varint_decode(&over), (u128::MAX, 20));
        // Bytes after the integer's last are not read; continuation bytes with no end read to the end (R2).
        assert_eq!(varint_decode(&[0x7f, 0xff, 0xff]), (127, 1));
        assert_eq!(varint_decode(&[0x80, 0x80]), (129, 2));
        // The id of the first dune that could exist, as an edict carries it: BLOCK << 16 | TX.
        let id = (START_DOGE as u128) << 16 | 1;
        assert_eq!(varint_decode(&enc(id)), (id, enc(id).len()));
        assert_eq!(varint_decode(&enc(id | CLAIM_BIT)).0, id | CLAIM_BIT);
    }

    /// 2026-12-07: version 1 wrote a transfer event (two rows) for every dune on every coin spent. Only what an
    /// edict placed is an event now; the rest of a coin's dunes move to the default or pointer output without one.
    #[test]
    fn only_what_an_edict_placed_is_directed() {
        let (a, b) = ((7u128 << 16) | 1, (7u128 << 16) | 2);
        // A coin with A, B and a thousand other dunes; the edict sends 4 A to output 2, the pointer is output 1.
        let mut held: BTreeMap<u128, u128> = (0..1000u128).map(|i| ((9 << 16) | i, 1)).collect();
        held.insert(a, 10);
        held.insert(b, 5);
        let t = tx_of(&[POINTER, 1, BODY, a, 4, 2], 4);
        let o = apply(&t, Dunestone::from_tx(&t).as_ref(), held.clone(), BTreeMap::new(), None);
        assert_eq!(o.directed[2], BTreeMap::from([(a, 4)]));
        assert!(o.directed[0].is_empty() && o.directed[1].is_empty() && o.directed[3].is_empty());
        assert_eq!(o.allocated[2], BTreeMap::from([(a, 4)]));
        assert_eq!((o.allocated[1].len(), o.allocated[1][&a], o.allocated[1][&b]), (1002, 6, 5));
        assert_eq!(o.directed.iter().map(|d| d.len()).sum::<usize>(), 1, "one edict, one event, whatever rides along");
        // No dunestone at all: everything goes to the first output that isn't an OP_RETURN, and nothing is directed.
        let mut plain = tx_of(&[], 2);
        plain.outputs[0].script_pubkey = vec![0x51];
        let o = apply(&plain, None, held.clone(), BTreeMap::new(), None);
        assert_eq!(o.allocated[0].len(), 1002);
        assert!(o.directed.iter().all(|d| d.is_empty()));
        // An edict to the pointer output itself: its amount is directed, the remainder beside it is not.
        let t = tx_of(&[POINTER, 1, BODY, a, 4, 1], 3);
        let o = apply(&t, Dunestone::from_tx(&t).as_ref(), held.clone(), BTreeMap::new(), None);
        assert_eq!((o.directed[1].clone(), o.allocated[1][&a]), (BTreeMap::from([(a, 4)]), 10));
        // An edict to an OP_RETURN output is a burn, not a transfer.
        let t = tx_of(&[BODY, a, 4, 0], 2);
        let o = apply(&t, Dunestone::from_tx(&t).as_ref(), held, BTreeMap::new(), None);
        assert!(o.directed.iter().all(|d| d.is_empty()));
        assert_eq!(o.burned, BTreeMap::from([(a, 4)]));
    }

    #[test]
    fn a_dunes_newest_event_sorts_first() {
        let id = (5_084_000u128 << 16) | 1;
        let k = |h, tx, n| by_dune_key(1, id, h, tx, n);
        assert!(k(5_084_010, 0, 0) < k(5_084_009, 9, 9), "a later block first");
        assert!(k(5_084_010, 3, 0) < k(5_084_010, 2, 9), "then a later transaction");
        assert!(k(5_084_010, 3, 2) < k(5_084_010, 3, 1), "then a later event");
        assert!(k(5_084_010, 3, 2).starts_with(&ck(1, &id.to_be_bytes())), "under the dune's prefix");
        assert_eq!(stat_decode(Some(&stat_encode(3, 9))), (3, 9));
        assert_eq!(stat_decode(None), (0, 0));
    }

    #[test]
    fn an_etching_with_terms_and_a_premine() {
        // flags etching|terms, dune, divisibility 2, symbol, cap 100, limit 1000, premine 5.
        let t = tx_of(&[FLAGS, 3, DUNE, STEPS[13], DIVISIBILITY, 2, SYMBOL, 'Ð' as u128, CAP, 100, LIMIT, 1000, PREMINE, 5], 2);
        let s = Dunestone::from_tx(&t).unwrap();
        assert!(!s.cenotaph);
        let e = s.etching.unwrap();
        assert_eq!((e.dune, e.divisibility, e.symbol, e.premine), (Some(STEPS[13]), Some(2), Some('Ð'), Some(5)));
        assert_eq!(e.terms.unwrap().cap, Some(100));
        // R7: the premine is an edict of id 0 to output 1.
        assert_eq!(s.edicts, vec![Edict { id: 0, amount: 5, output: 1 }]);
        let o = apply(&t, Some(&s), BTreeMap::new(), BTreeMap::new(), Some(7));
        assert_eq!(o.allocated[1].get(&7), Some(&5));
        assert_eq!((o.premine, u128::MAX.wrapping_sub(o.etch_left).wrapping_sub(o.premine)), (5, 0));
    }

    #[test]
    fn unknown_even_tags_the_deadline_and_bad_flags_are_cenotaphs() {
        assert!(Dunestone::from_tx(&tx_of(&[10, 5], 2)).unwrap().cenotaph, "deadline (10) is not taken");
        assert!(Dunestone::from_tx(&tx_of(&[24, 1], 2)).unwrap().cenotaph);
        assert!(!Dunestone::from_tx(&tx_of(&[25, 1], 2)).unwrap().cenotaph, "odd tags are ignored");
        assert!(Dunestone::from_tx(&tx_of(&[FLAGS, 8], 2)).unwrap().cenotaph);
        // premine + cap * limit overflows
        assert!(Dunestone::from_tx(&tx_of(&[FLAGS, 3, CAP, u128::MAX, LIMIT, 2], 2)).unwrap().cenotaph);
    }

    #[test]
    fn edicts_use_delta_ids_and_bad_ones_are_cenotaphs() {
        let a = (5_084_001u128 << 16) | 2;
        let b = (5_084_003u128 << 16) | 1;
        let t = tx_of(&[BODY, a, 10, 1, b - a, 20, 1], 2);
        let s = Dunestone::from_tx(&t).unwrap();
        assert_eq!(s.edicts.iter().map(|e| e.id).collect::<Vec<_>>(), vec![a, b]);
        assert!(!s.cenotaph);
        // block 0 with a tx index > 0
        assert!(Dunestone::from_tx(&tx_of(&[BODY, 1, 10, 1], 2)).unwrap().cenotaph);
        // an output beyond the outputs (n + 1)
        assert!(Dunestone::from_tx(&tx_of(&[BODY, a, 10, 3], 2)).unwrap().cenotaph);
        // R5: the id saturates; the edict is then checked (too high a block: cenotaph), and the rest still read.
        let s = Dunestone::from_tx(&tx_of(&[BODY, a, 1, 1, u128::MAX, 1, 1, 0, 1, 1], 2)).unwrap();
        assert!(s.cenotaph);
        assert_eq!(s.edicts.len(), 1);
    }

    #[test]
    fn r1_a_split_edict_is_skipped() {
        let id = (5_084_001u128 << 16) | 2;
        // three outputs: the stone and two others; output 3 == n is valid but skipped.
        let t = tx_of(&[BODY, id, 0, 3], 3);
        let s = Dunestone::from_tx(&t).unwrap();
        assert!(!s.cenotaph);
        let mut un = BTreeMap::new();
        un.insert(id, 90);
        let o = apply(&t, Some(&s), un, BTreeMap::new(), None);
        // nothing split: all 90 go to the first non-OP_RETURN output as unallocated.
        assert_eq!(o.allocated[1].get(&id), Some(&90));
        assert!(o.allocated[2].is_empty());
    }

    #[test]
    fn r3_r4_finding_the_message() {
        // R3: an OP_RETURN followed by another push is skipped; the next output's stone is read.
        let mut t = tx_of(&[POINTER, 1], 3);
        t.outputs.insert(0, TxOut { value: 0, script_pubkey: vec![0x6a, 1, b'X'] });
        assert_eq!(Dunestone::from_tx(&t).unwrap().pointer, Some(1));
        // R3: an OP_RETURN followed by an opcode is skipped too.
        t.outputs[0].script_pubkey = vec![0x6a, 0x51];
        assert_eq!(Dunestone::from_tx(&t).unwrap().pointer, Some(1));
        // R4: a push running off the end while looking: no dunestone at all.
        t.outputs[0].script_pubkey = vec![0x6a, 5, 1];
        assert!(Dunestone::from_tx(&t).is_none());
        t.outputs[0].script_pubkey = vec![0x4c];
        assert!(Dunestone::from_tx(&t).is_none());
        // Non-push opcodes in the payload are skipped.
        let mut s = vec![0x6a, 1, b'D', 0x51];
        push_data(&mut s, &[POINTER as u8, 1]);
        let t = tx_with(s, 2);
        assert_eq!(Dunestone::from_tx(&t).unwrap().pointer, Some(1));
        assert!(candidate(&t));
        assert!(!candidate(&tx_with(vec![0x6a, 1, b'X'], 2)));
        assert!(candidate(&tx_with(vec![0x6a, 0x4c, 1, b'D'], 1)));
    }

    #[test]
    fn mints_and_pointers() {
        let id = (5_084_001u128 << 16) | 2;
        let t = tx_of(&[POINTER, 2, BODY, id | CLAIM_BIT, 0, 1], 3);
        let s = Dunestone::from_tx(&t).unwrap();
        let mut m = BTreeMap::new();
        m.insert(id, 1000);
        let mut un = BTreeMap::new();
        let other = (5_084_100u128 << 16) | 1;
        un.insert(other, 7);
        let o = apply(&t, Some(&s), un, m, None);
        assert_eq!(o.minted.get(&id), Some(&1000));
        assert_eq!(o.allocated[1].get(&id), Some(&1000));
        assert_eq!(o.allocated[2].get(&other), Some(&7), "unallocated to the pointer");
    }

    #[test]
    fn cenotaphs_burn_and_op_return_outputs_burn() {
        let id = (5_084_001u128 << 16) | 2;
        let mut un = BTreeMap::new();
        un.insert(id, 50);
        let t = tx_of(&[24, 1], 2);
        let s = Dunestone::from_tx(&t).unwrap();
        let o = apply(&t, Some(&s), un.clone(), BTreeMap::new(), None);
        assert_eq!(o.burned.get(&id), Some(&50));
        // An edict to the OP_RETURN output burns.
        let t = tx_of(&[BODY, id, 20, 0], 2);
        let s = Dunestone::from_tx(&t).unwrap();
        let o = apply(&t, Some(&s), un.clone(), BTreeMap::new(), None);
        assert_eq!(o.burned.get(&id), Some(&20));
        assert_eq!(o.allocated[1].get(&id), Some(&30));
        // Only OP_RETURN outputs: everything burns.
        let mut t = tx_of(&[], 1);
        t.outputs[0].script_pubkey = vec![0x6a];
        let o = apply(&t, None, un, BTreeMap::new(), None);
        assert_eq!(o.burned.get(&id), Some(&50));
    }

    #[test]
    fn a_transfer_event_keeps_its_output() {
        // kind | id | txid | amount varint | vout varint (only a transfer has the last).
        let mut v = vec![EV_TRANSFER];
        v.extend_from_slice(&(7u128 << 16 | 1).to_be_bytes());
        v.extend_from_slice(&[9u8; 32]);
        varint_put(500, &mut v);
        let k = KeyBuf::new().u16(1).u32(5_084_010).u32(3).u32(0).done();
        let without = ev_json(&k, &v, 2).unwrap();
        assert!(without["vout"].is_null());
        varint_put(2, &mut v);
        let with = ev_json(&k, &v, 2).unwrap();
        assert_eq!((with["vout"].as_u64(), with["amount"].as_str()), (Some(2), Some("500")));
    }

    #[test]
    fn a_transfer_script_reads_back() {
        let a = (5_084_001u128 << 16) | 2;
        let b = (5_084_000u128 << 16) | 9;
        let s = transfer_script(&[(a, 10, 2), (b, 3, 3)], Some(1));
        let t = tx_with(s, 4);
        let st = Dunestone::from_tx(&t).unwrap();
        assert!(!st.cenotaph);
        assert_eq!(st.pointer, Some(1));
        assert_eq!(st.edicts, vec![Edict { id: b, amount: 3, output: 3 }, Edict { id: a, amount: 10, output: 2 }]);
        // A big payload is pushed in pieces and read whole.
        let many: Vec<(u128, u128, u32)> = (0..200u128).map(|i| (a + i, 1, 1)).collect();
        let t = tx_with(transfer_script(&many, Some(1)), 3);
        assert_eq!(Dunestone::from_tx(&t).unwrap().edicts.len(), 200);
    }

    #[test]
    fn entries_round_trip() {
        let e = Entry {
            block: START_DOGE as u64,
            burned: u128::MAX - 1,
            divisibility: 38,
            etching: Hash256([7; 32]),
            terms: Some(Terms { cap: Some(u128::MAX), limit: Some(u64::MAX as u128), height: (Some(1), Some(2)), offset: (Some(3), Some(4)) }),
            mints: 9,
            number: 3,
            premine: 11,
            dune: STEPS[12],
            spacers: 5,
            supply: 13,
            symbol: Some('Ð'),
            timestamp: 17,
            turbo: true,
        };
        assert_eq!(entry_decode(&entry_encode(&e)), Some(e.clone()));
        assert_eq!(e.start(), Some(START_DOGE as u64 + 3));
        assert_eq!(e.end(), Some(2));
    }
}
