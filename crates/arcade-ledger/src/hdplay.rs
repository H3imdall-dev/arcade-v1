//! HDPlay (Heimy's Doge Play protocol): games inscribed on Dogecoin, each claiming a tag with one signed deploy. Their
//! items, openings and rolls, market, mint offers and saves, riding on the ord index with the maps index (an arcade
//! keeping maps keeps this too). No game's name, address, fee or table is written here: all of it comes from the
//! games' own inscriptions. The rules are docs/HDPLAY.md.
//!
//! Inscriptions read: JSON (`application/json`) objects with `"p": "hdplay"`, a `tag` and an `op`; and, as candidate
//! items, every other inscription (not text, not JSON) inscribed by a key to that key's own address, followed only
//! while it stays there (or wherever it goes once it is an item).
//!
//! The signer of an inscription ([`Born::signer`]) is the address of the key its reveal's lock script starts with.
//! Creator ops count from a game's owner (series and offers: also its minters); player ops (save, open, list) count
//! only when the signer is the address the inscription was first sent to. Every op also carries its own signature by
//! that key, its last member `"sig"` ([`signed`]): the reveal's signature doesn't cover the pushes that hold the
//! op's text, so without it anyone relaying or mining the reveal could change the text and keep the signer.
//!
//! Tables (riding on ord.v1 with maps, undo-logged with each block; C = chain number, g = the deploy's number):
//!   maps.hdplay.v2.cand     C|iid                      -> {s signer, h holder, t txid (internal hex), v vout, o offset, at}
//!   maps.hdplay.v2.game     C|tag (var)                -> {id, g, h, owner, deployer, minters, name, hist [{from, bps, min, pay, smax, name}],
//!                                                         saves {on, from} | null, closed, built}
//!   maps.hdplay.v2.series   C|tag|g u64|n u32|test u8  -> {h, id, count}
//!   maps.hdplay.v2.def      C|number u64               -> {kinds} (a deploy's or series' kinds)
//!   maps.hdplay.v2.item     C|iid                      -> {tag, g, s series, test, kind, tier, n, name, info, h, def}
//!   maps.hdplay.v2.held     C|holder (var)|iid         -> ()
//!   maps.hdplay.v2.save     C|tag|map n u64|number u64 -> {i id, r rev, m maker, h height}       (saves on Dogemaps)
//!   maps.hdplay.v2.slot     C|tag|"p"|player (var)|slot u64|number u64, or C|tag|"i"|iid|number u64 -> {i, r, m, h}
//!                                                         (saves on a player's slots, or on an item)
//!   maps.hdplay.v2.carry    C|tag|map n u64            -> {to, at, save}: the save a Dogemap carried at its last move
//!   maps.hdplay.v2.mlist    C|tag|map n u64            -> {id, number, h, price, fee, to, seller, claim, t, v, sig, pk, pay, psbt, save, rev}
//!                                                         (a Dogemap listed with its world, in a game that carries saves on)
//!   maps.hdplay.v2.open     C|iid                      -> {receipt, by, map, h, number, tag}
//!   maps.hdplay.v2.opened   C|by (var)|iid             -> ()
//!   maps.hdplay.v2.listing  C|iid                      -> {id, number, h, price, fee, to, seller, t, v, sig, pk, pay, psbt}
//!   maps.hdplay.v2.sale     C|iid|h u32|txid           -> {tag, buyer, seller, price, fee, paid, h, txid, listing | mint, test}
//!   maps.hdplay.v2.sale_by  C|address (var)|iid|h u32|txid -> ()
//!   maps.hdplay.v2.fee      C|iid                      -> {owed, sold_for, to, h}
//!   maps.hdplay.v2.mint     C|iid                      -> {price, pay, to, sig, pk, t, v, psbt, by, h; sold txid, buyer, sh once minted}
//!   maps.hdplay.v2.state    C|"fill"                   -> the fill's place (not undo-logged; [`fill`]); C|"start", C|"files": the
//!                                                         blocks read here with HDPlay running ([`mark_start`])
//!   maps.hdplay.v2.seen     C|sha256(signer \n text)   -> number u64: a signed op, read once ([`signed`])
//!   maps.hdplay.v2.list_tag C|tag (var)|iid            -> (): a game's listings
//!   maps.hdplay.v2.fee_tag  C|tag (var)|iid            -> (): a game's unpaid fees
//!   maps.hdplay.v2.sale_tag C|tag (var)|iid|h u32|txid -> (): a game's sales
//!   maps.hdplay.v2.map_game C|tag (var)                -> (): the games whose saves are on Dogemaps
//!   maps.hdplay.v2.file     C|iid                      -> {s signer, tag, n, h, number, count, uses}: a listings file's
//!                                                         head, read before its entries ([`items_file`], [`file_items`])
//!   maps.hdplay.v2.file_items C|iid                    -> {items}: its entries, trimmed to what HDPlay reads. Both are kept
//!                                                         for good, like every sealed record

use crate::ord::{iid_str, parse_iid, Born, Moved, OrdHook};
use arcade_chain::encode::write_varint;
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, Tx};
use arcade_chaindb::undo::Logged;
use arcade_chaindb::ChainDb;
use arcade_store::{KeyBuf, Result, TableDef};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const P: &str = "hdplay";
pub const CAND: &str = "maps.hdplay.v2.cand";
pub const GAME: &str = "maps.hdplay.v2.game";
pub const SERIES: &str = "maps.hdplay.v2.series";
pub const DEF: &str = "maps.hdplay.v2.def";
pub const ITEM: &str = "maps.hdplay.v2.item";
pub const HELD: &str = "maps.hdplay.v2.held";
pub const SAVE: &str = "maps.hdplay.v2.save";
pub const SLOT: &str = "maps.hdplay.v2.slot";
pub const CARRY: &str = "maps.hdplay.v2.carry";
pub const MLIST: &str = "maps.hdplay.v2.mlist";
pub const OPEN: &str = "maps.hdplay.v2.open";
pub const OPENED: &str = "maps.hdplay.v2.opened";
pub const LISTING: &str = "maps.hdplay.v2.listing";
pub const SALE: &str = "maps.hdplay.v2.sale";
pub const SALE_BY: &str = "maps.hdplay.v2.sale_by";
pub const FEE: &str = "maps.hdplay.v2.fee";
pub const MINT: &str = "maps.hdplay.v2.mint";
pub const STATE: &str = "maps.hdplay.v2.state";
pub const SEEN: &str = "maps.hdplay.v2.seen";
pub const LIST_TAG: &str = "maps.hdplay.v2.list_tag";
pub const FEE_TAG: &str = "maps.hdplay.v2.fee_tag";
pub const SALE_TAG: &str = "maps.hdplay.v2.sale_tag";
pub const MAP_GAME: &str = "maps.hdplay.v2.map_game";
pub const FILE: &str = "maps.hdplay.v2.file";
pub const FILE_ITEMS: &str = "maps.hdplay.v2.file_items";
pub const TABLES: &[&str] = &[
    CAND, GAME, SERIES, DEF, ITEM, HELD, SAVE, SLOT, CARRY, MLIST, OPEN, OPENED, LISTING, SALE, SALE_BY, FEE, MINT, STATE, SEEN, LIST_TAG, FEE_TAG,
    SALE_TAG, MAP_GAME, FILE, FILE_ITEMS,
];

/// What an op's `sig` is signed as: a Dogecoin signed message (the wallet's signmessage), on every chain HDPlay reads.
pub const MAGIC: &str = "Dogecoin Signed Message:\n";
/// The settings changes a game's history keeps: the one in effect and those after it, at most this many.
pub const HIST_MOST: usize = 64;

/// The format version a deploy must give.
pub const V: u64 = 1;
/// Dogecoin: the first block read.
/// CONSENSUS: about when ARCADE rules version 14 starts (block 24,000, 2026-12-27; Martin 2026-12-26), and ahead of the tip
/// (6,514,809) in the release that ships it, so every arcade that updates in time reads HDPlay live from this block and its
/// journal (family 15) runs from here. (v0.1.244 and v0.1.245 named 6,520,000 and read ops unsigned: their rows were
/// maps.hdplay.v1, not read any more.)
pub const DOGE_FROM: u32 = 6_515_550;
/// A game nothing is built on lapses this many blocks after its deploy (about 6 months of Dogecoin blocks).
pub const HOLD: u32 = 262_800;
/// On a regtest chain (tests).
pub const REG_HOLD: u32 = 300;
/// Items a deploy's series 1 must have; items a series may have.
pub const LEAST_ITEMS: usize = 10;
pub const MOST_ITEMS: usize = 10_000;
/// Largest deploy, series and save; largest opening; largest listing, offer and owner op.
pub const BODY_MOST: usize = 524_288;
/// A game's saves when its deploy names no max: 100 KB.
pub const SAVE_DEFAULT: u64 = 102_400;
/// The highest save slot a player may use: a game that names no `slots` gives each player all of them (unlimited),
/// and one that names a number gives 1 to that number.
pub const MOST_SLOTS: u64 = u32::MAX as u64;
pub const OPEN_MOST: usize = 1024;
pub const SMALL_MOST: usize = 4096;
/// Smallest market fee when a game takes one: 0.01 DOGE (never dust). Largest fee rate: 50%.
pub const LEAST_FEE: u64 = 1_000_000;
pub const MOST_BPS: u64 = 5000;
pub const MOST_MINTERS: usize = 32;
/// Largest `info` an item keeps.
pub const INFO_MOST: usize = 512;
/// Largest listings file (docs/HDPLAY.md 5.1): 8 MB. It holds at most [`MOST_ITEMS`] items, like any series.
pub const FILE_MOST: usize = 8 * 1024 * 1024;
/// Dogecoin: listings files count from this block (docs/HDPLAY.md 1.6, 5.1). Before it an `items` op, and a deploy or
/// series whose `items` is a string, count for nothing, and the body limit is [`BODY_MOST`] for every op: as in the
/// releases before listings files, so every arcade's sealed records agree on the blocks before it.
/// CONSENSUS: set with the release that ships listings files.
pub const FILES_FROM: u32 = 6_520_880;
/// On a regtest chain (tests).
pub const REG_FILES_FROM: u32 = 120;
/// Dogecoin: a live game holds its name from this block (docs/HDPLAY.md 1.4, 1.6). Before it, names aren't looked at.
/// CONSENSUS: set with the release that ships it; every arcade that keeps HDPlay needs that release before this block.
pub const NAMES_FROM: u32 = 6_530_000;
/// On a regtest chain (tests).
pub const REG_NAMES_FROM: u32 = 130;
/// How many deploys or series by a file's own signer, for its tag and `n`, may read it (a test series, the real one,
/// and retries). Others naming it read only its head and count for nothing.
pub const FILE_USES: u64 = 4;
/// Longest mint offer (`psbt`) a listings file entry keeps, as an `offer` op allows ([`SMALL_MOST`]): longer, the
/// entry is kept without its offer.
pub const PSBT_MOST: usize = SMALL_MOST;
/// The fields of a listings file's entry that are kept: the rest is skipped as it is read ([`Slot`]).
const FILE_FIELDS: &[&str] = &["id", "kind", "tier", "n", "name", "info", "price", "psbt"];
/// The fill ends a batch at this many bytes of bodies too, not only at its count (a listings file can be 8 MB).
const FILL_BYTES: usize = 64 * 1024 * 1024;

/// The first block HDPlay is read from on a chain (None: not read there).
pub fn from(p: &ChainParams) -> Option<u32> {
    match p.key {
        "doge" => Some(DOGE_FROM),
        _ if p.net.ends_with("reg") => Some(0),
        _ => None,
    }
}

/// The first block listings files count from on a chain (None: never).
pub fn files_from(p: &ChainParams) -> Option<u32> {
    match p.key {
        "doge" => Some(FILES_FROM),
        _ if p.net.ends_with("reg") => Some(REG_FILES_FROM),
        _ => None,
    }
}

/// Whether listings files count at `b`'s block.
fn files_on(b: &Born) -> bool {
    files_from(b.params).is_some_and(|h| b.height >= h)
}

/// The first block a game's name is held from on a chain (None: never).
pub fn names_from(p: &ChainParams) -> Option<u32> {
    match p.key {
        "doge" => Some(NAMES_FROM),
        _ if p.net.ends_with("reg") => Some(REG_NAMES_FROM),
        _ => None,
    }
}

/// Whether a game's name is held at `b`'s block (docs/HDPLAY.md 1.4): from [`names_from`], a deploy or an `update` may
/// not take a name a live game holds.
fn names_on(b: &Born) -> bool {
    names_from(b.params).is_some_and(|h| b.height >= h)
}

/// A name as it is compared: capitals ignored, spaces cut off both ends, runs of spaces read as one. The letters A to Z
/// and ASCII spaces only, as for .arcade names (arcnames.rs): other letters' small forms depend on the Unicode tables a
/// toolchain ships, and every arcade must agree here.
fn name_key(n: &str) -> String {
    n.split_ascii_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase()
}

/// Whether a live game other than the one deployed as `own` (its id) holds the name `n` at block `h`: the name in force
/// there, or any set to come (of several from one block, the last: the others never apply).
fn name_held(l: &Logged, p: &ChainParams, c: u16, n: &str, own: Option<&str>, h: u32) -> Result<bool> {
    let want = name_key(n);
    let is = |s: &Value| s["name"].as_str().is_some_and(|x| name_key(x) == want);
    for (_, v) in l.scan(GAME, &KeyBuf::new().u16(c).done())? {
        let Ok(g) = serde_json::from_slice::<Value>(&v) else { continue };
        // (A game deployed after `h`: only the background fill of a late start sees one, reading an older op.)
        let later = g["h"].as_u64().unwrap_or(0) > h as u64;
        if later || own.is_some_and(|id| g["id"] == id) || !live(p, &g, h) {
            continue;
        }
        // (The game's own `name` isn't asked: it isn't written again when a change set for a later block takes effect.)
        let hist = g["hist"].as_array().map(Vec::as_slice).unwrap_or_default();
        let to_come = |i: usize, s: &Value| s["from"].as_u64().unwrap_or(0) > h as u64 && hist.get(i + 1).is_none_or(|n| n["from"] != s["from"]);
        if is(&snap_at(&g, h)) || hist.iter().enumerate().any(|(i, s)| to_come(i, s) && is(s)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// How long an unbuilt game holds its tag on a chain.
pub fn hold(p: &ChainParams) -> u32 {
    if p.net.ends_with("reg") {
        REG_HOLD
    } else {
        HOLD
    }
}

/// A tag: 1 to 32 of a-z, 0-9 and '-', not starting with '-'.
pub fn tag_ok(t: &str) -> bool {
    (1..=32).contains(&t.len()) && !t.starts_with('-') && t.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn kind_ok(k: &str) -> bool {
    (1..=32).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// The smallest fee a listing at `price` may carry under settings `s` ({bps, min}): none when the rate is 0, else the
/// rate rounded up and at least `min`.
pub fn least_fee(s: &Value, price: u64) -> u64 {
    let bps = s["bps"].as_u64().unwrap_or(0);
    if bps == 0 {
        return 0;
    }
    ((price as u128 * bps as u128).div_ceil(10_000) as u64).max(s["min"].as_u64().unwrap_or(LEAST_FEE))
}

/// DOGE as a decimal string ("0.01") or a whole number: koinu.
pub fn doge(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return n.checked_mul(100_000_000);
    }
    let s = v.as_str()?.trim();
    let (i, f) = s.split_once('.').unwrap_or((s, ""));
    if i.is_empty() && f.is_empty() || i.len() > 11 || f.len() > 8 || !i.bytes().chain(f.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole: u64 = if i.is_empty() { 0 } else { i.parse().ok()? };
    let frac: u64 = if f.is_empty() { 0 } else { format!("{f:0<8}").parse().ok()? };
    whole.checked_mul(100_000_000)?.checked_add(frac)
}

fn k(c: u16, iid: &[u8]) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(iid).done()
}

fn kv(c: u16, who: &str, iid: &[u8]) -> Vec<u8> {
    KeyBuf::new().u16(c).var(who.as_bytes()).bytes(iid).done()
}

fn tag_key(c: u16, tag: &str) -> Vec<u8> {
    KeyBuf::new().u16(c).var(tag.as_bytes()).done()
}

fn series_key(c: u16, tag: &str, g: u64, n: u32, test: bool) -> Vec<u8> {
    KeyBuf::new().u16(c).var(tag.as_bytes()).u64(g).u32(n).bytes(&[test as u8]).done()
}

fn state_key(c: u16, what: &[u8]) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(what).done()
}

/// Rows read the same way inside a block (through its undo log) and outside (the store).
trait Get {
    fn raw(&self, t: &str, key: &[u8]) -> Result<Option<Vec<u8>>>;
    fn j(&self, t: &str, key: &[u8]) -> Result<Option<Value>> {
        Ok(self.raw(t, key)?.and_then(|v| serde_json::from_slice(&v).ok()))
    }
}

impl Get for Logged<'_, '_> {
    fn raw(&self, t: &str, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.get(t, key)
    }
}

struct Rd<'a>(&'a ChainDb, u16);

impl Get for Rd<'_> {
    fn raw(&self, t: &str, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.0.store(self.1).read(|r| r.get(t, key))
    }
}

fn jput(l: &Logged, t: &str, key: &[u8], v: &Value) -> Result<()> {
    l.put(t, key, v.to_string().as_bytes())
}

fn is_json(ct: &str) -> bool {
    ct.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json")
}

/// Plain text or JSON: never an item.
fn is_text(ct: &str) -> bool {
    let t = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    t == "text/plain" || t == "application/json" || t.is_empty()
}

/// "<n>.dogemap": n.
pub fn map_n(s: &str) -> Option<u64> {
    let n = s.strip_suffix(".dogemap")?;
    let ok = !n.is_empty() && n.len() <= 10 && (n.len() == 1 || !n.starts_with('0')) && n.bytes().all(|b| b.is_ascii_digit());
    ok.then(|| n.parse().ok()).flatten()
}

fn num(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().filter(|s| s.len() <= 20).and_then(|s| s.parse().ok()))
}

fn addr_ok(p: &ChainParams, a: &str) -> bool {
    crate::address::script_for_address(p, a).is_some()
}

// ---------------------------------------------------------------- who signed

/// A scriptSig's items, small-number ops as their number's byte (None: an op that pushes nothing).
fn script_items(s: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let op = s[i];
        i += 1;
        let n = match op {
            0 => 0,
            1..=0x4b => op as usize,
            0x4c => {
                let n = *s.get(i)? as usize;
                i += 1;
                n
            }
            0x4d => {
                let n = u16::from_le_bytes(s.get(i..i + 2)?.try_into().ok()?) as usize;
                i += 2;
                n
            }
            0x4e => {
                let n = u32::from_le_bytes(s.get(i..i + 4)?.try_into().ok()?) as usize;
                i += 4;
                n
            }
            0x4f | 0x51..=0x60 => {
                out.push(vec![op]);
                continue;
            }
            _ => return None,
        };
        out.push(s.get(i..i + n)?.to_vec());
        i += n;
    }
    Some(out)
}

/// The address of the key a scriptSig inscription's reveal was signed with: its redeem script (the last item) is a
/// public key and OP_CHECKSIGVERIFY, then only drops and OP_TRUE, as the Doginals inscribers write it. Any other script
/// proves nothing: OP_CHECKSIG alone goes on when the signature is wrong, and other steps could end the script well
/// whatever was signed.
pub fn signer_of(p: &ChainParams, script_sig: &[u8]) -> Option<String> {
    let items = script_items(script_sig)?;
    let r = items.last()?;
    let n = match *r.first()? {
        n @ (33 | 65) => n as usize,
        _ => return None,
    };
    let (pk, rest) = (r.get(1..n + 1)?, r.get(n + 1..)?);
    let [0xad, drops @ .., 0x51] = rest else { return None };
    if !drops.iter().all(|op| matches!(op, 0x6d | 0x75)) {
        return None;
    }
    secp256k1::PublicKey::from_slice(pk).ok()?;
    Some(crate::address::base58check(p.p2pkh_version, &arcade_chain::hash::hash160(pk)))
}

// ---------------------------------------------------------------- rolls

/// An opening's seed: sha256 of the item, the opening and the opening's block hash (lowercase hex, joined by ':').
pub fn seed(item: &str, opening: &str, block_hash: &str) -> String {
    hex::encode(Sha256::digest(format!("{}:{}:{}", item.to_lowercase(), opening.to_lowercase(), block_hash.to_lowercase()).as_bytes()))
}

/// Draw `k` from a seed over a weighted table [[name, weight], …]: the game's CrateTables draw.
pub fn draw(seed: &str, k: u32, table: &[(String, u64)]) -> Option<String> {
    let total: u64 = table.iter().map(|t| t.1).sum();
    if total == 0 {
        return None;
    }
    let d = hex::encode(Sha256::digest(format!("{seed}:{k}").as_bytes()));
    let u = u32::from_str_radix(&d[..8], 16).unwrap_or(0) as f64 / 4294967296.0;
    let mut at = u * total as f64;
    for (key, w) in table {
        if at < *w as f64 {
            return Some(key.clone());
        }
        at -= *w as f64;
    }
    table.last().map(|t| t.0.clone())
}

fn table_of(v: &Value) -> Vec<(String, u64)> {
    v.as_array().map(|a| a.iter().filter_map(|e| Some((e[0].as_str()?.to_string(), e[1].as_u64()?))).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------- games

/// Whether a game counts at block `h`: something is built on it, or it is still inside its hold.
fn live(p: &ChainParams, g: &Value, h: u32) -> bool {
    !g["built"].is_null() || (h as u64) < g["h"].as_u64().unwrap_or(0) + hold(p) as u64
}

/// The settings in force at block `h`.
fn snap_at(g: &Value, h: u32) -> Value {
    let hist = g["hist"].as_array().cloned().unwrap_or_default();
    let mut at = hist.first().cloned().unwrap_or(Value::Null);
    for s in hist {
        if s["from"].as_u64().unwrap_or(0) <= h as u64 {
            at = s;
        }
    }
    at
}

/// The owner or a minter.
fn maker(g: &Value, who: &str) -> bool {
    g["owner"] == who || g["minters"].as_array().is_some_and(|m| m.iter().any(|x| x == who))
}

/// An item's game, when the item belongs to it still (the tag's game is the one it was listed in, and counts at `h`).
fn game_of(r: &dyn Get, p: &ChainParams, c: u16, it: &Value, h: u32) -> Result<Option<Value>> {
    let Some(g) = r.j(GAME, &tag_key(c, it["tag"].as_str().unwrap_or("")))? else { return Ok(None) };
    Ok((g["g"] == it["g"] && live(p, &g, h)).then_some(g))
}

/// Whether an item counts at block `h`: its game counts, and it isn't in a test series a real one replaced.
fn counts(r: &dyn Get, p: &ChainParams, c: u16, it: &Value, h: u32) -> Result<bool> {
    if game_of(r, p, c, it, h)?.is_none() {
        return Ok(false);
    }
    if it["test"] == true {
        let (tag, g, n) = (it["tag"].as_str().unwrap_or(""), it["g"].as_u64().unwrap_or(0), it["s"].as_u64().unwrap_or(0) as u32);
        if r.raw(SERIES, &series_key(c, tag, g, n, false))?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// An item's kind's rules: {roll, on, open, sell_opened}.
fn kind_of(r: &dyn Get, c: u16, it: &Value) -> Result<Value> {
    let def = r.j(DEF, &KeyBuf::new().u16(c).u64(it["def"].as_u64().unwrap_or(0)).done())?.unwrap_or(Value::Null);
    let kc = &def["kinds"][it["kind"].as_str().unwrap_or("")];
    Ok(if kc.is_object() { kc.clone() } else { json!({"open": true, "sell_opened": false}) })
}

/// A series' kinds, checked (None: not valid, and the series counts for nothing).
fn kinds_of(v: &Value) -> Option<Value> {
    if v.is_null() {
        return Some(json!({}));
    }
    let m = v.as_object()?;
    if m.len() > 64 {
        return None;
    }
    let mut out = serde_json::Map::new();
    for (kind, kc) in m {
        if !kind_ok(kind) || !kc.is_object() {
            return None;
        }
        let mut o = json!({"open": true, "sell_opened": false});
        if !kc["roll"].is_null() {
            let t = kc["roll"].as_array()?;
            if t.is_empty() || t.len() > 256 {
                return None;
            }
            for e in t {
                let name = e.get(0)?.as_str()?;
                let w = e.get(1)?.as_u64()?;
                if name.is_empty() || name.len() > 32 || !(1..=1_000_000).contains(&w) || e.as_array()?.len() != 2 {
                    return None;
                }
            }
            o["roll"] = kc["roll"].clone();
        }
        match kc["on"].as_str() {
            Some("dogemap") => o["on"] = json!("dogemap"),
            Some(_) => return None,
            None if !kc["on"].is_null() => return None,
            None => {}
        }
        for f in ["open", "sell_opened", "saves"] {
            if !kc[f].is_null() {
                o[f] = json!(kc[f].as_bool()?);
            }
        }
        out.insert(kind.clone(), o);
    }
    Some(Value::Object(out))
}

/// One item entry, checked: {kind, tier, n, name, info} (None: left out).
fn entry_of(e: &Value) -> Option<Value> {
    let kind = e["kind"].as_str().filter(|k| kind_ok(k))?;
    let tier = match &e["tier"] {
        Value::Null => 1,
        t => t.as_u64().filter(|t| (1..=1000).contains(t))?,
    };
    let n = match &e["n"] {
        Value::Null => Value::Null,
        Value::String(s) if !s.is_empty() && s.len() <= 32 => json!(s),
        x if x.as_u64().is_some() => x.clone(),
        _ => return None,
    };
    let name = match &e["name"] {
        Value::Null => Value::Null,
        Value::String(s) if s.chars().count() <= 64 => json!(s),
        _ => return None,
    };
    let info = match &e["info"] {
        Value::Null => Value::Null,
        x if x.to_string().len() <= INFO_MOST => x.clone(),
        _ => return None,
    };
    Some(json!({"kind": kind, "tier": tier, "n": n, "name": name, "info": info}))
}

/// The game's settings from a deploy: {bps, min, pay, name} (None: not valid).
fn settings_of(p: &ChainParams, v: &Value, signer: &str) -> Option<Value> {
    let bps = match &v["fee_bps"] {
        Value::Null => 0,
        x => x.as_u64().filter(|b| *b <= MOST_BPS)?,
    };
    let min = match &v["fee_min"] {
        Value::Null => LEAST_FEE,
        x => doge(x)?.max(LEAST_FEE),
    };
    let pay = match &v["pay_to"] {
        Value::Null => signer.to_string(),
        x => x.as_str().filter(|a| addr_ok(p, a))?.to_string(),
    };
    // Every game has a name to show: 1 to 64 characters.
    let name = v["name"].as_str().map(str::trim).filter(|s| (1..=64).contains(&s.chars().count()))?.to_string();
    Some(json!({"bps": bps, "min": min, "pay": pay, "name": name}))
}
// ---------------------------------------------------------------- signed offers

/// The pushes of a scriptSig (None: anything but pushes).
pub fn pushes(s: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let op = s[i];
        i += 1;
        let n = match op {
            0 => 0,
            1..=0x4b => op as usize,
            0x4c => {
                let n = *s.get(i)? as usize;
                i += 1;
                n
            }
            0x4d => {
                let n = u16::from_le_bytes(s.get(i..i + 2)?.try_into().ok()?) as usize;
                i += 2;
                n
            }
            _ => return None,
        };
        out.push(s.get(i..i + n)?.to_vec());
        i += n;
    }
    Some(out)
}

/// Legacy SIGHASH_SINGLE|ANYONECANPAY digest of input `i` spending `script_code`.
pub fn sighash_single_acp(tx: &Tx, i: usize, script_code: &[u8], hash_type: u32) -> Option<[u8; 32]> {
    let inp = tx.inputs.get(i)?;
    let out = tx.outputs.get(i)?;
    let mut o = tx.version.to_le_bytes().to_vec();
    if let Some(t) = tx.time {
        o.extend_from_slice(&t.to_le_bytes());
    }
    write_varint(&mut o, 1);
    o.extend_from_slice(&inp.prevout.txid.0);
    o.extend_from_slice(&inp.prevout.vout.to_le_bytes());
    write_varint(&mut o, script_code.len() as u64);
    o.extend_from_slice(script_code);
    o.extend_from_slice(&inp.sequence.to_le_bytes());
    write_varint(&mut o, i as u64 + 1);
    for _ in 0..i {
        o.extend_from_slice(&u64::MAX.to_le_bytes());
        write_varint(&mut o, 0);
    }
    o.extend_from_slice(&out.value.to_le_bytes());
    write_varint(&mut o, out.script_pubkey.len() as u64);
    o.extend_from_slice(&out.script_pubkey);
    o.extend_from_slice(&tx.lock_time.to_le_bytes());
    o.extend_from_slice(&hash_type.to_le_bytes());
    Some(arcade_chain::hash::sha256d(&o).0)
}

fn read_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let f = *b.get(*i)?;
    *i += 1;
    let n = match f {
        0xfd => 2,
        0xfe => 4,
        0xff => 8,
        x => return Some(x as u64),
    };
    let s = b.get(*i..*i + n)?;
    *i += n;
    let mut v = [0u8; 8];
    v[..n].copy_from_slice(s);
    Some(u64::from_le_bytes(v))
}

/// One PSBT key-value map: (key, value) pairs until its 0x00.
fn read_map(b: &[u8], i: &mut usize) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut out = Vec::new();
    loop {
        let kl = read_varint(b, i)? as usize;
        if kl == 0 {
            return Some(out);
        }
        let key = b.get(*i..i.checked_add(kl)?)?.to_vec();
        *i += kl;
        let vl = read_varint(b, i)? as usize;
        let val = b.get(*i..i.checked_add(vl)?)?.to_vec();
        *i += vl;
        out.push((key, val));
        if out.len() > 1000 {
            return None;
        }
    }
}

/// A listing's (or a mint's) signed offer, checked: it spends coin (`txid` internal bytes, `vout`) as input 1, signed with
/// SIGHASH_SINGLE|ANYONECANPAY by the key of `seller_script` (P2PKH), and its output 1 pays `seller_script`.
/// (signature with its hash type, public key, output 1's value).
pub fn offer(p: &ChainParams, psbt_b64: &str, txid: &[u8; 32], vout: u32, seller_script: &[u8]) -> std::result::Result<(Vec<u8>, Vec<u8>, u64), String> {
    use base64::Engine as _;
    let b = base64::engine::general_purpose::STANDARD.decode(psbt_b64.trim()).map_err(|_| "psbt: not base64")?;
    if b.get(..5) != Some(&b"psbt\xff"[..]) {
        return Err("psbt: not a PSBT".into());
    }
    let mut i = 5;
    let global = read_map(&b, &mut i).ok_or("psbt: bad global map")?;
    let raw = global.iter().find(|(k, _)| k.as_slice() == [0u8]).map(|x| x.1.clone()).ok_or("psbt: no unsigned transaction")?;
    let tx = Tx::parse_with(&raw, &p.format).map_err(|_| "psbt: bad unsigned transaction")?;
    if tx.inputs.len() < 2 || tx.outputs.len() < 2 {
        return Err("the offer must have the crate as input 1 and the seller's payment as output 1".into());
    }
    let mut maps = Vec::new();
    for _ in 0..tx.inputs.len() {
        maps.push(read_map(&b, &mut i).ok_or("psbt: bad input map")?);
    }
    let inp = &tx.inputs[1];
    if inp.prevout.txid.0 != *txid || inp.prevout.vout != vout {
        return Err("the offer's input 1 isn't the crate's coin".into());
    }
    let m = &maps[1];
    // (Its previous transaction may be left out: a legacy signature doesn't cover the coin's value, and the callers
    // know the coin is the seller's. When it is there, it must be the coin's.)
    if let Some((_, prev_raw)) = m.iter().find(|(k, _)| k.as_slice() == [0u8]) {
        let prev = Tx::parse_with(prev_raw, &p.format).map_err(|_| "psbt: bad previous transaction")?;
        if prev.txid != inp.prevout.txid || prev.outputs.get(vout as usize).map(|o| o.script_pubkey.as_slice()) != Some(seller_script) {
            return Err("the crate's coin isn't the seller's".into());
        }
    }
    let (key, sig) = m.iter().find(|(k, _)| k.first() == Some(&2)).ok_or("the offer isn't signed")?;
    let pk = key[1..].to_vec();
    if sig.last() != Some(&0x83) {
        return Err("the offer must be signed SIGHASH_SINGLE|ANYONECANPAY".into());
    }
    if seller_script.len() != 25 || seller_script[..3] != [0x76, 0xa9, 0x14] || arcade_chain::hash::hash160(&pk)[..] != seller_script[3..23] {
        return Err("the offer isn't signed by the seller's key".into());
    }
    let digest = sighash_single_acp(&tx, 1, seller_script, 0x83).ok_or("psbt: no output 1")?;
    let mut s = secp256k1::ecdsa::Signature::from_der_lax(&sig[..sig.len() - 1]).map_err(|_| "the offer's signature isn't DER")?;
    s.normalize_s();
    let key = secp256k1::PublicKey::from_slice(&pk).map_err(|_| "the offer's public key isn't valid")?;
    secp256k1::SECP256K1.verify_ecdsa(&secp256k1::Message::from_digest(digest), &s, &key).map_err(|_| "the offer's signature doesn't verify")?;
    let out = &tx.outputs[1];
    if out.script_pubkey != seller_script {
        return Err("the offer's output 1 doesn't pay the seller".into());
    }
    Ok((sig.clone(), pk, out.value))
}


// ---------------------------------------------------------------- the index

pub struct HdplayHook;

impl OrdHook for HdplayHook {
    fn name(&self) -> &'static str {
        "hdplay"
    }
    fn tables(&self) -> Vec<TableDef> {
        TABLES.iter().map(|t| TableDef::plain(t)).collect()
    }
    fn born(&self, l: &Logged, c: u16, b: &Born) -> Result<()> {
        let Some(start) = from(b.params) else { return Ok(()) };
        if b.height < start {
            return Ok(());
        }
        // A candidate item: inscribed by a key to its own address.
        if let (Some(s), Some((v, o))) = (b.signer.as_deref(), b.at) {
            if b.landed.as_deref() == Some(s) && !is_text(b.ctype) {
                jput(l, CAND, &k(c, b.iid), &json!({"s": s, "h": s, "t": hex::encode(b.txid.0), "v": v, "o": o, "at": b.height}))?;
            }
        }
        op_born(l, c, b, false)
    }
    fn moved(&self, l: &Logged, c: u16, m: &Moved) -> Result<()> {
        moved(l, c, m)
    }
}

/// An HDPlay op (`replay`: the fill's, from before this index: only the ops that don't hang on moves).
fn op_born(l: &Logged, c: u16, b: &Born, replay: bool) -> Result<()> {
    if !is_json(b.ctype) || b.body.len() > FILE_MOST {
        return Ok(());
    }
    // (Only a listings file may be bigger than a deploy, and only from its height.)
    if b.body.len() > BODY_MOST {
        return big_born(l, c, b);
    }
    let Ok(v) = serde_json::from_slice::<Value>(b.body) else { return Ok(()) };
    if v["p"] != P {
        return Ok(());
    }
    let (Some(tag), Some(op), Some(signer)) = (v["tag"].as_str().filter(|t| tag_ok(t)), v["op"].as_str(), b.signer.as_deref()) else { return Ok(()) };
    // Signed by the signer's own key, and not read before: the same signed op inscribed again (or put in place of another
    // in a reveal) counts once.
    let Some(text) = signed(b.body, signer) else { return Ok(()) };
    // (By what was signed and by whom, never by the inscribed bytes: one signature can be written in two valid forms.)
    let seen = KeyBuf::new().u16(c).bytes(&Sha256::digest(format!("{signer}\n{text}"))).done();
    if l.get(SEEN, &seen)?.is_some() {
        return Ok(());
    }
    l.put(SEEN, &seen, &b.number.to_be_bytes())?;
    let small = b.body.len() <= SMALL_MOST;
    match op {
        "deploy" => deploy(l, c, b, tag, &v, signer),
        "series" => series(l, c, b, tag, &v, signer),
        "update" if small => update(l, c, b, tag, &v, signer),
        "minters" if small => minters(l, c, b, tag, &v, signer),
        "owner" if small => owner(l, c, b, tag, &v, signer),
        "close" if small => close(l, c, b, tag, signer),
        // Player ops: inscribed by the player to their own address.
        _ if b.landed.as_deref() != Some(signer) => Ok(()),
        "save" => save_born(l, c, b, tag, &v, signer),
        "items" if files_on(b) => items_file(l, c, b, tag, signer),
        "offer" if small && !replay => offer_born(l, c, b, tag, &v, signer),
        "open" if b.body.len() <= OPEN_MOST && !replay => open_born(l, c, b, tag, &v, signer),
        "list" if small && !replay => list_born(l, c, b, tag, &v, signer),
        _ => Ok(()),
    }
}

/// The members of a body read before the rest: an inscription over [`BODY_MOST`] is read this far (one pass, no tree
/// built of it) before anything else, and only a listings file goes further.
struct Head {
    p: Option<String>,
    op: Option<String>,
    tag: Option<String>,
}

impl<'de> serde::Deserialize<'de> for Head {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::{IgnoredAny, MapAccess, Visitor};
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Head;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> std::result::Result<Head, A::Error> {
                let mut h = Head { p: None, op: None, tag: None };
                // (A member written twice: the last, as serde_json's own maps. Not a string: as if it weren't there.)
                while let Some(k) = m.next_key::<String>()? {
                    match k.as_str() {
                        // (Longer than INFO_MOST is no p, op or tag of HDPlay's either.)
                        "p" => h.p = m.next_value_seed(Within(INFO_MOST))?.and_then(text_of),
                        "op" => h.op = m.next_value_seed(Within(INFO_MOST))?.and_then(text_of),
                        "tag" => h.tag = m.next_value_seed(Within(INFO_MOST))?.and_then(text_of),
                        _ => {
                            m.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(h)
            }
        }
        d.deserialize_map(V)
    }
}

fn text_of(v: Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s),
        _ => None,
    }
}

/// Reads one JSON value as serde_json reads a [`Value`] (what one refuses, the other refuses), building it only while
/// it can still be written in this many bytes: a value of any size and shape takes little memory. A string is kept up
/// to that many bytes, a list or an object up to [`INFO_MOST`] at most. None: bigger. (What is counted is the least it
/// takes, so a value a little over may still be kept: who keeps it checks its exact size, as [`entry_of`] does.) A value
/// inside another gets only the room the ones around it leave: lists and objects share one limit, however deep they go.
/// One thing is refused that serde_json reads: a raw value whose text is longer than [`BODY_MOST`] ([`RawText`]).
struct Within(usize);

impl<'de> serde::de::DeserializeSeed<'de> for Within {
    type Value = Option<Value>;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<Option<Value>, D::Error> {
        Ok(d.deserialize_any(self)?.map(|x| x.0))
    }
}

/// A value inside another: with the least bytes it takes.
struct Inside(Within);

impl<'de> serde::de::DeserializeSeed<'de> for Inside {
    type Value = Option<(Value, usize)>;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<Self::Value, D::Error> {
        d.deserialize_any(self.0)
    }
}

/// serde_json's name for a raw value (its `raw_value` feature, on in every build: Cargo.toml): an object whose first key
/// it is stands for the JSON text in that key's string.
const RAW_VALUE: &str = "$serde_json::private::RawValue";

/// A raw value's text. It is held while it is read, and so is each one around it, so one longer than [`BODY_MOST`] is
/// refused (and with it the whole body). A body up to that size can't hold one: only a bigger listings file is read
/// otherwise than serde_json reads it.
struct RawText;

impl<'de> serde::de::DeserializeSeed<'de> for RawText {
    type Value = String;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<String, D::Error> {
        d.deserialize_str(self)
    }
}

impl serde::de::Visitor<'_> for RawText {
    type Value = String;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "a raw value's text of at most {BODY_MOST} bytes")
    }
    fn visit_str<E: serde::de::Error>(self, x: &str) -> std::result::Result<String, E> {
        if x.len() > BODY_MOST {
            return Err(E::invalid_length(x.len(), &self));
        }
        Ok(x.to_string())
    }
}

impl Within {
    fn scalar(self, v: Value) -> Option<(Value, usize)> {
        (self.0 > 0).then_some((v, 1))
    }
}

impl<'de> serde::de::Visitor<'de> for Within {
    type Value = Option<(Value, usize)>;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("any valid JSON value")
    }
    fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
        Ok(self.scalar(Value::Null))
    }
    fn visit_bool<E>(self, x: bool) -> std::result::Result<Self::Value, E> {
        Ok(self.scalar(json!(x)))
    }
    fn visit_i64<E>(self, x: i64) -> std::result::Result<Self::Value, E> {
        Ok(self.scalar(json!(x)))
    }
    fn visit_u64<E>(self, x: u64) -> std::result::Result<Self::Value, E> {
        Ok(self.scalar(json!(x)))
    }
    fn visit_f64<E>(self, x: f64) -> std::result::Result<Self::Value, E> {
        Ok(self.scalar(json!(x)))
    }
    fn visit_str<E>(self, x: &str) -> std::result::Result<Self::Value, E> {
        Ok((x.len() <= self.0).then(|| (json!(x), x.len() + 2)))
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut q: A) -> std::result::Result<Self::Value, A::Error> {
        let most = self.0.min(INFO_MOST);
        let mut out = Vec::new();
        // (An opening bracket, then each element with the comma or bracket after it: never more than it takes.)
        let mut size = 1;
        let mut fits = size <= most;
        // (An element gets what is left with its comma or bracket: one that takes more doesn't fit here either.)
        while let Some(e) = q.next_element_seed(Inside(Within(if fits { most.saturating_sub(size + 1) } else { 0 })))? {
            match e {
                Some((v, n)) if fits && size + n < most => {
                    size += n + 1;
                    out.push(v);
                }
                _ => {
                    fits = false;
                    out = Vec::new();
                }
            }
        }
        Ok(fits.then_some((Value::Array(out), size.max(2))))
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> std::result::Result<Self::Value, A::Error> {
        use serde::de::Error;
        let most = self.0.min(INFO_MOST);
        // Each member's last value, as serde_json's own maps keep it: one too big may still be written again, smaller.
        // Only the names can't get smaller: once they alone are too much, nothing more is kept.
        let mut out: std::collections::BTreeMap<String, Option<(Value, usize)>> = std::collections::BTreeMap::new();
        let mut names = 1;
        let mut fits = names <= most;
        let mut first = true;
        while let Some(k) = m.next_key::<String>()? {
            if std::mem::take(&mut first) && k == RAW_VALUE {
                let text = m.next_value_seed(RawText)?;
                let mut d = serde_json::Deserializer::from_str(&text);
                let v = serde::Deserializer::deserialize_any(&mut d, self).map_err(A::Error::custom)?;
                d.end().map_err(A::Error::custom)?;
                return Ok(v);
            }
            if fits && !out.contains_key(&k) {
                // (The name's quotes, colon, comma and a value of one byte.)
                names += k.len() + 5;
                fits = names <= most;
            }
            // (The value gets what the names leave, with the byte counted for it: one that takes more would make this
            // object too big, unless it is written again.)
            let v = m.next_value_seed(Inside(Within(if fits { most - names + 1 } else { 0 })))?;
            if fits {
                out.insert(k, v);
            } else {
                out.clear();
            }
        }
        if !fits {
            return Ok(None);
        }
        let mut size = names;
        let mut o = serde_json::Map::new();
        for (k, v) in out {
            let Some((v, n)) = v else { return Ok(None) };
            size += n - 1;
            o.insert(k, v);
        }
        Ok((size <= most).then_some((Value::Object(o), size.max(2))))
    }
}

/// Whether `body` is an HDPlay op, read without building it ([`Head`]) when it is bigger than any op but a file (and so
/// one only if it is a file).
fn is_op(body: &[u8]) -> bool {
    if body.len() > BODY_MOST {
        serde_json::from_slice::<Head>(body).is_ok_and(|h| h.p.as_deref() == Some(P) && h.op.as_deref() == Some("items"))
    } else {
        serde_json::from_slice::<Value>(body).is_ok_and(|v| v["p"] == P)
    }
}

/// An inscription bigger than [`BODY_MOST`]: a listings file from [`FILES_FROM`], or nothing. Its `p`, `op` and `tag`
/// are read first ([`Head`]), then its signature, then (read once, as every op) the file itself ([`items_file`]).
fn big_born(l: &Logged, c: u16, b: &Born) -> Result<()> {
    if !files_on(b) {
        return Ok(());
    }
    let Ok(h) = serde_json::from_slice::<Head>(b.body) else { return Ok(()) };
    if h.p.as_deref() != Some(P) || h.op.as_deref() != Some("items") {
        return Ok(());
    }
    let (Some(tag), Some(signer)) = (h.tag.filter(|t| tag_ok(t)), b.signer.as_deref()) else { return Ok(()) };
    let Some(text) = signed(b.body, signer) else { return Ok(()) };
    let seen = KeyBuf::new().u16(c).bytes(&Sha256::digest(format!("{signer}\n{text}"))).done();
    if l.get(SEEN, &seen)?.is_some() {
        return Ok(());
    }
    l.put(SEEN, &seen, &b.number.to_be_bytes())?;
    if b.landed.as_deref() != Some(signer) {
        return Ok(());
    }
    drop(text);
    items_file(l, c, b, &tag, signer)
}

/// An op's signature (docs/HDPLAY.md "Signed ops"): the body's last member is `"sig"`, written last as
/// `,"sig":"<base64>"}` with nothing after it, and is a Dogecoin signed message ([`MAGIC`]) by `signer`'s key over the
/// body with that cut to `}`: the exact bytes inscribed, less the signature. The text signed, when it checks.
pub fn signed(body: &[u8], signer: &str) -> Option<String> {
    use base64::Engine as _;
    const MARK: &str = ",\"sig\":\"";
    let s = std::str::from_utf8(body).ok()?;
    let head = s.strip_suffix("\"}")?;
    let at = head.rfind(MARK)?;
    let sig = &head[at + MARK.len()..];
    if sig.is_empty() || !sig.bytes().all(|x| x.is_ascii_alphanumeric() || matches!(x, b'+' | b'/' | b'=')) {
        return None;
    }
    let text = format!("{}}}", &head[..at]);
    let raw = base64::engine::general_purpose::STANDARD.decode(sig).ok()?;
    if raw.len() != 65 || !(27..=34).contains(&raw[0]) {
        return None;
    }
    let rec = secp256k1::ecdsa::RecoveryId::from_i32(((raw[0] - 27) & 3) as i32).ok()?;
    let rs = secp256k1::ecdsa::RecoverableSignature::from_compact(&raw[1..], rec).ok()?;
    let pk = secp256k1::SECP256K1.recover_ecdsa(&secp256k1::Message::from_digest(message_digest(&text)), &rs).ok()?;
    let ser = if raw[0] >= 31 { pk.serialize().to_vec() } else { pk.serialize_uncompressed().to_vec() };
    let (_, h) = crate::address::decode_base58check(signer)?;
    (h[..] == arcade_chain::hash::hash160(&ser)[..]).then_some(text)
}

/// The digest a Dogecoin signed message of `text` signs: sha256d(varstr(MAGIC) ++ varstr(text)).
pub fn message_digest(text: &str) -> [u8; 32] {
    let mut m = Vec::new();
    for b in [MAGIC.as_bytes(), text.as_bytes()] {
        write_varint(&mut m, b.len() as u64);
        m.extend_from_slice(b);
    }
    arcade_chain::hash::sha256d(&m).0
}

/// The tag's game, when it counts at `h`.
fn live_game(l: &Logged, p: &ChainParams, c: u16, tag: &str, h: u32) -> Result<Option<Value>> {
    Ok(l.j(GAME, &tag_key(c, tag))?.filter(|g| live(p, g, h)))
}

/// A game's row, kept in the list of games whose saves are on Dogemaps when they are (what a map's move looks at).
fn game_put(l: &Logged, c: u16, tag: &str, g: &Value) -> Result<()> {
    let key = tag_key(c, tag);
    let on_maps = g["saves"]["on"] == "dogemap";
    if on_maps != l.get(MAP_GAME, &key)?.is_some() {
        if on_maps {
            l.put(MAP_GAME, &key, &[])?;
        } else {
            l.del(MAP_GAME, &key)?;
        }
    }
    jput(l, GAME, &key, g)
}

/// A key under a game's tag: C|tag|rest.
fn tagged(c: u16, tag: &str, rest: &[u8]) -> Vec<u8> {
    KeyBuf::new().u16(c).var(tag.as_bytes()).bytes(rest).done()
}

/// An item's (or map's) listing row, kept under its game's tag too.
fn listing_put(l: &Logged, ck: &[u8], tag: &str, mut row: Value) -> Result<()> {
    listing_del(l, ck)?;
    let c = u16::from_be_bytes([ck[0], ck[1]]);
    row["tag"] = json!(tag);
    l.put(LIST_TAG, &tagged(c, tag, &ck[2..]), &[])?;
    jput(l, LISTING, ck, &row)
}

fn listing_del(l: &Logged, ck: &[u8]) -> Result<()> {
    let Some(old) = l.j(LISTING, ck)? else { return Ok(()) };
    let c = u16::from_be_bytes([ck[0], ck[1]]);
    if let Some(t) = old["tag"].as_str() {
        l.del(LIST_TAG, &tagged(c, t, &ck[2..]))?;
    }
    l.del(LISTING, ck)
}

/// A market fee still owed on an item or map, kept under its game's tag too.
fn fee_put(l: &Logged, ck: &[u8], tag: &str, mut row: Value) -> Result<()> {
    fee_del(l, ck)?;
    let c = u16::from_be_bytes([ck[0], ck[1]]);
    row["tag"] = json!(tag);
    l.put(FEE_TAG, &tagged(c, tag, &ck[2..]), &[])?;
    jput(l, FEE, ck, &row)
}

fn fee_del(l: &Logged, ck: &[u8]) -> Result<()> {
    let Some(old) = l.j(FEE, ck)? else { return Ok(()) };
    let c = u16::from_be_bytes([ck[0], ck[1]]);
    if let Some(t) = old["tag"].as_str() {
        l.del(FEE_TAG, &tagged(c, t, &ck[2..]))?;
    }
    l.del(FEE, ck)
}

/// Something is built on a game: a real item opened, sold or minted.
fn built(l: &Logged, c: u16, tag: &str, h: u32) -> Result<()> {
    let key = tag_key(c, tag);
    if let Some(mut g) = l.j(GAME, &key)? {
        if g["built"].is_null() {
            g["built"] = json!(h);
            game_put(l, c, tag, &g)?;
        }
    }
    Ok(())
}

fn deploy(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value, signer: &str) -> Result<()> {
    if v["v"].as_u64() != Some(V) || live_game(l, b.params, c, tag, b.height)?.is_some() {
        return Ok(());
    }
    let Some(set) = settings_of(b.params, v, signer) else { return Ok(()) };
    let saves = match &v["saves"] {
        Value::Null => None,
        s => match saves_of(s, b.height) {
            Some(x) => Some(x),
            None => return Ok(()),
        },
    };
    if !v["series"].is_object() || !(v["test"].is_null() || v["test"].is_boolean()) {
        return Ok(());
    }
    // A name a live game holds: the deploy counts for nothing, and the tag stays free. (After the checks that read
    // no other game.)
    if names_on(b) && name_held(l, b.params, c, set["name"].as_str().unwrap_or(""), None, b.height)? {
        return Ok(());
    }
    let test = v["test"] == true;
    if !take_series(l, c, b, tag, b.number, 1, test, &v["series"], signer, LEAST_ITEMS)? {
        return Ok(());
    }
    let snap = json!({"from": b.height, "bps": set["bps"], "min": set["min"], "pay": set["pay"], "smax": saves.as_ref().map(|s| s.1).unwrap_or(0), "name": set["name"]});
    game_put(l, c, tag, &json!({
        "id": iid_str(b.iid), "g": b.number, "h": b.height, "owner": signer, "deployer": signer, "minters": [], "name": set["name"],
        "hist": [snap], "saves": saves.map(|s| s.0), "closed": null, "built": null,
    }))
}

/// A deploy's `saves`, checked: ({on, from, slots (player saves), carry_from}, max bytes). None: not valid, and the
/// deploy counts for nothing. `on` is "dogemap" (a claimed Dogemap's holder), "player" (a player's own slots) or "item"
/// (the holder of one of the game's items whose kind has `saves`). `carry` (not for player saves): a save goes on
/// with its map or item to the next holder.
fn saves_of(s: &Value, h: u32) -> Option<(Value, u64)> {
    let max = match &s["max"] {
        Value::Null => SAVE_DEFAULT,
        m => m.as_u64().filter(|m| (1..=BODY_MOST as u64).contains(m))?,
    };
    let from = match &s["from"] {
        Value::Null => 0,
        f => f.as_u64()?,
    };
    let on = s["on"].as_str().filter(|o| matches!(*o, "dogemap" | "player" | "item"))?;
    let carry = match &s["carry"] {
        Value::Null => false,
        x => x.as_bool()?,
    };
    let mut o = json!({"on": on, "from": from, "carry_from": if carry && on != "player" { json!(h) } else { Value::Null }});
    if on == "player" {
        // (Left out: unlimited, kept as null.)
        o["slots"] = match &s["slots"] {
            Value::Null => Value::Null,
            x => json!(x.as_u64().filter(|n| (1..=MOST_SLOTS).contains(n))?),
        };
    }
    Some((o, max))
}

fn series(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value, signer: &str) -> Result<()> {
    let Some(g) = live_game(l, b.params, c, tag, b.height)? else { return Ok(()) };
    if !g["closed"].is_null() || !maker(&g, signer) {
        return Ok(());
    }
    let Some(n) = v["n"].as_u64().filter(|n| (1..=1_000_000).contains(n)) else { return Ok(()) };
    if !(v["test"].is_null() || v["test"].is_boolean()) {
        return Ok(());
    }
    let test = v["test"] == true;
    let gn = g["g"].as_u64().unwrap_or(0);
    // A real series is fixed once inscribed; a test series after it counts for nothing.
    if l.get(SERIES, &series_key(c, tag, gn, n as u32, false))?.is_some() {
        return Ok(());
    }
    take_series(l, c, b, tag, gn, n as u32, test, v, signer, 1).map(|_| ())
}

/// A series' items (`s`: {kinds, items}) for game `g` of `tag`, signed by `signer`: kept when at least `least` pass.
#[allow(clippy::too_many_arguments)]
fn take_series(l: &Logged, c: u16, b: &Born, tag: &str, g: u64, n: u32, test: bool, s: &Value, signer: &str, least: usize) -> Result<bool> {
    let p = b.params;
    let Some(kinds) = kinds_of(&s["kinds"]) else { return Ok(false) };
    // The items: a list, or the id of a listings file by the same signer for this tag and series ([`file_items`]).
    let file = match &s["items"] {
        // (Before listings files' height a string is no list, as in the releases before them.)
        Value::String(_) if !files_on(b) => return Ok(false),
        Value::String(id) => match file_items(l, c, b, tag, n, id, signer)? {
            // (Its id in the standard form, however the op writes it.)
            Some(x) => Some((parse_iid(id).map_or_else(|| id.clone(), |i| iid_str(&i)), x)),
            None => return Ok(false),
        },
        _ => None,
    };
    let list = match &file {
        Some((_, row)) => Entries::of_row(row),
        None => s["items"].as_array().map(|a| Entries::List(a)),
    };
    let Some(list) = list.filter(|a| a.len() <= MOST_ITEMS) else { return Ok(false) };
    let mut seen = std::collections::HashSet::new();
    // The entries that count: (place in the list, item, whether it had a row). Each is read again when it is written, so
    // a file's are never all built at once.
    let mut ok: Vec<(usize, [u8; 36], bool)> = Vec::new();
    for i in 0..list.len() {
        // (A file's entry that can't be read: none of its entries count.)
        let Some(e) = list.get(i) else { return Ok(false) };
        let Some(iid) = e["id"].as_str().and_then(parse_iid).filter(|_| entry_of(&e).is_some()) else { continue };
        if !seen.insert(iid) {
            continue;
        }
        let ck = k(c, &iid);
        let Some(cand) = l.j(CAND, &ck)? else { continue };
        if cand["s"] != signer || cand["h"] != signer {
            continue;
        }
        let was = l.j(ITEM, &ck)?;
        if let Some(x) = &was {
            let gone = game_of(l, p, c, x, b.height)?.is_none();
            let from_test = x["tag"] == tag && x["g"] == g && x["test"] == true && !test;
            if !gone && !from_test {
                continue;
            }
        }
        ok.push((i, iid, was.is_some()));
    }
    if ok.len() < least.max(1) {
        return Ok(false);
    }
    jput(l, DEF, &KeyBuf::new().u16(c).u64(b.number).done(), &json!({"kinds": kinds}))?;
    for (i, iid, was) in &ok {
        let ck = k(c, iid);
        // (Both were there above, and nothing written here changes them.)
        let Some(e) = list.get(*i) else { continue };
        let (Some(mut it), Some(cand)) = (entry_of(&e), l.j(CAND, &ck)?) else { continue };
        if *was {
            // A new life: what the old one left counts for nothing.
            if let Some(o) = l.j(OPEN, &ck)? {
                l.del(OPENED, &kv(c, o["by"].as_str().unwrap_or(""), iid))?;
                l.del(OPEN, &ck)?;
            }
            listing_del(l, &ck)?;
            fee_del(l, &ck)?;
            if l.get(MINT, &ck)?.is_some() {
                l.del(MINT, &ck)?;
            }
        }
        for (f, x) in [("tag", json!(tag)), ("g", json!(g)), ("s", json!(n)), ("test", json!(test)), ("h", json!(b.height)), ("def", json!(b.number))] {
            it[f] = x;
        }
        jput(l, ITEM, &ck, &it)?;
        l.put(HELD, &kv(c, cand["h"].as_str().unwrap_or(""), iid), &[])?;
        if e.get("psbt").is_some() {
            mint_offer(l, &ck, &cand, &e, p, signer, b.number, b.height)?;
        }
    }
    let sk = series_key(c, tag, g, n, test);
    let count = l.j(SERIES, &sk)?.and_then(|x| x["count"].as_u64()).unwrap_or(0) + ok.len() as u64;
    let mut row = json!({"h": b.height, "id": iid_str(b.iid), "count": count});
    if let Some((id, _)) = &file {
        row["file"] = json!(id);
    }
    jput(l, SERIES, &sk, &row)?;
    Ok(true)
}

/// A series' entries: the list in its op, or a listings file's row ([`FILE_ITEMS`]), whose entries are found in its text
/// and built one at a time.
enum Entries<'a> {
    List(&'a [Value]),
    File(Vec<&'a serde_json::value::RawValue>),
}

impl<'a> Entries<'a> {
    fn of_row(row: &'a [u8]) -> Option<Self> {
        serde_json::from_slice::<std::collections::BTreeMap<&str, Vec<&serde_json::value::RawValue>>>(row).ok()?.remove("items").map(Entries::File)
    }
    fn len(&self) -> usize {
        match self {
            Entries::List(a) => a.len(),
            Entries::File(a) => a.len(),
        }
    }
    /// Entry `i` (None: past the end, or it can't be read). A file's is read as deep in as it is in its row, where
    /// serde_json's depth limit counts the row's own object and list too.
    fn get(&self, i: usize) -> Option<std::borrow::Cow<'a, Value>> {
        match self {
            Entries::List(a) => a.get(i).map(std::borrow::Cow::Borrowed),
            Entries::File(a) => {
                let [[e]] = serde_json::from_str::<[[Value; 1]; 1]>(&format!("[[{}]]", a.get(i)?.get())).ok()?;
                Some(std::borrow::Cow::Owned(e))
            }
        }
    }
}

/// One entry of a listings file as read ([`items_file`]): only the fields HDPlay reads ([`FILE_FIELDS`]); any other
/// member is skipped as it is read, never built. (A member written twice: the last, as serde_json's own maps.) Not an
/// object, or a field but the offer's too big for any item to keep ([`Within`]): None, left out.
struct Slot(Option<serde_json::Map<String, Value>>);

impl<'de> serde::Deserialize<'de> for Slot {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Slot;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an item entry")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> std::result::Result<Slot, A::Error> {
                // (None: a field whose last value is too big.)
                let mut e: std::collections::BTreeMap<String, Option<Value>> = std::collections::BTreeMap::new();
                while let Some(k) = m.next_key::<String>()? {
                    if FILE_FIELDS.contains(&k.as_str()) {
                        // (An id is kept in its standard form, so it may be written longer here.)
                        let most = match k.as_str() {
                            "id" => usize::MAX,
                            "psbt" => PSBT_MOST,
                            _ => INFO_MOST,
                        };
                        let v = m.next_value_seed(Within(most))?;
                        e.insert(k, v);
                    } else {
                        m.next_value::<IgnoredAny>()?;
                    }
                }
                // (A price or psbt too big is none: the entry is kept without its offer.)
                e.retain(|k, v| v.is_some() || !matches!(k.as_str(), "price" | "psbt"));
                Ok(Slot(e.into_iter().map(|(k, v)| Some((k, v?))).collect()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut q: A) -> std::result::Result<Slot, A::Error> {
                while q.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Slot(None))
            }
            fn visit_bool<E>(self, _: bool) -> std::result::Result<Slot, E> {
                Ok(Slot(None))
            }
            fn visit_i64<E>(self, _: i64) -> std::result::Result<Slot, E> {
                Ok(Slot(None))
            }
            fn visit_u64<E>(self, _: u64) -> std::result::Result<Slot, E> {
                Ok(Slot(None))
            }
            fn visit_f64<E>(self, _: f64) -> std::result::Result<Slot, E> {
                Ok(Slot(None))
            }
            fn visit_str<E>(self, _: &str) -> std::result::Result<Slot, E> {
                Ok(Slot(None))
            }
            fn visit_unit<E>(self) -> std::result::Result<Slot, E> {
                Ok(Slot(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// A listings file's body as read: its `n` and the entries kept; every other member skipped as it is read.
struct FileBody {
    n: Option<u64>,
    items: Option<Kept>,
}

/// What is kept of a file's entries: its row ([`FILE_ITEMS`]) as JSON text, and how many entries are in it.
struct Kept {
    row: String,
    count: usize,
}

impl<'de> serde::Deserialize<'de> for FileBody {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::{IgnoredAny, MapAccess, Visitor};
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = FileBody;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a listings file")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> std::result::Result<FileBody, A::Error> {
                let mut f = FileBody { n: None, items: None };
                while let Some(k) = m.next_key::<String>()? {
                    match k.as_str() {
                        "n" => f.n = m.next_value_seed(Within(INFO_MOST))?.and_then(|n| n.as_u64()),
                        // (Not a list: no entries, and the file counts for nothing.)
                        "items" => {
                            // (Written twice: the last. What was kept of the first goes before it is read.)
                            f.items = None;
                            f.items = m.next_value::<ItemsOf>()?.0;
                        }
                        _ => {
                            m.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(f)
            }
        }
        d.deserialize_map(V)
    }
}

/// A file's `items`: what is kept of its entries when it is a list of at most [`MOST_ITEMS`] (None past that, or when it
/// isn't a list: read no further than the limit). Each entry becomes its kept text as it is read, so only one is ever
/// built at a time.
struct ItemsOf(Option<Kept>);

impl<'de> serde::Deserialize<'de> for ItemsOf {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ItemsOf;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a list of entries")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut q: A) -> std::result::Result<ItemsOf, A::Error> {
                let mut kept = Kept { row: "{\"items\":[".into(), count: 0 };
                let mut seen = std::collections::HashSet::new();
                let mut n = 0;
                while let Some(Slot(e)) = q.next_element::<Slot>()? {
                    if n == MOST_ITEMS {
                        // (One past the most: not a listings file. The rest is still read through, unbuilt.)
                        while q.next_element::<IgnoredAny>()?.is_some() {}
                        return Ok(ItemsOf(None));
                    }
                    n += 1;
                    let Some((iid, e)) = e.and_then(kept_entry) else { continue };
                    if seen.insert(iid) {
                        if kept.count > 0 {
                            kept.row.push(',');
                        }
                        kept.row.push_str(&e.to_string());
                        kept.count += 1;
                    }
                }
                kept.row.push_str("]}");
                Ok(ItemsOf(Some(kept)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> std::result::Result<ItemsOf, A::Error> {
                while m.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(ItemsOf(None))
            }
            fn visit_bool<E>(self, _: bool) -> std::result::Result<ItemsOf, E> {
                Ok(ItemsOf(None))
            }
            fn visit_i64<E>(self, _: i64) -> std::result::Result<ItemsOf, E> {
                Ok(ItemsOf(None))
            }
            fn visit_u64<E>(self, _: u64) -> std::result::Result<ItemsOf, E> {
                Ok(ItemsOf(None))
            }
            fn visit_f64<E>(self, _: f64) -> std::result::Result<ItemsOf, E> {
                Ok(ItemsOf(None))
            }
            fn visit_str<E>(self, _: &str) -> std::result::Result<ItemsOf, E> {
                Ok(ItemsOf(None))
            }
            fn visit_unit<E>(self) -> std::result::Result<ItemsOf, E> {
                Ok(ItemsOf(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// A listings file (docs/HDPLAY.md 5.1): a series' item entries (with their mint offers) inscribed on their own, for a
/// series too big to fit in its deploy or series. Inscribed by its signer to its own address, signed like every op,
/// from [`FILES_FROM`]; `n` the series it is for, `items` 1 to [`MOST_ITEMS`] entries in at most [`FILE_MOST`] bytes.
/// What is kept is only what HDPlay reads: each item once (the first entry for an id), the valid entries only
/// ([`entry_of`]), their [`FILE_FIELDS`] with the id in its standard form ([`iid_str`]), and an offer only as a whole-koinu `price` with a `psbt` of at most
/// [`PSBT_MOST`] characters. Its head (signer, tag, `n`, number, count, uses) is a row of its own, read first. Which
/// entries are the signer's items is checked when a deploy or series takes it ([`take_series`]), as for a list, so an
/// arcade that fills in the file before its items keeps it whole. It counts for nothing on its own.
fn items_file(l: &Logged, c: u16, b: &Born, tag: &str, signer: &str) -> Result<()> {
    let Ok(f) = serde_json::from_slice::<FileBody>(b.body) else { return Ok(()) };
    let Some(n) = f.n.filter(|n| (1..=1_000_000).contains(n)) else { return Ok(()) };
    let Some(kept) = f.items.filter(|x| x.count > 0) else { return Ok(()) };
    let key = k(c, b.iid);
    jput(l, FILE, &key, &json!({"s": signer, "tag": tag, "n": n, "h": b.height, "number": b.number, "count": kept.count, "uses": 0}))?;
    l.put(FILE_ITEMS, &key, kept.row.as_bytes())
}

/// One entry of a listings file as it is kept, with its item (None: not valid, left out).
fn kept_entry(e: serde_json::Map<String, Value>) -> Option<([u8; 36], Value)> {
    let mut e = Value::Object(e);
    let iid = e["id"].as_str().and_then(parse_iid)?;
    entry_of(&e)?;
    e["id"] = json!(iid_str(&iid));
    let offer = e["price"].as_u64().is_some_and(|x| x > 0) && e["psbt"].as_str().is_some_and(|x| x.len() <= PSBT_MOST);
    if !offer {
        if let Some(m) = e.as_object_mut() {
            m.remove("price");
            m.remove("psbt");
        }
    }
    Some((iid, e))
}

/// The entries of listings file `id`, when a deploy or series by `signer` for series `n` of `tag` may use it: the file
/// was kept ([`items_file`]), from the same signer, for the same tag and series, inscribed before it, and used fewer
/// than [`FILE_USES`] times. Its head is read first; only then its entries' row (for [`Entries::of_row`]), and the use is
/// counted. None: it may not, and the deploy or series counts for nothing.
#[allow(clippy::too_many_arguments)]
fn file_items(l: &Logged, c: u16, b: &Born, tag: &str, n: u32, id: &str, signer: &str) -> Result<Option<Vec<u8>>> {
    let Some(iid) = parse_iid(id) else { return Ok(None) };
    let key = k(c, &iid);
    let Some(mut f) = l.j(FILE, &key)? else { return Ok(None) };
    let mine = f["s"] == signer && f["tag"] == tag && f["n"].as_u64() == Some(n as u64) && f["number"].as_u64().is_some_and(|x| x < b.number);
    let uses = f["uses"].as_u64().unwrap_or(0);
    if !mine || uses >= FILE_USES {
        return Ok(None);
    }
    f["uses"] = json!(uses + 1);
    jput(l, FILE, &key, &f)?;
    l.get(FILE_ITEMS, &key)
}

/// A mint offer for one item (`e`: {price, psbt}) from `holder`: kept when the item is on the holder's address, alone at
/// its coin's start, and the offer spends that coin signed by the holder and pays the holder at least `price`.
#[allow(clippy::too_many_arguments)]
fn mint_offer(l: &Logged, ck: &[u8], cand: &Value, e: &Value, p: &ChainParams, holder: &str, number: u64, height: u32) -> Result<()> {
    let Some(price) = e["price"].as_u64().filter(|x| *x > 0) else { return Ok(()) };
    if cand["h"].as_str() != Some(holder) || cand["o"] != 0 {
        return Ok(());
    }
    let Some(script) = crate::address::script_for_address(p, holder) else { return Ok(()) };
    let Some(t) = cand["t"].as_str().and_then(|t| hex::decode(t).ok()).and_then(|t| <[u8; 32]>::try_from(t).ok()) else { return Ok(()) };
    let vout = cand["v"].as_u64().unwrap_or(0) as u32;
    let Ok((sig, pk, pay)) = offer(p, e["psbt"].as_str().unwrap_or(""), &t, vout, &script) else { return Ok(()) };
    if pay < price {
        return Ok(());
    }
    jput(l, MINT, ck, &json!({"price": price, "pay": pay, "to": holder, "sig": hex::encode(sig), "pk": hex::encode(pk), "t": cand["t"], "v": vout,
                              "psbt": e["psbt"], "by": number, "h": height}))
}

/// The owner's op on a live, open game: the game, to change.
fn owners_game(l: &Logged, c: u16, b: &Born, tag: &str, signer: &str) -> Result<Option<Value>> {
    Ok(live_game(l, b.params, c, tag, b.height)?.filter(|g| g["closed"].is_null() && g["owner"] == signer))
}

fn update(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value, signer: &str) -> Result<()> {
    let Some(mut g) = owners_game(l, c, b, tag, signer)? else { return Ok(()) };
    let hist = g["hist"].as_array().cloned().unwrap_or_default();
    let Some(last) = hist.last().cloned() else { return Ok(()) };
    let at = num(&v["from"]).unwrap_or(0).max(b.height as u64).max(last["from"].as_u64().unwrap_or(0));
    let mut s = last.clone();
    s["from"] = json!(at);
    // Fees only go down, once the game has a real series; while it has only test ones (or none), they may go up too.
    let raise = !has_real(l, c, tag, g["g"].as_u64().unwrap_or(0))?;
    if let Some(bps) = v["fee_bps"].as_u64().filter(|x| *x <= MOST_BPS && (raise || *x <= last["bps"].as_u64().unwrap_or(0))) {
        s["bps"] = json!(bps);
    }
    if let Some(min) = doge(&v["fee_min"]).map(|m| m.max(LEAST_FEE)).filter(|m| raise || *m <= last["min"].as_u64().unwrap_or(0)) {
        s["min"] = json!(min);
    }
    if let Some(a) = v["pay_to"].as_str().filter(|a| addr_ok(b.params, a)) {
        s["pay"] = json!(a);
    }
    if let Some(m) = v["saves"]["max"].as_u64().filter(|m| (1..=BODY_MOST as u64).contains(m) && !g["saves"].is_null()) {
        s["smax"] = json!(m);
    }
    let own = g["id"].as_str().map(str::to_string);
    let taken = |n: &str| -> Result<bool> { Ok(names_on(b) && name_held(l, b.params, c, n, own.as_deref(), b.height)?) };
    // A name another live game holds is skipped; the rest of the update still counts.
    if let Some(name) = v["name"].as_str().map(str::trim).filter(|n| (1..=64).contains(&n.chars().count())) {
        if !taken(name)? {
            s["name"] = json!(name);
            if at <= b.height as u64 {
                g["name"] = json!(name);
            }
        }
    }
    // Carrying saves on to the next holder may be turned on (from `from`), never off again.
    let carry_on = v["saves"]["carry"] == true && g["saves"].is_object() && g["saves"]["on"] != "player" && g["saves"]["carry_from"].is_null();
    if carry_on {
        g["saves"]["carry_from"] = json!(at);
    }
    // Nothing it may change changed: no new settings.
    let same = ["bps", "min", "pay", "smax", "name"].iter().all(|f| s[*f] == last[*f]);
    if same {
        return if carry_on { game_put(l, c, tag, &g) } else { Ok(()) };
    }
    let mut hist = hist;
    hist.push(s);
    // At most HIST_MOST kept: the oldest go once a later one is in effect. One that would leave more (all of them still
    // to come) counts for nothing.
    let in_effect = |x: &Value| x["from"].as_u64().unwrap_or(0) <= b.height as u64;
    while hist.len() > HIST_MOST && in_effect(&hist[1]) {
        hist.remove(0);
    }
    if hist.len() > HIST_MOST {
        return if carry_on { game_put(l, c, tag, &g) } else { Ok(()) };
    }
    g["hist"] = json!(hist);
    game_put(l, c, tag, &g)
}

/// Whether game `g` of `tag` has a real (not test) series inscribed.
fn has_real(l: &Logged, c: u16, tag: &str, g: u64) -> Result<bool> {
    let pre = KeyBuf::new().u16(c).var(tag.as_bytes()).u64(g).done();
    Ok(l.scan(SERIES, &pre)?.iter().any(|(key, _)| key.len() == pre.len() + 5 && key.last() == Some(&0)))
}

fn minters(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value, signer: &str) -> Result<()> {
    let Some(mut g) = owners_game(l, c, b, tag, signer)? else { return Ok(()) };
    let mut m: Vec<String> = g["minters"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    for a in v["remove"].as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
        m.retain(|x| x != a);
    }
    for a in v["add"].as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
        if addr_ok(b.params, a) && !m.iter().any(|x| x == a) && m.len() < MOST_MINTERS {
            m.push(a.to_string());
        }
    }
    g["minters"] = json!(m);
    game_put(l, c, tag, &g)
}

fn owner(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value, signer: &str) -> Result<()> {
    let Some(mut g) = owners_game(l, c, b, tag, signer)? else { return Ok(()) };
    let Some(to) = v["to"].as_str().filter(|a| addr_ok(b.params, a)) else { return Ok(()) };
    g["owner"] = json!(to);
    game_put(l, c, tag, &g)
}

fn close(l: &Logged, c: u16, b: &Born, tag: &str, signer: &str) -> Result<()> {
    let Some(mut g) = owners_game(l, c, b, tag, signer)? else { return Ok(()) };
    g["closed"] = json!(b.height);
    game_put(l, c, tag, &g)
}

fn save_born(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value, maker: &str) -> Result<()> {
    let Some(g) = live_game(l, b.params, c, tag, b.height)? else { return Ok(()) };
    if g["saves"].is_null() || (b.height as u64) < g["saves"]["from"].as_u64().unwrap_or(0) {
        return Ok(());
    }
    if b.body.len() as u64 > snap_at(&g, b.height)["smax"].as_u64().unwrap_or(0) {
        return Ok(());
    }
    let rev = num(&v["rev"]).unwrap_or(0);
    let row = json!({"i": iid_str(b.iid), "r": rev, "m": maker, "h": b.height});
    match g["saves"]["on"].as_str().unwrap_or("dogemap") {
        "player" => {
            let slots = g["saves"]["slots"].as_u64().unwrap_or(MOST_SLOTS);
            let Some(slot) = (match &v["slot"] {
                Value::Null => Some(1),
                x => num(x),
            })
            .filter(|s| (1..=slots).contains(s)) else {
                return Ok(());
            };
            let key = KeyBuf::new().u16(c).var(tag.as_bytes()).var(b"p").var(maker.as_bytes()).u64(slot).u64(b.number).done();
            jput(l, SLOT, &key, &row)
        }
        "item" => {
            // On an item of this game whose kind keeps saves, by its holder at this block.
            let Some(id) = v["item"].as_str().and_then(parse_iid) else { return Ok(()) };
            let ck = k(c, &id);
            let (Some(it), Some(cand)) = (l.j(ITEM, &ck)?, l.j(CAND, &ck)?) else { return Ok(()) };
            if it["tag"] != tag || cand["h"] != maker || !counts(l, b.params, c, &it, b.height)? || kind_of(l, c, &it)?["saves"] != true {
                return Ok(());
            }
            let key = KeyBuf::new().u16(c).var(tag.as_bytes()).var(b"i").bytes(&id).u64(b.number).done();
            jput(l, SLOT, &key, &row)
        }
        _ => {
            let Some(n) = v["map"].as_str().and_then(map_n) else { return Ok(()) };
            let key = KeyBuf::new().u16(c).var(tag.as_bytes()).u64(n).u64(b.number).done();
            jput(l, SAVE, &key, &row)?;
            // The seller saved again: the world they listed isn't the one they'd sell now.
            let mk = KeyBuf::new().u16(c).var(tag.as_bytes()).u64(n).done();
            if l.j(MLIST, &mk)?.is_some_and(|x| x["seller"].as_str() == Some(maker)) {
                l.del(MLIST, &mk)?;
            }
            Ok(())
        }
    }
}

/// Whether a PSBT carries input 1's previous transaction (a map's offer must: it shows the coin is the seller's).
fn has_prev(psbt_b64: &str, p: &ChainParams) -> bool {
    use base64::Engine as _;
    let Ok(b) = base64::engine::general_purpose::STANDARD.decode(psbt_b64.trim()) else { return false };
    if b.get(..5) != Some(&b"psbt\xff"[..]) {
        return false;
    }
    let mut i = 5;
    let Some(global) = read_map(&b, &mut i) else { return false };
    let Some(raw) = global.iter().find(|(k, _)| k.as_slice() == [0u8]).map(|x| x.1.clone()) else { return false };
    let Ok(tx) = Tx::parse_with(&raw, &p.format) else { return false };
    let mut maps = Vec::new();
    for _ in 0..tx.inputs.len() {
        let Some(m) = read_map(&b, &mut i) else { return false };
        maps.push(m);
    }
    maps.get(1).is_some_and(|m| m.iter().any(|(k, _)| k.as_slice() == [0u8]))
}

/// A Dogemap's claim inscription, when "<n>.dogemap" is claimed: (n, its inscription id).
fn claim_of(l: &Logged, c: u16, map: &str) -> Result<Option<(u64, [u8; 36])>> {
    let Some(n) = map_n(map) else { return Ok(None) };
    let Some(v) = l.get(crate::maps::MAP, &crate::maps::claim_key(c, "dogemap", n))? else { return Ok(None) };
    Ok((v.len() == 44).then(|| (n, v[8..44].try_into().unwrap())))
}

/// A Dogemap listed with its world, in a game whose saves are on Dogemaps and carried on. The seller holds the map,
/// alone at the start of its coin, and owes no fee on it; `save` names their newest save on it (the world the buyer is
/// shown); the offer carries the coin's previous transaction. A later save by the seller ends the listing.
fn map_list_born(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value, seller: &str) -> Result<()> {
    let Some(g) = live_game(l, b.params, c, tag, b.height)? else { return Ok(()) };
    let carry_from = g["saves"]["carry_from"].as_u64();
    if g["saves"]["on"] != "dogemap" || carry_from.is_none_or(|f| (b.height as u64) < f) {
        return Ok(());
    }
    let Some((n, claim)) = claim_of(l, c, v["map"].as_str().unwrap_or(""))? else { return Ok(()) };
    if l.get(FEE, &k(c, &claim))?.is_some() {
        return Ok(());
    }
    let Some((op, off)) = crate::ord::place_in(l, c, &claim)? else { return Ok(()) };
    if off != 0 {
        return Ok(());
    }
    let (Some(price), Some(fee)) = (v["price"].as_u64(), v["fee"].as_u64().or(Some(0))) else { return Ok(()) };
    let s = snap_at(&g, b.height);
    if fee < least_fee(&s, price) || fee >= price {
        return Ok(());
    }
    // The world it is sold with: the seller's newest save on this map.
    let Some(save) = v["save"].as_str().and_then(parse_iid) else { return Ok(()) };
    let mk = KeyBuf::new().u16(c).var(tag.as_bytes()).u64(n).done();
    let mut best: Option<((u64, u64), Value)> = None;
    for (sk, sv) in l.scan(SAVE, &mk)? {
        let Ok(mut row) = serde_json::from_slice::<Value>(&sv) else { continue };
        if row["m"].as_str() != Some(seller) || sk.len() < 8 {
            continue;
        }
        let number = u64::from_be_bytes(sk[sk.len() - 8..].try_into().unwrap());
        row["number"] = json!(number);
        let r = (row["r"].as_u64().unwrap_or(0), number);
        if best.as_ref().is_none_or(|(x, _)| r > *x) {
            best = Some((r, row));
        }
    }
    let Some((_, world)) = best.filter(|(_, w)| w["i"].as_str() == Some(iid_str(&save).as_str())) else { return Ok(()) };
    let Some(seller_script) = crate::address::script_for_address(b.params, seller) else { return Ok(()) };
    let psbt = v["psbt"].as_str().unwrap_or("");
    if !has_prev(psbt, b.params) {
        return Ok(());
    }
    let Ok((sig, pk, paid)) = offer(b.params, psbt, &op.txid.0, op.vout, &seller_script) else { return Ok(()) };
    if paid < price - fee {
        return Ok(());
    }
    jput(l, MLIST, &mk, &json!({"id": iid_str(b.iid), "number": b.number, "h": b.height, "price": price, "fee": fee, "to": s["pay"],
                                "seller": seller, "claim": iid_str(&claim), "map": format!("{n}.dogemap"), "t": hex::encode(op.txid.0), "v": op.vout,
                                "sig": hex::encode(sig), "pk": hex::encode(pk), "pay": paid, "psbt": psbt, "save": world}))
}

/// A Dogemap moved: for each game that carries Dogemap saves on, the save it takes to its next holder. That is the
/// newest save (highest rev, then newest) its last holder made while they held it, else what it carried to them.
/// The last holder is the key that spent it (its input's own public key).
fn map_moved(l: &Logged, c: u16, m: &Moved) -> Result<()> {
    let Some(v) = l.get(crate::maps::BY_IID, &KeyBuf::new().u16(c).bytes(m.iid).done())? else { return Ok(()) };
    let ns = KeyBuf::new().var(b"dogemap").done();
    if v.len() != ns.len() + 8 || v[..ns.len()] != ns[..] {
        return Ok(());
    }
    let n = u64::from_be_bytes(v[ns.len()..].try_into().unwrap());
    let to = m.to.clone().filter(|_| m.at.is_some());
    let last = m
        .tx
        .and_then(|tx| tx.inputs.iter().find(|i| i.prevout.txid == *m.from_txid))
        .and_then(|i| pushes(&i.script_sig))
        .and_then(|p| p.last().cloned())
        .filter(|pk| (pk.len() == 33 || pk.len() == 65) && secp256k1::PublicKey::from_slice(pk).is_ok())
        .map(|pk| crate::address::base58check(m.params.p2pkh_version, &arcade_chain::hash::hash160(&pk)));
    let fk = k(c, m.iid);
    let fee_row = l.j(FEE, &fk)?;
    let mut owed = fee_row.as_ref().and_then(|f| f["owed"].as_u64()).unwrap_or(0);
    let mut owed_to = fee_row.as_ref().and_then(|f| f["to"].as_str().map(String::from)).unwrap_or_default();
    let (mut sold_for, mut owed_tag) = (
        fee_row.as_ref().and_then(|f| f["sold_for"].as_u64()).unwrap_or(0),
        fee_row.as_ref().and_then(|f| f["tag"].as_str().map(String::from)).unwrap_or_default(),
    );
    let paid_to = |addr: &str, skip_one: bool| -> u64 {
        let Some(tx) = m.tx else { return 0 };
        let s = crate::address::script_for_address(m.params, addr).unwrap_or_default();
        tx.outputs.iter().enumerate().filter(|(j, o)| !(skip_one && *j == 1) && !s.is_empty() && o.script_pubkey == s).map(|(_, o)| o.value).sum()
    };
    let mut sold = false;
    let pre = KeyBuf::new().u16(c).done();
    // Only the games whose saves are on Dogemaps (MAP_GAME), not every game.
    for (key, _) in l.scan(MAP_GAME, &pre)? {
        let Some(g) = l.j(GAME, &key)? else { continue };
        let Some(tag) = g_tag(&key[pre.len()..]) else { continue };
        if g["saves"]["on"] != "dogemap" {
            continue;
        }
        let ck = KeyBuf::new().u16(c).var(tag.as_bytes()).u64(n).done();
        // Listed with its world: taken by the listing's own signature (input 1), or ended by any other move.
        if let Some(x) = l.j(MLIST, &ck)? {
            l.del(MLIST, &ck)?;
            let taken = m.tx.is_some_and(|tx| {
                tx.inputs.get(1).is_some_and(|i| {
                    hex::encode(i.prevout.txid.0) == x["t"].as_str().unwrap_or("")
                        && Some(i.prevout.vout as u64) == x["v"].as_u64()
                        && pushes(&i.script_sig).is_some_and(|p| p.len() == 2 && hex::encode(&p[0]) == x["sig"].as_str().unwrap_or("") && hex::encode(&p[1]) == x["pk"].as_str().unwrap_or(""))
                })
            });
            if let (true, Some(t)) = (taken, to.as_ref()) {
                let (price, fee) = (x["price"].as_u64().unwrap_or(0), x["fee"].as_u64().unwrap_or(0));
                let fee_to = x["to"].as_str().unwrap_or("").to_string();
                let paid = if fee == 0 { 0 } else { paid_to(&fee_to, true) };
                let row = json!({"tag": tag, "buyer": t, "seller": x["seller"], "price": price, "fee": fee, "paid": paid >= fee, "h": m.height,
                                 "txid": m.txid.to_hex(), "listing": x["id"], "map": x["map"], "save": x["save"]["i"]});
                sale_row(l, c, m, &tag, row, [t.as_str(), x["seller"].as_str().unwrap_or("")])?;
                owed = (owed + fee).saturating_sub(paid);
                (sold_for, owed_to, owed_tag) = (price, fee_to, tag.clone());
                sold = true;
                // The buyer gets the world they were shown.
                jput(l, CARRY, &ck, &json!({"to": t, "at": m.height, "save": x["save"]}))?;
                continue;
            }
        }
        let carry_from = g["saves"]["carry_from"].as_u64();
        if carry_from.is_none_or(|f| (m.height as u64) < f) {
            continue;
        }
        let old = l.j(CARRY, &ck)?;
        let with_last = old.as_ref().filter(|o| last.is_some() && o["to"].as_str() == last.as_deref());
        let since = with_last.and_then(|o| o["at"].as_u64()).unwrap_or(0);
        let mut best: Option<Value> = with_last.map(|o| o["save"].clone()).filter(|s| !s.is_null());
        let rank = |x: &Value| (x["r"].as_u64().unwrap_or(0), x["number"].as_u64().unwrap_or(0));
        if let Some(a) = &last {
            for (sk, sv) in l.scan(SAVE, &ck)? {
                let Ok(mut row) = serde_json::from_slice::<Value>(&sv) else { continue };
                let h = row["h"].as_u64().unwrap_or(0);
                if row["m"].as_str() != Some(a.as_str()) || h < since || h > m.height as u64 || sk.len() < 8 {
                    continue;
                }
                row["number"] = json!(u64::from_be_bytes(sk[sk.len() - 8..].try_into().unwrap()));
                if best.as_ref().is_none_or(|b| rank(&row) > rank(b)) {
                    best = Some(row);
                }
            }
        }
        match &to {
            Some(t) => jput(l, CARRY, &ck, &json!({"to": t, "at": m.height, "save": best.unwrap_or(Value::Null)}))?,
            None if old.is_some() => l.del(CARRY, &ck)?,
            None => {}
        }
    }
    // A fee a map's market sale owes: paid by sending the map to its holder's own address with the fee to the game's
    // pay_to in the same transaction.
    if !sold && owed > 0 && to.is_some() && to == last {
        owed = owed.saturating_sub(paid_to(&owed_to, false));
    }
    if owed > 0 {
        fee_put(l, &fk, &owed_tag, json!({"owed": owed, "sold_for": sold_for, "to": owed_to, "h": m.height, "map": format!("{n}.dogemap")}))?;
    } else if fee_row.is_some() {
        fee_del(l, &fk)?;
    }
    Ok(())
}

/// The item an op names (`item`), of `tag`, when it counts at the op's block and `n` (if given) matches: (key, item,
/// its place now, its game).
fn named(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value) -> Result<Option<(Vec<u8>, Value, Value, Value)>> {
    let Some(id) = v["item"].as_str().and_then(parse_iid) else { return Ok(None) };
    let ck = k(c, &id);
    let (Some(it), Some(cand)) = (l.j(ITEM, &ck)?, l.j(CAND, &ck)?) else { return Ok(None) };
    if it["tag"] != tag || (!v["n"].is_null() && v["n"] != it["n"]) || !counts(l, b.params, c, &it, b.height)? {
        return Ok(None);
    }
    let Some(g) = game_of(l, b.params, c, &it, b.height)? else { return Ok(None) };
    Ok(Some((ck, it, cand, g)))
}

fn live_listing(l: &Logged, ck: &[u8], cand: &Value) -> Result<bool> {
    Ok(l.j(LISTING, ck)?.is_some_and(|x| x["t"] == cand["t"] && x["v"] == cand["v"]))
}

fn offer_born(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value, signer: &str) -> Result<()> {
    let Some((ck, _, cand, g)) = named(l, c, b, tag, v)? else { return Ok(()) };
    if !g["closed"].is_null() || !maker(&g, signer) || cand["h"] != signer {
        return Ok(());
    }
    if v["psbt"].is_null() {
        if l.get(MINT, &ck)?.is_some() {
            l.del(MINT, &ck)?;
        }
        return Ok(());
    }
    mint_offer(l, &ck, &cand, v, b.params, signer, b.number, b.height)
}

fn open_born(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value, by: &str) -> Result<()> {
    let Some((ck, it, cand, g)) = named(l, c, b, tag, v)? else { return Ok(()) };
    if maker(&g, by) || cand["h"] != by {
        return Ok(());
    }
    if l.get(OPEN, &ck)?.is_some() || l.get(FEE, &ck)?.is_some() || live_listing(l, &ck, &cand)? {
        return Ok(());
    }
    let kc = kind_of(l, c, &it)?;
    if kc["open"] == false {
        return Ok(());
    }
    let map = if kc["on"] == "dogemap" {
        let Some(m) = v["map"].as_str() else { return Ok(()) };
        let Some(n) = map_n(m) else { return Ok(()) };
        if l.get(crate::maps::MAP, &crate::maps::claim_key(c, "dogemap", n))?.is_none() {
            return Ok(());
        }
        json!(m)
    } else {
        Value::Null
    };
    jput(l, OPEN, &ck, &json!({"receipt": iid_str(b.iid), "by": by, "map": map, "h": b.height, "number": b.number, "tag": tag}))?;
    l.put(OPENED, &kv(c, by, &ck[2..]), &[])?;
    if it["test"] != true {
        built(l, c, tag, b.height)?;
    }
    Ok(())
}

fn list_born(l: &Logged, c: u16, b: &Born, tag: &str, v: &Value, seller: &str) -> Result<()> {
    if v["item"].is_null() && !v["map"].is_null() {
        return map_list_born(l, c, b, tag, v, seller);
    }
    let Some((ck, it, cand, g)) = named(l, c, b, tag, v)? else { return Ok(()) };
    if maker(&g, seller) || cand["h"] != seller || cand["o"] != 0 || l.get(FEE, &ck)?.is_some() {
        return Ok(());
    }
    if l.get(OPEN, &ck)?.is_some() && kind_of(l, c, &it)?["sell_opened"] != true {
        return Ok(());
    }
    let (Some(price), Some(fee)) = (v["price"].as_u64(), v["fee"].as_u64().or(Some(0))) else { return Ok(()) };
    let s = snap_at(&g, b.height);
    if fee < least_fee(&s, price) || fee >= price {
        return Ok(());
    }
    let Some(seller_script) = crate::address::script_for_address(b.params, seller) else { return Ok(()) };
    let Some(t) = cand["t"].as_str().and_then(|t| hex::decode(t).ok()).and_then(|t| <[u8; 32]>::try_from(t).ok()) else { return Ok(()) };
    let vout = cand["v"].as_u64().unwrap_or(0) as u32;
    let Ok((sig, pk, paid)) = offer(b.params, v["psbt"].as_str().unwrap_or(""), &t, vout, &seller_script) else { return Ok(()) };
    if paid < price - fee {
        return Ok(());
    }
    listing_put(l, &ck, tag, json!({"id": iid_str(b.iid), "number": b.number, "h": b.height, "price": price, "fee": fee, "to": s["pay"],
                                     "seller": seller, "t": cand["t"], "v": vout, "sig": hex::encode(sig), "pk": hex::encode(pk), "pay": paid,
                                     "psbt": v["psbt"]}))
}

#[allow(clippy::too_many_arguments)]
fn sale_row(l: &Logged, c: u16, m: &Moved, tag: &str, row: Value, who: [&str; 2]) -> Result<()> {
    let txid = m.txid.0;
    jput(l, SALE, &KeyBuf::new().u16(c).bytes(m.iid).u32(m.height).bytes(&txid).done(), &row)?;
    for w in who {
        if !w.is_empty() {
            l.put(SALE_BY, &KeyBuf::new().u16(c).var(w.as_bytes()).bytes(m.iid).u32(m.height).bytes(&txid).done(), &[])?;
        }
    }
    l.put(SALE_TAG, &KeyBuf::new().u16(c).var(tag.as_bytes()).bytes(m.iid).u32(m.height).bytes(&txid).done(), &[])
}

fn moved(l: &Logged, c: u16, m: &Moved) -> Result<()> {
    map_moved(l, c, m)?;
    let ck = k(c, m.iid);
    let Some(cand) = l.j(CAND, &ck)? else { return Ok(()) };
    let to = m.to.clone().filter(|_| m.at.is_some()).unwrap_or_default();
    let was = cand["h"].as_str().unwrap_or("").to_string();
    let Some(it) = l.j(ITEM, &ck)? else {
        // Not an item: followed only while it stays at its maker's address.
        if to != cand["s"].as_str().unwrap_or("") {
            return l.del(CAND, &ck);
        }
        let (v, o) = m.at.unwrap_or((0, 0));
        let mut cand = cand;
        for (f, x) in [("h", json!(to)), ("t", json!(hex::encode(m.txid.0))), ("v", json!(v)), ("o", json!(o)), ("at", json!(m.height))] {
            cand[f] = x;
        }
        return jput(l, CAND, &ck, &cand);
    };
    let tag = it["tag"].as_str().unwrap_or("").to_string();
    let game = game_of(l, m.params, c, &it, m.height)?;
    let counted = counts(l, m.params, c, &it, m.height)?;
    let test = it["test"] == true;
    let listing = l.j(LISTING, &ck)?.filter(|x| x["t"] == cand["t"] && x["v"] == cand["v"]);
    let mint = l.j(MINT, &ck)?.filter(|x| x["sold"].is_null() && x["t"] == cand["t"] && x["v"] == cand["v"]);
    let mut minted = false;
    if let (Some(tx), true) = (m.tx, counted) {
        let fee_row = l.j(FEE, &ck)?;
        let mut owed = fee_row.as_ref().and_then(|f| f["owed"].as_u64()).unwrap_or(0);
        let mut sold_for = fee_row.as_ref().and_then(|f| f["sold_for"].as_u64()).unwrap_or(0);
        let mut owed_to = fee_row.as_ref().and_then(|f| f["to"].as_str().map(String::from)).unwrap_or_default();
        // Spent as input 1 with an offer's own signature.
        let by_offer = |x: &Value| {
            tx.inputs.get(1).is_some_and(|i| {
                hex::encode(i.prevout.txid.0) == x["t"].as_str().unwrap_or("")
                    && Some(i.prevout.vout as u64) == x["v"].as_u64()
                    && pushes(&i.script_sig).is_some_and(|p| p.len() == 2 && hex::encode(&p[0]) == x["sig"].as_str().unwrap_or("") && hex::encode(&p[1]) == x["pk"].as_str().unwrap_or(""))
            })
        };
        let open_game = game.as_ref().is_some_and(|g| g["closed"].is_null());
        let sale = listing.as_ref().filter(|x| by_offer(x));
        let mint_sale = mint.as_ref().filter(|x| open_game && by_offer(x));
        let paid_to = |addr: &str, skip_one: bool| -> u64 {
            let s = crate::address::script_for_address(m.params, addr).unwrap_or_default();
            tx.outputs.iter().enumerate().filter(|(j, o)| !(skip_one && *j == 1) && !s.is_empty() && o.script_pubkey == s).map(|(_, o)| o.value).sum()
        };
        if let Some(x) = mint_sale {
            // A mint: a sale from the game's makers, paid in full (no market fee).
            let price = x["price"].as_u64().unwrap_or(0);
            let row = json!({"tag": tag, "buyer": to, "seller": x["to"], "price": price, "fee": 0, "paid": true, "h": m.height,
                             "txid": m.txid.to_hex(), "mint": true, "test": test});
            sale_row(l, c, m, &tag, row, [to.as_str(), x["to"].as_str().unwrap_or("")])?;
            let mut sold = x.clone();
            sold["sold"] = json!(m.txid.to_hex());
            sold["buyer"] = json!(to);
            sold["sh"] = json!(m.height);
            jput(l, MINT, &ck, &sold)?;
            minted = true;
            if !test {
                built(l, c, &tag, m.height)?;
            }
        } else if let Some(x) = sale {
            let (price, fee) = (x["price"].as_u64().unwrap_or(0), x["fee"].as_u64().unwrap_or(0));
            let fee_to = x["to"].as_str().unwrap_or("").to_string();
            let paid = if fee == 0 { 0 } else { paid_to(&fee_to, true) };
            let row = json!({"tag": tag, "buyer": to, "seller": x["seller"], "price": price, "fee": fee, "paid": paid >= fee, "h": m.height,
                             "txid": m.txid.to_hex(), "listing": x["id"], "test": test});
            sale_row(l, c, m, &tag, row, [to.as_str(), x["seller"].as_str().unwrap_or("")])?;
            owed = (owed + fee).saturating_sub(paid);
            sold_for = price;
            owed_to = fee_to;
            if !test {
                built(l, c, &tag, m.height)?;
            }
        } else if owed > 0 && !to.is_empty() && to == was {
            owed = owed.saturating_sub(paid_to(&owed_to, false));
        }
        if owed > 0 {
            fee_put(l, &ck, &tag, json!({"owed": owed, "sold_for": sold_for, "to": owed_to, "h": m.height}))?;
        } else if fee_row.is_some() {
            fee_del(l, &ck)?;
        }
    }
    listing_del(l, &ck)?;
    // Moved any other way: its mint offer is dead.
    if mint.is_some() && !minted {
        l.del(MINT, &ck)?;
    }
    if !was.is_empty() {
        l.del(HELD, &kv(c, &was, m.iid))?;
    }
    if !to.is_empty() {
        l.put(HELD, &kv(c, &to, m.iid), &[])?;
    }
    let (v, o) = m.at.unwrap_or((0, 0));
    let t = if m.at.is_some() { hex::encode(m.txid.0) } else { String::new() };
    jput(l, CAND, &ck, &json!({"s": cand["s"], "h": to, "t": t, "v": v, "o": o, "at": m.height}))
}

// ---------------------------------------------------------------- reads

fn rscan(db: &ChainDb, c: u16, t: &str, pre: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    db.store(c).read(|r| r.scan_prefix(t, pre)).unwrap_or_default()
}

fn tip(db: &ChainDb, c: u16) -> u32 {
    db.tip(c).ok().flatten().map(|t| t.height).unwrap_or(0)
}

/// Since which block `who` has held map `claim` without it moving (None: they don't hold it).
pub fn map_held_since(db: &ChainDb, p: &ChainParams, claim: &str, who: &str) -> Option<u32> {
    let (_, id) = crate::maps::lookup(db, p.chain_no, claim)?;
    let (op, _) = crate::ord::location(db, p, &id)?;
    let coin = db.coin(p, &op).ok()??;
    (crate::address::address_of(&coin.script, p).as_deref() == Some(who)).then_some(coin.height)
}

fn block_of(db: &ChainDb, c: u16, h: u32) -> (String, Option<u32>) {
    match db.hash_at(c, h).ok().flatten() {
        Some(hash) => {
            let time = db.header(c, &hash).ok().flatten().map(|r| r.header.time);
            (hash.to_hex(), time)
        }
        None => (String::new(), None),
    }
}

fn game_view(db: &ChainDb, p: &ChainParams, tag: &str, g: &Value) -> Value {
    let c = p.chain_no;
    let now = tip(db, c);
    let gn = g["g"].as_u64().unwrap_or(0);
    let pre = KeyBuf::new().u16(c).var(tag.as_bytes()).u64(gn).done();
    let rows = rscan(db, c, SERIES, &pre);
    let reals: std::collections::HashSet<u32> =
        rows.iter().filter(|(key, _)| key.last() == Some(&0)).filter_map(|(key, _)| key.get(key.len() - 5..key.len() - 1)).map(|b| u32::from_be_bytes(b.try_into().unwrap())).collect();
    let series: Vec<Value> = rows
        .iter()
        .filter_map(|(key, v)| {
            let n = u32::from_be_bytes(key.get(key.len() - 5..key.len() - 1)?.try_into().ok()?);
            let test = key.last() == Some(&1);
            let row: Value = serde_json::from_slice(v).ok()?;
            Some(json!({"n": n, "test": test, "replaced": test && reals.contains(&n), "id": row["id"], "height": row["h"], "items": row["count"], "file": row["file"]}))
        })
        .collect();
    let s = snap_at(g, now);
    let is_live = live(p, g, now);
    json!({
        "tag": tag, "id": g["id"], "name": s["name"], "owner": g["owner"], "deployer": g["deployer"], "minters": g["minters"],
        "height": g["h"], "live": is_live, "lapsed": !is_live, "lapses_at": if g["built"].is_null() { json!(g["h"].as_u64().unwrap_or(0) + hold(p) as u64) } else { Value::Null },
        "built": g["built"], "closed": g["closed"], "test": reals.is_empty(),
        "fee_bps": s["bps"], "fee_min": s["min"], "pay_to": s["pay"],
        "saves": if g["saves"].is_null() {
            Value::Null
        } else {
            json!({"on": g["saves"]["on"], "from": g["saves"]["from"], "max": s["smax"], "slots": g["saves"]["slots"],
                   "carry": !g["saves"]["carry_from"].is_null(), "carryFrom": g["saves"]["carry_from"]})
        },
        "history": g["hist"], "series": series,
    })
}

/// Every game on this chain.
pub fn games(db: &ChainDb, p: &ChainParams) -> Vec<Value> {
    let c = p.chain_no;
    let pre = KeyBuf::new().u16(c).done();
    rscan(db, c, GAME, &pre)
        .iter()
        .filter_map(|(key, v)| {
            let g: Value = serde_json::from_slice(v).ok()?;
            let tag = g_tag(&key[pre.len()..])?;
            Some(game_view(db, p, &tag, &g))
        })
        .collect()
}

/// A var-encoded tag key's tag.
fn g_tag(rest: &[u8]) -> Option<String> {
    let want = tag_key(0, "");
    let head = want.len() - 2; // the var's own length bytes for an empty tag
    let _ = head;
    // The tag is whatever var() wrote: find it by trying lengths (tags are at most 32 bytes).
    (1..=32usize).find_map(|n| {
        let s = std::str::from_utf8(rest.get(rest.len().checked_sub(n)?..)?).ok()?;
        (tag_ok(s) && KeyBuf::new().u16(0).var(s.as_bytes()).done()[2..] == *rest).then(|| s.to_string())
    })
}

/// One game (None: no game holds that tag).
pub fn game(db: &ChainDb, p: &ChainParams, tag: &str) -> Option<Value> {
    let g = Rd(db, p.chain_no).j(GAME, &tag_key(p.chain_no, tag)).ok()??;
    Some(game_view(db, p, tag, &g))
}

/// One item, as a game reads it (None: not an item of any game).
pub fn item_info(db: &ChainDb, p: &ChainParams, id: &str) -> Option<Value> {
    let c = p.chain_no;
    let r = Rd(db, c);
    let iid = parse_iid(id)?;
    let ck = k(c, &iid);
    let it = r.j(ITEM, &ck).ok()??;
    let cand = r.j(CAND, &ck).ok().flatten().unwrap_or(Value::Null);
    let now = tip(db, c);
    let counted = counts(&r, p, c, &it, now).unwrap_or(false);
    let g = game_of(&r, p, c, &it, now).ok().flatten();
    let kc = kind_of(&r, c, &it).unwrap_or(Value::Null);
    let id = iid_str(&iid);
    let open = r.j(OPEN, &ck).ok().flatten().map(|o| {
        let h = o["h"].as_u64().unwrap_or(0) as u32;
        let (hash, time) = block_of(db, c, h);
        let by = o["by"].as_str().unwrap_or("").to_string();
        let map_ok = o["map"].as_str().and_then(|m| map_held_since(db, p, m, &by)).is_some_and(|since| since <= h);
        let sd = if hash.is_empty() { String::new() } else { seed(&id, o["receipt"].as_str().unwrap_or(""), &hash) };
        let roll = (!sd.is_empty()).then(|| draw(&sd, 0, &table_of(&kc["roll"]))).flatten();
        json!({"receipt": o["receipt"], "by": by, "map": o["map"], "height": h, "hash": hash, "time": time, "mapOk": map_ok, "seed": sd, "roll": roll})
    });
    let opened = open.is_some();
    let roll = open.as_ref().map(|o| o["roll"].clone()).unwrap_or(Value::Null);
    let listing = r
        .j(LISTING, &ck)
        .ok()
        .flatten()
        .filter(|x| x["t"] == cand["t"] && x["v"] == cand["v"] && counted && (!opened || kc["sell_opened"] == true))
        .map(|x| json!({"listingId": x["id"], "price": x["price"], "fee": x["fee"], "to": x["to"], "seller": x["seller"], "height": x["h"], "pay": x["pay"], "psbt": x["psbt"]}));
    let fee = r.j(FEE, &ck).ok().flatten();
    let mint_row = r.j(MINT, &ck).ok().flatten();
    let open_game = g.as_ref().is_some_and(|g| g["closed"].is_null());
    let mint = mint_row
        .as_ref()
        .filter(|x| counted && open_game && x["sold"].is_null() && x["t"] == cand["t"] && x["v"] == cand["v"])
        .map(|x| json!({"price": x["price"], "psbt": x["psbt"], "to": x["to"]}));
    let minted = mint_row.as_ref().is_some_and(|x| !x["sold"].is_null());
    // What a game shows and which buttons it offers: the same rules the index applies to an open or a list.
    let owes = fee.is_some();
    let holder = cand["h"].as_str().unwrap_or("");
    let by_player = !holder.is_empty() && g.as_ref().is_some_and(|g| !maker(g, holder)) && cand["o"] == 0;
    let opens = kc["open"] != false;
    let can_open = counted && by_player && opens && !opened && !owes && listing.is_none();
    let can_list = counted && by_player && !owes && (!opened || kc["sell_opened"] == true);
    let status = if !counted {
        "inactive"
    } else if owes {
        "owes_fee"
    } else if listing.is_some() {
        "for_sale"
    } else if mint.is_some() {
        "mint_offer"
    } else if opened {
        "opened"
    } else {
        "sealed"
    };
    Some(json!({
        "status": status, "canOpen": can_open, "canList": can_list,
        "id": id, "tag": it["tag"], "series": it["s"], "test": it["test"], "counts": counted,
        "kind": it["kind"], "tier": it["tier"], "n": it["n"], "name": it["name"], "info": it["info"],
        "opens": kc["open"] != false, "on": kc["on"], "sellOpened": kc["sell_opened"] == true,
        "holder": cand["h"], "opened": opened, "open": open, "roll": roll, "listing": listing,
        "feeUnpaid": fee.is_some(), "feeOwed": fee.as_ref().map(|f| f["owed"].clone()).unwrap_or(json!(0)),
        "feeTo": fee.as_ref().map(|f| f["to"].clone()).unwrap_or(Value::Null),
        "soldFor": fee.as_ref().map(|f| f["sold_for"].clone()).unwrap_or(json!(0)),
        "mint": mint, "minted": minted,
    }))
}

/// A game's items with a mint offer that counts, each with whether it can still be minted (`spent`: whether a waiting
/// transaction spends a coin already, as the arcade's mempool has it): (item, its offer, free).
fn mint_rows(db: &ChainDb, p: &ChainParams, tag: &str, spent: &dyn Fn(&arcade_chain::OutPoint) -> bool) -> Vec<(Value, Value, bool)> {
    let c = p.chain_no;
    rscan(db, c, MINT, &KeyBuf::new().u16(c).done())
        .into_iter()
        .filter_map(|(key, v)| {
            let row: Value = serde_json::from_slice(&v).ok()?;
            let info = item_info(db, p, &iid_str(&key[2..]))?;
            if info["tag"] != tag || info["counts"] != true {
                return None;
            }
            let op = mint_coin(&row)?;
            let free = row["sold"].is_null() && info["mint"].is_object() && !spent(&op);
            Some((info, row, free))
        })
        .collect()
}

fn mint_coin(row: &Value) -> Option<arcade_chain::OutPoint> {
    let t = <[u8; 32]>::try_from(hex::decode(row["t"].as_str()?).ok()?).ok()?;
    Some(arcade_chain::OutPoint { txid: Hash256(t), vout: row["v"].as_u64()? as u32 })
}

/// A game's mint: {tag, open, test, to, tiers: [{kind, tier, price, left, total}]}.
pub fn mint_state(db: &ChainDb, p: &ChainParams, tag: &str, spent: &dyn Fn(&arcade_chain::OutPoint) -> bool) -> Value {
    let Some(g) = game(db, p, tag) else { return json!({"tag": tag, "open": false, "tiers": []}) };
    let mut tiers: std::collections::BTreeMap<(String, u64), (u64, u64, u64, u64)> = std::collections::BTreeMap::new();
    let mut all_test = true;
    for (info, row, free) in mint_rows(db, p, tag, spent) {
        let key = (info["kind"].as_str().unwrap_or("").to_string(), info["tier"].as_u64().unwrap_or(0));
        let price = row["price"].as_u64().unwrap_or(0);
        let e = tiers.entry(key).or_insert((u64::MAX, u64::MAX, 0, 0));
        e.0 = e.0.min(price);
        if free {
            e.1 = e.1.min(price);
            e.2 += 1;
        }
        e.3 += 1;
        all_test &= info["test"] == true;
    }
    let list: Vec<Value> = tiers
        .into_iter()
        .map(|((kind, tier), (least, least_free, left, total))| json!({"kind": kind, "tier": tier, "price": if left > 0 { least_free } else { least }, "left": left, "total": total}))
        .collect();
    let open = !list.is_empty() && g["live"] == true && g["closed"].is_null();
    json!({"tag": tag, "open": open, "test": all_test, "to": g["owner"], "tiers": list})
}

/// An item of `kind` and `tier` that can be minted now, picked at random (`seed`): {id, n, kind, tier, price, psbt, coin}.
#[allow(clippy::too_many_arguments)]
pub fn mint_pick(db: &ChainDb, p: &ChainParams, tag: &str, kind: &str, tier: u64, seed: u64, spent: &dyn Fn(&arcade_chain::OutPoint) -> bool) -> Option<Value> {
    let free: Vec<(Value, Value)> = mint_rows(db, p, tag, spent).into_iter().filter(|(i, _, f)| *f && i["kind"] == kind && i["tier"] == tier).map(|(i, r, _)| (i, r)).collect();
    if free.is_empty() {
        return None;
    }
    let (info, row) = &free[(seed % free.len() as u64) as usize];
    let op = mint_coin(row)?;
    Some(json!({"id": info["id"], "tag": tag, "n": info["n"], "name": info["name"], "kind": info["kind"], "tier": info["tier"], "price": row["price"],
                "psbt": row["psbt"], "coin": format!("{}:{}", op.txid.to_hex(), op.vout)}))
}

/// The items `address` holds now (of one game, or all).
pub fn items_of(db: &ChainDb, p: &ChainParams, address: &str, tag: Option<&str>) -> Vec<Value> {
    let c = p.chain_no;
    let pre = KeyBuf::new().u16(c).var(address.as_bytes()).done();
    rscan(db, c, HELD, &pre).iter().filter_map(|(key, _)| item_info(db, p, &iid_str(&key[pre.len()..]))).filter(|x| tag.is_none_or(|t| x["tag"] == t)).collect()
}

/// The items `address` opened (wherever they are now).
pub fn opened_by(db: &ChainDb, p: &ChainParams, address: &str, tag: Option<&str>) -> Vec<Value> {
    let c = p.chain_no;
    let pre = KeyBuf::new().u16(c).var(address.as_bytes()).done();
    rscan(db, c, OPENED, &pre).iter().filter_map(|(key, _)| item_info(db, p, &iid_str(&key[pre.len()..]))).filter(|x| tag.is_none_or(|t| x["tag"] == t)).collect()
}

/// One page of a game's live listings: {total, items}. q: kind, tier, opened (false: unopened only), roll, seller,
/// sort ("low" default, "high", "new"), offset, n (1 to 100).
pub fn listings(db: &ChainDb, p: &ChainParams, tag: &str, q: &Value) -> Value {
    let c = p.chain_no;
    let pre = tag_key(c, tag);
    let mut all: Vec<Value> = rscan(db, c, LIST_TAG, &pre)
        .iter()
        .filter(|(key, _)| key.len() == pre.len() + 36)
        .filter_map(|(key, _)| item_info(db, p, &iid_str(&key[pre.len()..])))
        .filter(|x| x["tag"] == tag && x["listing"].is_object())
        .filter(|x| q["kind"].as_str().is_none_or(|k| x["kind"] == k))
        .filter(|x| q["tier"].as_u64().is_none_or(|t| x["tier"] == t))
        .filter(|x| q["opened"].as_bool().is_none_or(|o| x["opened"] == o))
        .filter(|x| q["roll"].as_str().is_none_or(|r| x["roll"] == r))
        .filter(|x| q["seller"].as_str().is_none_or(|s| x["listing"]["seller"] == s))
        .map(|mut x| {
            let l = x["listing"].clone();
            x["price"] = l["price"].clone();
            x["seller"] = l["seller"].clone();
            x["listingId"] = l["listingId"].clone();
            x["fee"] = l["fee"].clone();
            x
        })
        .collect();
    let price = |x: &Value| x["price"].as_u64().unwrap_or(0);
    let when = |x: &Value| x["listing"]["height"].as_u64().unwrap_or(0);
    match q["sort"].as_str().unwrap_or("low") {
        "high" => all.sort_by(|a, b| price(b).cmp(&price(a)).then(when(b).cmp(&when(a)))),
        "new" => all.sort_by(|a, b| when(b).cmp(&when(a)).then(price(a).cmp(&price(b)))),
        _ => all.sort_by(|a, b| price(a).cmp(&price(b)).then(when(b).cmp(&when(a)))),
    }
    let n = q["n"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
    let offset = q["offset"].as_u64().unwrap_or(0) as usize;
    let total = all.len();
    let items: Vec<Value> = all.into_iter().skip(offset).take(n).collect();
    json!({"tag": tag, "total": total, "offset": offset, "n": n, "items": items})
}

/// One page of a game's items that owe a market fee (each as item_info has it), in item order: {tag, total, offset, n, items}.
pub fn unpaid(db: &ChainDb, p: &ChainParams, tag: &str, offset: usize, n: usize) -> Value {
    let c = p.chain_no;
    let pre = tag_key(c, tag);
    let all: Vec<Value> = rscan(db, c, FEE_TAG, &pre)
        .iter()
        .filter(|(key, _)| key.len() == pre.len() + 36)
        .filter_map(|(key, _)| {
            let iid = &key[pre.len()..];
            let row: Value = Rd(db, c).j(FEE, &k(c, iid)).ok()??;
            match row["map"].as_str() {
                Some(map) if row["tag"] == tag => map_info(db, p, tag, map),
                Some(_) => None,
                None => item_info(db, p, &iid_str(iid)),
            }
        })
        .filter(|x| x["tag"] == tag && x["feeUnpaid"] == true)
        .collect();
    let total = all.len();
    let n = n.clamp(1, 100);
    let items: Vec<Value> = all.into_iter().skip(offset).take(n).collect();
    json!({"tag": tag, "total": total, "offset": offset, "n": n, "items": items})
}

/// Past sales and mints of an item, or by or to an address (of one game, or all), newest first.
pub fn sales(db: &ChainDb, p: &ChainParams, tag: Option<&str>, item: Option<&str>, address: Option<&str>, paid: Option<bool>) -> Vec<Value> {
    let c = p.chain_no;
    let mut out: Vec<Value> = Vec::new();
    if item.is_none() && address.is_none() {
        // A whole game's (the caller asks with a tag).
        if let Some(t) = tag {
            let pre = tag_key(c, t);
            for (key, _) in rscan(db, c, SALE_TAG, &pre) {
                let rest = &key[pre.len()..];
                if rest.len() < 36 {
                    continue;
                }
                if let Some(mut row) = Rd(db, c).j(SALE, &[&k(c, &rest[..36])[..], &rest[36..]].concat()).ok().flatten() {
                    row["item"] = json!(iid_str(&rest[..36]));
                    out.push(row);
                }
            }
        }
    } else if let Some(iid) = item.and_then(parse_iid) {
        for (_, v) in rscan(db, c, SALE, &k(c, &iid)) {
            if let Ok(mut row) = serde_json::from_slice::<Value>(&v) {
                row["item"] = json!(iid_str(&iid));
                out.push(row);
            }
        }
    } else if let Some(a) = address {
        let pre = KeyBuf::new().u16(c).var(a.as_bytes()).done();
        for (key, _) in rscan(db, c, SALE_BY, &pre) {
            let rest = &key[pre.len()..];
            let sk = [&k(c, &rest[..36])[..], &rest[36..]].concat();
            if let Some(mut row) = Rd(db, c).j(SALE, &sk).ok().flatten() {
                row["item"] = json!(iid_str(&rest[..36]));
                out.push(row);
            }
        }
    }
    out.retain(|r| tag.is_none_or(|t| r["tag"] == t) && paid.is_none_or(|pd| r["paid"] == pd));
    out.sort_by(|a, b| b["h"].as_u64().cmp(&a["h"].as_u64()));
    out
}

/// A game's maps, each with the save that counts (or one map's): made by the map's holder, held by them still, made
/// since the map last moved to them; the highest rev, then the newest. Newest first: {total, items}.
pub fn saves(db: &ChainDb, p: &ChainParams, tag: &str, map: Option<u64>, offset: usize, n: usize) -> Value {
    let c = p.chain_no;
    let base = KeyBuf::new().u16(c).var(tag.as_bytes()).done();
    let pre = match map {
        Some(m) => KeyBuf::new().u16(c).var(tag.as_bytes()).u64(m).done(),
        None => base.clone(),
    };
    let mut by_map: std::collections::BTreeMap<u64, Vec<(u64, Value)>> = std::collections::BTreeMap::new();
    for (key, v) in rscan(db, c, SAVE, &pre) {
        let rest = &key[base.len()..];
        if rest.len() != 16 {
            continue;
        }
        let (m, number) = (u64::from_be_bytes(rest[..8].try_into().unwrap()), u64::from_be_bytes(rest[8..].try_into().unwrap()));
        if let Ok(row) = serde_json::from_slice::<Value>(&v) {
            by_map.entry(m).or_default().push((number, row));
        }
    }
    let carries = Rd(db, c).j(GAME, &tag_key(c, tag)).ok().flatten().is_some_and(|g| !g["saves"]["carry_from"].is_null());
    let mut found: Vec<Value> = Vec::new();
    for (m, rows) in by_map {
        let claim = format!("{m}.dogemap");
        // Who holds the map now, and since when.
        let Some(holder) = crate::maps::lookup(db, c, &claim).and_then(|(_, id)| crate::ord::inscription(db, p, &id)).and_then(|v| v["owner"].as_str().map(String::from)) else { continue };
        let Some(since) = map_held_since(db, p, &claim, &holder) else { continue };
        let mut best: Option<(u64, u64, &Value)> = None;
        for (number, row) in &rows {
            if row["m"].as_str() != Some(holder.as_str()) || row["h"].as_u64().unwrap_or(0) < since as u64 {
                continue;
            }
            let id = row["i"].as_str().unwrap_or("");
            // Still there (a row a reorg left is not), and still held by its maker.
            let held = crate::ord::inscription(db, p, id).and_then(|v| v["owner"].as_str().map(String::from));
            if held.as_deref() != Some(holder.as_str()) {
                continue;
            }
            let rev = row["r"].as_u64().unwrap_or(0);
            if best.is_none_or(|(r, nn, _)| (rev, *number) > (r, nn)) {
                best = Some((rev, *number, row));
            }
        }
        if let Some((rev, number, row)) = best {
            found.push(json!({"tag": tag, "map": claim, "n": m, "owner": holder, "madeBy": row["m"], "save_id": row["i"], "rev": rev, "height": row["h"], "number": number, "carried": false}));
            continue;
        }
        // Nothing of their own yet: the save the map carried to them, if this game carries saves on.
        if carries {
            let carried = Rd(db, c).j(CARRY, &KeyBuf::new().u16(c).var(tag.as_bytes()).u64(m).done()).ok().flatten();
            if let Some(x) = carried.filter(|x| x["to"].as_str() == Some(holder.as_str()) && x["at"].as_u64() == Some(since as u64) && x["save"].is_object()) {
                let r = &x["save"];
                found.push(json!({"tag": tag, "map": claim, "n": m, "owner": holder, "madeBy": r["m"], "save_id": r["i"], "rev": r["r"], "height": r["h"], "number": r["number"], "carried": true}));
            }
        }
    }
    found.sort_by(|a, b| b["number"].as_u64().cmp(&a["number"].as_u64()));
    let total = found.len();
    let items: Vec<Value> = found.into_iter().skip(offset).take(n.clamp(1, 500)).collect();
    json!({"tag": tag, "total": total, "offset": offset, "complete": filled(db, p), "items": items})
}

/// A Dogemap as game `tag` sees it: its claim id, holder, the world that counts on it, its listing with its world (if
/// it is for sale) and any market fee it owes: {map, n, id, holder, world, listing, canList, feeUnpaid, feeOwed, feeTo,
/// soldFor}. None: not a claimed Dogemap.
pub fn map_info(db: &ChainDb, p: &ChainParams, tag: &str, map: &str) -> Option<Value> {
    let c = p.chain_no;
    let n = map_n(map)?;
    let claim = format!("{n}.dogemap");
    let (_, id) = crate::maps::lookup(db, c, &claim)?;
    let iid = parse_iid(&id)?;
    let holder = crate::ord::inscription(db, p, &id).and_then(|v| v["owner"].as_str().map(String::from));
    let world = saves(db, p, tag, Some(n), 0, 1)["items"].get(0).cloned().unwrap_or(Value::Null);
    let r = Rd(db, c);
    let g = r.j(GAME, &tag_key(c, tag)).ok().flatten().unwrap_or(Value::Null);
    let at = crate::ord::location(db, p, &id);
    let listing = r
        .j(MLIST, &KeyBuf::new().u16(c).var(tag.as_bytes()).u64(n).done())
        .ok()
        .flatten()
        .filter(|x| at.as_ref().is_some_and(|(op, off)| *off == 0 && hex::encode(op.txid.0) == x["t"].as_str().unwrap_or("") && Some(op.vout as u64) == x["v"].as_u64()))
        .map(|x| json!({"listingId": x["id"], "price": x["price"], "fee": x["fee"], "to": x["to"], "seller": x["seller"], "height": x["h"], "pay": x["pay"],
                        "psbt": x["psbt"], "save_id": x["save"]["i"], "rev": x["save"]["r"], "builtBy": x["save"]["m"], "saveHeight": x["save"]["h"]}));
    let fee = r.j(FEE, &k(c, &iid)).ok().flatten();
    let carries = g["saves"]["on"] == "dogemap" && !g["saves"]["carry_from"].is_null();
    let can_list = carries && fee.is_none() && holder.is_some() && world.is_object() && world["owner"] == holder.clone().map(Value::from).unwrap_or(Value::Null) && world["carried"] == false;
    Some(json!({
        "tag": tag, "map": claim, "n": n, "id": id, "holder": holder, "world": world, "listing": listing, "canList": can_list,
        "feeUnpaid": fee.is_some(), "feeOwed": fee.as_ref().map(|f| f["owed"].clone()).unwrap_or(json!(0)),
        "feeTo": fee.as_ref().map(|f| f["to"].clone()).unwrap_or(Value::Null), "soldFor": fee.as_ref().map(|f| f["sold_for"].clone()).unwrap_or(json!(0)),
    }))
}

/// One page of a game's Dogemaps listed with their worlds: {tag, total, offset, n, items: [map_info]}. q: seller, sort
/// ("low" default, "high", "new"), offset, n (1 to 100).
pub fn map_listings(db: &ChainDb, p: &ChainParams, tag: &str, q: &Value) -> Value {
    let c = p.chain_no;
    let pre = KeyBuf::new().u16(c).var(tag.as_bytes()).done();
    let mut all: Vec<Value> = rscan(db, c, MLIST, &pre)
        .iter()
        .filter_map(|(key, _)| (key.len() == pre.len() + 8).then(|| u64::from_be_bytes(key[pre.len()..].try_into().unwrap())))
        .filter_map(|n| map_info(db, p, tag, &format!("{n}.dogemap")))
        .filter(|x| x["listing"].is_object())
        .filter(|x| q["seller"].as_str().is_none_or(|s| x["listing"]["seller"] == s))
        .collect();
    let price = |x: &Value| x["listing"]["price"].as_u64().unwrap_or(0);
    let when = |x: &Value| x["listing"]["height"].as_u64().unwrap_or(0);
    match q["sort"].as_str().unwrap_or("low") {
        "high" => all.sort_by(|a, b| price(b).cmp(&price(a)).then(when(b).cmp(&when(a)))),
        "new" => all.sort_by(|a, b| when(b).cmp(&when(a)).then(price(a).cmp(&price(b)))),
        _ => all.sort_by(|a, b| price(a).cmp(&price(b)).then(when(b).cmp(&when(a)))),
    }
    let n = q["n"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
    let offset = q["offset"].as_u64().unwrap_or(0) as usize;
    let total = all.len();
    let items: Vec<Value> = all.into_iter().skip(offset).take(n).collect();
    json!({"tag": tag, "total": total, "offset": offset, "n": n, "items": items})
}

/// A game's saves on players' slots (`address`, `slot` to narrow it) or on its items (`item`): each slot's or item's
/// save that counts, newest first: {tag, on, total, offset, complete, items}.
///
/// - A player's slot: the highest rev (then the newest) of the saves they made in it and still hold.
/// - An item: the highest rev (then the newest) of its holder's own saves since it came to them, still held by them;
///   if they have none and the game carries saves on, the best save any holder made on it from `carry_from` on.
pub fn slot_saves(db: &ChainDb, p: &ChainParams, tag: &str, q: &Value, offset: usize, n: usize) -> Value {
    let c = p.chain_no;
    let g = Rd(db, c).j(GAME, &tag_key(c, tag)).ok().flatten().unwrap_or(Value::Null);
    let on = g["saves"]["on"].as_str().unwrap_or("").to_string();
    let base = KeyBuf::new().u16(c).var(tag.as_bytes()).done();
    let held_by = |id: &str| crate::ord::inscription(db, p, id).and_then(|v| v["owner"].as_str().map(String::from));
    let rank = |r: &Value, number: u64| (r["r"].as_u64().unwrap_or(0), number);
    let mut found: Vec<Value> = Vec::new();
    if on == "player" {
        let mut pre = KeyBuf::new().u16(c).var(tag.as_bytes()).var(b"p");
        if let Some(a) = q["address"].as_str() {
            pre = pre.var(a.as_bytes());
        }
        let pre = pre.done();
        // (player, slot) -> best (rank, row)
        let mut best: std::collections::BTreeMap<(String, u64), ((u64, u64), Value)> = std::collections::BTreeMap::new();
        let head = KeyBuf::new().u16(c).var(tag.as_bytes()).var(b"p").done().len();
        for (key, v) in rscan(db, c, SLOT, &pre) {
            let Ok(row) = serde_json::from_slice::<Value>(&v) else { continue };
            let Some(maker) = row["m"].as_str().map(String::from) else { continue };
            if key.len() < head + 16 {
                continue;
            }
            let slot = u64::from_be_bytes(key[key.len() - 16..key.len() - 8].try_into().unwrap());
            let number = u64::from_be_bytes(key[key.len() - 8..].try_into().unwrap());
            if q["slot"].as_u64().is_some_and(|s| s != slot) || held_by(row["i"].as_str().unwrap_or("")).as_deref() != Some(maker.as_str()) {
                continue;
            }
            let r = rank(&row, number);
            let e = best.entry((maker, slot)).or_insert((r, row.clone()));
            if r > e.0 {
                *e = (r, row);
            }
        }
        for ((maker, slot), ((rev, number), row)) in best {
            found.push(json!({"tag": tag, "address": maker, "slot": slot, "save_id": row["i"], "rev": rev, "height": row["h"], "number": number}));
        }
    } else if on == "item" {
        let mut pre = KeyBuf::new().u16(c).var(tag.as_bytes()).var(b"i");
        if let Some(iid) = q["item"].as_str().and_then(parse_iid) {
            pre = pre.bytes(&iid);
        }
        let pre = pre.done();
        let head = KeyBuf::new().u16(c).var(tag.as_bytes()).var(b"i").done().len();
        let mut rows: std::collections::BTreeMap<Vec<u8>, Vec<(u64, Value)>> = std::collections::BTreeMap::new();
        for (key, v) in rscan(db, c, SLOT, &pre) {
            if key.len() != head + 36 + 8 {
                continue;
            }
            let Ok(row) = serde_json::from_slice::<Value>(&v) else { continue };
            rows.entry(key[head..head + 36].to_vec()).or_default().push((u64::from_be_bytes(key[head + 36..].try_into().unwrap()), row));
        }
        let carry_from = g["saves"]["carry_from"].as_u64();
        for (iid, list) in rows {
            let Some(cand) = Rd(db, c).j(CAND, &k(c, &iid)).ok().flatten() else { continue };
            let holder = cand["h"].as_str().unwrap_or("").to_string();
            let since = cand["at"].as_u64().unwrap_or(0);
            let own = list
                .iter()
                .filter(|(_, r)| r["m"].as_str() == Some(holder.as_str()) && r["h"].as_u64().unwrap_or(0) >= since && held_by(r["i"].as_str().unwrap_or("")).as_deref() == Some(holder.as_str()))
                .max_by_key(|(nn, r)| rank(r, *nn));
            let carried = carry_from.and_then(|f| list.iter().filter(|(_, r)| r["h"].as_u64().unwrap_or(0) >= f).max_by_key(|(nn, r)| rank(r, *nn)));
            let (pick, was_carried) = match (own, carried) {
                (Some(x), _) => (x, false),
                (None, Some(x)) => (x, true),
                (None, None) => continue,
            };
            let (number, row) = pick;
            found.push(json!({"tag": tag, "item": iid_str(&iid), "owner": holder, "madeBy": row["m"], "save_id": row["i"], "rev": row["r"], "height": row["h"],
                              "number": number, "carried": was_carried}));
        }
    }
    let _ = base;
    found.sort_by(|a, b| b["number"].as_u64().cmp(&a["number"].as_u64()));
    let total = found.len();
    let items: Vec<Value> = found.into_iter().skip(offset).take(n.clamp(1, 500)).collect();
    json!({"tag": tag, "on": on, "total": total, "offset": offset, "complete": filled(db, p), "items": items})
}

// ---------------------------------------------------------------- what came before this index

/// Whether this arcade has all there is of HDPlay here: the background [`fill`] is done and found no operation of a game from
/// before this index ran. With one, openings, listings, offers, sales and fees of that time are missing here.
///
/// Past the chain's first HDPlay block that takes having read that block itself ([`started`]): an arcade that went over it
/// on an older version finds nothing in the fill that says what moved meanwhile. The same from the first block listings
/// files count from, and the first names are held from. One that read them all is whole even when its fill ended in part: v0.1.250 looked through what such
/// an index already had, and said so of the operations it found there.
pub fn filled(db: &ChainDb, p: &ChainParams) -> bool {
    let c = p.chain_no;
    let past = || {
        let to = db.indexed_to(c, "ord.v1").ok().flatten();
        from(p).is_some_and(|f| to.is_some_and(|t| t >= f))
    };
    match db.store(c).read(|r| r.get(STATE, &state_key(c, b"fill"))).ok().flatten().as_deref() {
        Some(b"done") => started(db, p) || !past(),
        Some(b"part") => started(db, p),
        _ => false,
    }
}

/// Whether HDPlay ran here when the chain's first HDPlay block was read ([`mark_start`]). Only then is its journal here
/// the same as every other such arcade's: it is sealed, offered and earned with only then.
///
/// Once the index has read the block listings files count from ([`files_from`]), it must have read that one with this
/// version too: an arcade that went over it on an older one kept no file from there on, and wrote other rows for a
/// deploy or series naming one. The same for the block names are held from ([`names_from`]): an older version took deploys
/// and names the others didn't. Building the ord index again makes it whole.
pub fn started(db: &ChainDb, p: &ChainParams) -> bool {
    let c = p.chain_no;
    // (How far it has read first: the mark is written with the block, so it is there for any height seen here.)
    let to = db.indexed_to(c, "ord.v1").ok().flatten();
    let mark = |what: &[u8]| db.store(c).read(|r| r.get(STATE, &state_key(c, what))).ok().flatten();
    let has = |what: &[u8], h: Option<u32>| h.is_some_and(|h| mark(what).as_deref() == Some(&h.to_be_bytes()[..]));
    let past = |h: Option<u32>| first_read(p, h).is_some_and(|f| to.is_some_and(|t| t >= f));
    has(b"start", from(p)) && later_starts(p).into_iter().all(|(what, h)| !past(h) || has(what, h))
}

/// The blocks after the first from which more counts, each with its mark's name.
fn later_starts(p: &ChainParams) -> [(&'static [u8], Option<u32>); 2] {
    [(b"files", files_from(p)), (b"names", names_from(p))]
}

/// The first block the ord index reads at or after `h`.
fn first_read(p: &ChainParams, h: Option<u32>) -> Option<u32> {
    h.map(|h| h.max(crate::ord::ord_start(p).unwrap_or(0)))
}

/// The block at `height` is read with HDPlay running: the chain's first HDPlay block is marked, in its own journal. The
/// first blocks listings files count and names are held from are marked too, outside the journal and the undo log: older versions wrote no
/// such mark, and every arcade's records stay the same whatever it says. (Undone, that block is marked again when it is
/// read again; until then the index is below it and the mark isn't asked for.)
pub(crate) fn mark_start(l: &Logged, p: &ChainParams, height: u32) -> Result<()> {
    if first_read(p, from(p)) == Some(height) {
        l.put(STATE, &state_key(p.chain_no, b"start"), &from(p).unwrap_or(0).to_be_bytes())?;
    }
    for (what, h) in later_starts(p) {
        if first_read(p, h) == Some(height) {
            l.put_unlogged(STATE, &state_key(p.chain_no, what), &h.unwrap_or(0).to_be_bytes())?;
        }
    }
    Ok(())
}

/// Adds up to `most` inscriptions' worth of what came before this index ran (from the chain's first HDPlay block):
/// candidate items still at their maker's address, and the ops that don't hang on moves (deploys, series, owner ops,
/// saves), in number order. Not undo-logged: these blocks are long settled. Says whether it is done; [`filled`] says
/// whether that is everything. An index that read HDPlay from its first block on ([`started`]) has all of it already:
/// done, with nothing read again (its rows are its journal's, and none may be put beside it).
pub fn fill(db: &ChainDb, p: &ChainParams, most: usize) -> Result<bool> {
    let c = p.chain_no;
    let Some(start) = from(p) else { return Ok(true) };
    let store = db.wstore(c)?;
    let fk = state_key(c, b"fill");
    let at = store.read(|r| r.get(STATE, &fk))?;
    if matches!(at.as_deref(), Some(b"done" | b"part")) {
        return Ok(true);
    }
    if started(db, p) {
        store.write(|w| w.put(STATE, &fk, b"done"))?;
        return Ok(true);
    }
    // The place: (next number, end number, whether an operation was found). The end: the numbers there were when the
    // fill began.
    let (mut next, end, mut ops) = match at.as_deref() {
        Some(v) if v.len() == 17 => (u64::from_be_bytes(v[..8].try_into().unwrap()), u64::from_be_bytes(v[8..16].try_into().unwrap()), v[16] == 1),
        _ => {
            let end = crate::ord::count(db, c);
            (first_number_at(db, c, start, end), end, false)
        }
    };
    let mut olds: Vec<Old> = Vec::new();
    let stop = (next + most.max(1) as u64).min(end);
    // (A batch ends at `most` inscriptions or at FILL_BYTES of bodies, whichever comes first.)
    let mut bytes = 0usize;
    while next < stop && bytes < FILL_BYTES {
        if let Some(o) = old_of_number(db, p, start, next) {
            if let Old::Op { body, .. } = &o {
                bytes += body.len();
            }
            olds.push(o);
        }
        next += 1;
    }
    let done = next >= end;
    // (Only an op that counts can be missing here: one signed by its signer's key.)
    ops |= olds.iter().any(|o| {
        matches!(o, Old::Op { body, signer: Some(s), .. } if is_op(body) && signed(body, s).is_some())
    });
    store.write(|w| {
        let l = Logged::new(w);
        for o in &olds {
            match o {
                Old::Cand(key, v) => {
                    if l.get(CAND, key)?.is_none() {
                        jput(&l, CAND, key, v)?;
                    }
                }
                Old::Op { number, height, iid, ct, body, txid, landed, signer } => {
                    let b = Born { params: p, iid, number: *number, height: *height, ctype: ct, body, pieces: 1, txid, landed: landed.clone(), at: None,
                                   reinscription: false, signer: signer.clone() };
                    op_born(&l, c, &b, true)?;
                }
            }
        }
        if done {
            w.put(STATE, &fk, if ops { b"part" } else { b"done" })
        } else {
            w.put(STATE, &fk, &[&next.to_be_bytes()[..], &end.to_be_bytes(), &[ops as u8]].concat())
        }
    })?;
    Ok(done)
}

/// What the fill finds of one inscription from before this index ran.
enum Old {
    /// A candidate item: where it is now.
    Cand(Vec<u8>, Value),
    /// An HDPlay op.
    Op { number: u64, height: u32, iid: [u8; 36], ct: String, body: Vec<u8>, txid: Hash256, landed: Option<String>, signer: Option<String> },
}

fn old_of_number(db: &ChainDb, p: &ChainParams, start: u32, n: u64) -> Option<Old> {
    let c = p.chain_no;
    let (id, row) = row_of(db, c, n)?;
    let h = row["h"].as_u64()? as u32;
    if h < start {
        return None;
    }
    let iid = parse_iid(&id)?;
    let ct = row["ct"].as_str().unwrap_or("").to_string();
    let size = row["size"].as_u64().unwrap_or(u64::MAX);
    // (Bodies over BODY_MOST only from listings files' height: before it, as in the releases before them.)
    let most = if files_from(p).is_some_and(|f| h >= f) { FILE_MOST } else { BODY_MOST };
    let json_op = is_json(&ct) && size <= most as u64 && (row["proto"] == P || (row["proto"].is_null() && size > 65_536));
    if is_text(&ct) && !json_op {
        return None;
    }
    let txid = Hash256::from_hex(row["txs"].as_array()?.last()?.as_str()?).ok()?;
    let (raw, _) = db.tx_raw(p, &txid).ok()??;
    let tx = Tx::parse_with(&raw, &p.format).ok()?;
    let signer = tx.inputs.first().and_then(|i| signer_of(p, &i.script_sig));
    let landed = tx.outputs.iter().find(|o| o.value > 0).and_then(|o| crate::address::address_of(&o.script_pubkey, p));
    if json_op {
        let (_, body) = crate::ord::content(db, p, &id).ok()?;
        return Some(Old::Op { number: n, height: h, iid, ct, body, txid, landed, signer });
    }
    let s = signer.filter(|s| landed.as_deref() == Some(s))?;
    let (op, off) = crate::ord::location(db, p, &id)?;
    let coin = db.coin(p, &op).ok()??;
    let holder = crate::address::address_of(&coin.script, p)?;
    (holder == s).then(|| Old::Cand(k(c, &iid), json!({"s": s, "h": holder, "t": hex::encode(op.txid.0), "v": op.vout, "o": off, "at": coin.height})))
}

/// The inscription row of number `n`.
fn row_of(db: &ChainDb, c: u16, n: u64) -> Option<(String, Value)> {
    let iid = db.store(c).read(|r| r.get(crate::ord::NUM, &KeyBuf::new().u16(c).u64(n).done())).ok().flatten()?;
    let row: Value = db.store(c).read(|r| r.get(crate::ord::INSC, &k(c, &iid))).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok())?;
    Some((iid_str(&iid), row))
}

/// The first inscription number at or after block `h` (numbers grow with blocks).
fn first_number_at(db: &ChainDb, c: u16, h: u32, end: u64) -> u64 {
    let (mut lo, mut hi) = (0u64, end);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mh = row_of(db, c, mid).and_then(|(_, r)| r["h"].as_u64());
        match mh {
            Some(x) if x < h as u64 => lo = mid + 1,
            // (A number whose row isn't kept here: look later.)
            None => lo = mid + 1,
            _ => hi = mid,
        }
    }
    lo
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fees_tags_and_doge() {
        let s = json!({"bps": 100, "min": LEAST_FEE});
        assert_eq!(least_fee(&s, 2_500_000_000), 25_000_000);
        assert_eq!(least_fee(&s, 10_000_000), LEAST_FEE);
        assert_eq!(least_fee(&s, 150_000_001), 1_500_001);
        assert_eq!(least_fee(&json!({"bps": 0, "min": LEAST_FEE}), 5_000_000_000), 0, "no fee");
        assert_eq!(doge(&json!("0.01")), Some(1_000_000));
        assert_eq!(doge(&json!("12.5")), Some(1_250_000_000));
        assert_eq!(doge(&json!(3)), Some(300_000_000));
        assert_eq!(doge(&json!("1.123456789")), None);
        assert_eq!(doge(&json!("x")), None);
        assert!(tag_ok("demogame") && tag_ok("demo-game2") && tag_ok("a"));
        assert!(!tag_ok("-x") && !tag_ok("DemoGame") && !tag_ok("") && !tag_ok(&"a".repeat(33)) && !tag_ok("demo game"));
        assert_eq!(map_n("6505258.dogemap"), Some(6_505_258));
        assert_eq!(map_n("065.dogemap"), None);
    }

    /// The same draw as the first DemoGame index's character roll, and the game's CrateTables (these were drawn by
    /// the game's own code, Sha256.js).
    #[test]
    fn the_roll_is_the_games() {
        let table: Vec<(String, u64)> = [("billy", 25), ("dead", 25), ("briggimus", 18), ("punk", 18), ("minidoge", 10), ("heimdall", 4)].iter().map(|(n, w)| (n.to_string(), *w)).collect();
        let h = |n: u64| format!("{n:064x}");
        let game = [(0u64, "billy"), (1, "dead"), (2, "punk"), (3, "billy"), (7, "briggimus"), (42, "punk"), (99, "punk"), (1234, "punk")];
        for (i, want) in game {
            let s = seed(&format!("{}i0", h(i)), &format!("{}i0", h(i + 1000)), &h(i * 7 + 3));
            assert_eq!(draw(&s, 0, &table).as_deref(), Some(want), "draw {i}");
        }
        let mut seen = std::collections::HashSet::new();
        for i in 0..400 {
            seen.insert(draw(&seed(&format!("{}i0", h(i)), &format!("{}i0", h(i + 1000)), &h(i * 7)), 0, &table).unwrap());
        }
        assert_eq!(seen.len(), 6, "every name comes up");
        assert_eq!(draw("ab", 0, &[]), None);
    }

    /// How a listings file was read before [`Within`]: the fields HDPlay reads, each built whole.
    fn built_whole(json: &str) -> std::result::Result<Option<serde_json::Map<String, Value>>, String> {
        struct Old(Option<serde_json::Map<String, Value>>);
        impl<'de> serde::Deserialize<'de> for Old {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
                struct V;
                impl<'de> serde::de::Visitor<'de> for V {
                    type Value = Old;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str("an object")
                    }
                    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> std::result::Result<Old, A::Error> {
                        let mut e = serde_json::Map::new();
                        while let Some(k) = m.next_key::<String>()? {
                            if FILE_FIELDS.contains(&k.as_str()) || matches!(k.as_str(), "p" | "op" | "tag") {
                                e.insert(k, m.next_value::<Value>()?);
                            } else {
                                m.next_value::<serde::de::IgnoredAny>()?;
                            }
                        }
                        Ok(Old(Some(e)))
                    }
                }
                d.deserialize_map(V)
            }
        }
        serde_json::from_str::<Old>(json).map(|o| o.0).map_err(|e| e.to_string())
    }

    /// Values of every kind and many sizes, as JSON text.
    fn shapes() -> Vec<String> {
        let mut v: Vec<String> = [
            "null", "true", "false", "0", "1", "-1", "7", "1000", "1001", "18446744073709551615", "18446744073709551616", "-9223372036854775809", "1.0", "1.5", "1e8", "-0", "-0.0",
            "1e999", "-1e999", "1e-999", "01", "1.", "NaN", "tru", "", "\"\"", "\"crate\"", "\"items\"", "\"hdplay\"", "\"\\u0068dplay\"", "\"\\ud800\"", "\"\\ud83d\\ude00\"", "\"a\nb\"",
            "[]", "{}", "[1,]", "{\"a\":1,}", "[1 2]", "{\"a\" 1}", "{1:2}", "[", "{", "[1e999]", "{\"a\":[1e999]}", "[\"\\udc00\"]", "{\"\\ud800\":1}", "[1.50,1E2,100000000000000000000000]",
            "{\"a\":1,\"a\":2}", "{\"b\":1,\"a\":2,\"b\":null}", " [ 1 , { \"x\" : [ ] } ] ",
        ].iter().map(|s| s.to_string()).collect();
        // serde_json's raw value name, first and not, whole and broken, one inside another.
        for x in ["\"5\"", "5", "\"[1,2]\"", "\"[1,\"", "\"\"", "\"1 2\"", "null", "\"\\\"crate\\\"\"", "\"1\",\"b\":2", "\"[1e999]\""] {
            v.push(format!("{{\"{RAW_VALUE}\":{x}}}"));
            v.push(format!("{{\"a\":0,\"{RAW_VALUE}\":{x}}}"));
            v.push(format!("[{{\"{RAW_VALUE}\":{x}}}]"));
            v.push(json!({ RAW_VALUE: format!("{{\"{RAW_VALUE}\":{x}}}") }).to_string());
        }
        // A depth serde_json refuses, and just under it.
        for d in [5, 60, 100, 120, 124, 125, 126, 127, 128, 129, 5000] {
            v.push(format!("{}{}", "[".repeat(d), "]".repeat(d)));
            v.push(format!("{}1{}", "{\"a\":".repeat(d), "}".repeat(d)));
        }
        // Around every limit: strings (plain and escaped), lists, members, names, a name written many times.
        for n in [1usize, 31, 32, 33, 63, 64, 65, 126, 127, 128, 169, 170, 171, 254, 255, 256, 257, 505, 508, 509, 510, 511, 512, 513, 600, 4095, 4096, 4097, 20_000] {
            v.push(json!("x".repeat(n)).to_string());
            v.push(json!("\u{1}".repeat(n)).to_string());
            v.push(json!("\u{e9}".repeat(n)).to_string());
            v.push(json!("\"".repeat(n)).to_string());
            v.push(json!(["x".repeat(n)]).to_string());
            v.push(json!({"a": "x".repeat(n)}).to_string());
            v.push(json!({"x".repeat(n): 1}).to_string());
            v.push(json!({"\n".repeat(n): {}}).to_string());
            v.push(json!(vec![0; n]).to_string());
            v.push(json!(vec![Value::Null; n]).to_string());
            v.push(json!(vec![json!({}); n]).to_string());
            v.push(json!(vec![json!([]); n]).to_string());
            v.push(json!(vec![123_456_789; n / 8 + 1]).to_string());
            v.push(json!((0..n / 6 + 1).map(|i| (format!("{i:02}"), json!(1))).collect::<serde_json::Map<_, _>>()).to_string());
            v.push(format!("{{{}}}", vec!["\"a\":1"; n].join(",")));
            v.push(format!("{{\"a\":{},\"a\":1}}", json!("x".repeat(n))));
            v.push(format!("{{\"a\":1,\"a\":{}}}", json!(vec![1; n])));
            v.push(format!("{{\"a\":{},\"b\":{{\"a\":{},\"a\":[]}}}}", json!("x".repeat(n / 2)), json!(vec![1; n])));
        }
        // Values inside values, all in all around the limit: what is left for one is what those before it leave.
        for n in 60usize..=100 {
            v.push(format!("{}\"{}\"{}", "{\"a\":".repeat(n), "x".repeat(512 - 5 * n), "}".repeat(n)));
            v.push(format!("{}\"{}\"{}", "[1,".repeat(n), "x".repeat(512 - 4 * n), "]".repeat(n)));
        }
        for n in 150usize..=180 {
            let x = "x".repeat(n);
            v.push(json!([x, [x, [x]]]).to_string());
            v.push(json!({"a": x, "b": {"a": x, "b": {"a": x}}}).to_string());
            v.push(json!([{"a": [x, {"b": x}]}, x]).to_string());
            // Too big for what is left at first, then written again smaller (and the other way round).
            v.push(format!("{{\"a\":\"{x}\",\"b\":[\"{x}\",\"{x}\",\"{x}\"],\"b\":[\"{x}\"]}}"));
            v.push(format!("{{\"a\":[\"{x}\",\"{x}\"],\"b\":[\"{x}\",\"{x}\"],\"a\":0}}"));
            v.push(format!("{{\"b\":[\"{x}\"],\"a\":\"{x}\",\"b\":[\"{x}\",\"{x}\",\"{x}\"]}}"));
        }
        // An object of many names, each with a list of small objects, and the next such object in its last.
        let small = format!("[{}]", vec!["{\"\":0}"; 73].join(","));
        for deep in [1, 2, 5, 20] {
            let mut x = "0".to_string();
            for _ in 0..deep {
                x = format!("{{{},\"~\":{x}}}", ('#'..='}').filter(|c| *c != '\\').take(84).map(|c| format!("\"{c}\":{small}")).collect::<Vec<_>>().join(","));
            }
            v.push(x);
        }
        v.push(small);
        // And made up at random, from the same seed each time.
        let mut s = 7u64;
        fn next(s: &mut u64) -> u64 {
            *s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            *s >> 33
        }
        fn make(s: &mut u64, deep: u32) -> String {
            match next(s) % if deep == 0 { 6 } else { 10 } {
                0 => "null".into(),
                1 => next(s).to_string(),
                2 => format!("{}.{}e{}", next(s) % 100, next(s) % 1000, next(s) % 20),
                3 => format!("-{}", next(s) % 1000),
                4 => json!("\u{7}y".repeat(next(s) as usize % 12)).to_string(),
                5 => json!("z".repeat(next(s) as usize % 90)).to_string(),
                6 | 7 => format!("[{}]", (0..next(s) % 9).map(|_| make(s, deep - 1)).collect::<Vec<_>>().join(",")),
                _ => format!("{{{}}}", (0..next(s) % 9).map(|_| format!("\"{}\":{}", "k".repeat(next(s) as usize % 5), make(s, deep - 1))).collect::<Vec<_>>().join(",")),
            }
        }
        v.extend((0..3000).map(|_| make(&mut s, 4)));
        v
    }

    /// Every field of an entry, and a file's `p`, `op`, `tag` and `n`, read with little memory ([`Within`]) comes to what
    /// building it whole came to: the same bodies refused, the same entries left out, the same bytes kept.
    #[test]
    fn a_file_is_read_as_if_built_whole() {
        let id = format!("{:064x}i0", 7);
        let base = [("id", json!(id).to_string()), ("kind", "\"crate\"".into()), ("price", "5".into()), ("psbt", "\"cHNidP8B\"".into())];
        let entry = |more: &str| format!("{{{},{more}}}", base.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect::<Vec<_>>().join(","));
        let kept = |m: Option<serde_json::Map<String, Value>>| m.and_then(kept_entry).map(|(i, e)| (i, e.to_string()));
        let shapes = shapes();
        let (mut refused, mut out, mut stay) = (0, 0, 0);
        for x in &shapes {
            for f in FILE_FIELDS {
                // Its last value, one written again after it, and alone in its entry.
                for text in [entry(&format!("\"{f}\":{x}")), entry(&format!("\"{f}\":{x},\"{f}\":2")), entry(&format!("\"{f}\":{x},\"{f}\":null")), format!("{{\"{f}\":{x}}}")] {
                    let old = built_whole(&text);
                    let new = serde_json::from_str::<Slot>(&text).map_err(|e| e.to_string());
                    assert_eq!(old.is_err(), new.is_err(), "{text}");
                    let (Ok(old), Ok(new)) = (old, new) else {
                        refused += 1;
                        continue;
                    };
                    let (old, new) = (kept(old), kept(new.0));
                    assert_eq!(old, new, "{text}");
                    *(if new.is_some() { &mut stay } else { &mut out }) += 1;
                }
            }
            // The members before the entries.
            for f in ["p", "op", "tag", "n"] {
                for text in [format!("{{\"{f}\":{x}}}"), format!("{{\"{f}\":{x},\"{f}\":\"items\"}}"), format!("{{\"{f}\":7,\"{f}\":{x}}}")] {
                    let old = built_whole(&text).map(Option::unwrap_or_default);
                    if f == "n" {
                        let new = serde_json::from_str::<FileBody>(&text);
                        assert_eq!(old.is_err(), new.is_err(), "{text}");
                        if let (Ok(old), Ok(new)) = (old, new) {
                            assert_eq!(old["n"].as_u64(), new.n, "{text}");
                        }
                        continue;
                    }
                    let new = serde_json::from_str::<Head>(&text);
                    assert_eq!(old.is_err(), new.is_err(), "{text}");
                    if let (Ok(old), Ok(new)) = (old, new) {
                        let (o, n) = (old[f].as_str(), match f {
                            "p" => new.p.as_deref(),
                            "op" => new.op.as_deref(),
                            _ => new.tag.as_deref(),
                        });
                        assert_eq!((o == Some(P), o == Some("items"), o.filter(|t| tag_ok(t))), (n == Some(P), n == Some("items"), n.filter(|t| tag_ok(t))), "{text}");
                    }
                }
            }
        }
        assert!(refused > 100 && out > 1000 && stay > 1000, "{refused} {out} {stay}");
    }

    /// A file's row as it was made from all its entries at once, each built whole: (the row, its entries).
    fn row_built_whole(body: &str) -> std::result::Result<Option<(String, usize)>, String> {
        let v: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
        let Some(list) = v["items"].as_array().filter(|a| a.len() <= MOST_ITEMS) else { return Ok(None) };
        let mut seen = std::collections::HashSet::new();
        let mut keep = Vec::new();
        for e in list {
            let fields = e.as_object().map(|m| m.iter().filter(|(k, _)| FILE_FIELDS.contains(&k.as_str())).map(|(k, x)| (k.clone(), x.clone())).collect());
            let Some((iid, e)) = fields.and_then(kept_entry) else { continue };
            if seen.insert(iid) {
                keep.push(e);
            }
        }
        Ok(Some((json!({"items": keep}).to_string(), keep.len())))
    }

    /// A file's row, made as its entries are read, is the one made from all of them at once, byte for byte; and its
    /// entries read one at a time from that row are those of the row read whole, or neither can be read.
    #[test]
    fn a_files_row_is_the_same_made_and_read_an_entry_at_a_time() {
        let id = |n: usize| format!("{n:064x}i0");
        let same = |body: &str| -> Option<(String, usize)> {
            let (old, new) = (row_built_whole(body), serde_json::from_str::<FileBody>(body));
            assert_eq!(old.is_err(), new.is_err(), "{body}");
            let (old, new) = (old.ok()?, new.ok()?.items.map(|k| (k.row, k.count)));
            assert_eq!(old, new, "{body}");
            new
        };
        let used = |row: &str| -> bool {
            let old = serde_json::from_str::<Value>(row).ok().map(|v| v["items"].as_array().unwrap().clone());
            let new = Entries::of_row(row.as_bytes()).and_then(|a| (0..a.len()).map(|i| a.get(i).map(|e| e.into_owned())).collect::<Option<Vec<_>>>());
            assert_eq!(old, new, "{row}");
            new.is_some()
        };
        let (mut refused, mut read, mut unread) = (0, 0, 0);
        let mut all = Vec::new();
        for (i, x) in shapes().iter().enumerate() {
            for f in ["info", "name", "n", "id", "psbt"] {
                let e = format!("{{\"kind\":\"crate\",\"id\":\"{}\",\"price\":7,\"{f}\":{x}}}", id(i + 10));
                // Among others: one like it after it, one for an item already there, and one that is no entry.
                let body = format!("{{\"items\":[{{\"id\":\"{0}\",\"kind\":\"a\"}},{e},{x},{{\"id\":\"{0}\",\"kind\":\"b\"}},{e},{{\"id\":\"{1}\",\"kind\":\"c\"}}],\"n\":1}}", id(1), id(2));
                let Some((row, _)) = same(&body) else {
                    refused += 1;
                    continue;
                };
                *(if used(&row) { &mut read } else { &mut unread }) += 1;
                if f == "info" {
                    all.push(e);
                }
            }
        }
        // (A row can hold an `info` that can't be read back, as serde_json's own raw value name in an object of more.)
        assert!(refused > 100 && read > 5000 && unread > 5, "{refused} {read} {unread}");
        // All of them in one file; none; no list; a list written twice; one too many.
        all.truncate(MOST_ITEMS);
        let (_, n) = same(&format!("{{\"items\":[{}]}}", all.join(","))).unwrap();
        assert!(n > 1000, "{n}");
        assert_eq!(same("{\"items\":[]}"), Some(("{\"items\":[]}".into(), 0)));
        for x in ["{\"items\":{\"a\":[1]}}", "{\"items\":\"a\"}", "{\"items\":[{\"id\":1}],\"items\":null}", "{}"] {
            assert_eq!(same(x), None, "{x}");
        }
        let e = |n: usize| format!("{{\"id\":\"{}\",\"kind\":\"crate\"}}", id(n));
        assert_eq!(same(&format!("{{\"items\":[{},{}],\"items\":[{}]}}", e(1), e(2), e(3))).map(|k| k.1), Some(1));
        let many = |n: usize| format!("{{\"items\":[{}]}}", (0..n).map(e).collect::<Vec<_>>().join(","));
        assert_eq!(same(&many(MOST_ITEMS)).map(|k| k.1), Some(MOST_ITEMS));
        assert_eq!(same(&many(MOST_ITEMS + 1)), None);
    }

    /// What is built of one value stays small, whatever its size: past the limit it is read to its end and dropped.
    #[test]
    fn a_value_too_big_is_not_built() {
        let read = |s: &str, most: usize| serde::de::DeserializeSeed::deserialize(Within(most), &mut serde_json::Deserializer::from_str(s)).unwrap();
        for x in [json!(vec![json!({"a": 0}); 1000]), json!("x".repeat(513)), json!({"a": vec![0; 300]}), json!({"x".repeat(520): 0})] {
            assert_eq!(read(&x.to_string(), INFO_MOST), None);
        }
        // Whatever fits is kept as it is, and what is a little over is for the exact rule.
        for n in 500..=INFO_MOST {
            let x = json!("x".repeat(n));
            assert_eq!(read(&x.to_string(), INFO_MOST), Some(x));
        }
        let long = json!("x".repeat(4096));
        assert_eq!((read(&long.to_string(), PSBT_MOST), read(&json!([long]).to_string(), PSBT_MOST)), (Some(long), None));
    }

    /// A raw value's text up to the size of every other op is read as serde_json reads it; a longer one makes the body
    /// unreadable, wherever it is among what is read, and one in a member that isn't read is skipped as any other.
    #[test]
    fn a_long_raw_value_is_refused() {
        let raw = |n: usize| json!({ RAW_VALUE: format!("{}7", " ".repeat(n - 1)) }).to_string();
        let (fits, long) = (raw(BODY_MOST), raw(BODY_MOST + 1));
        let id = format!("{:064x}i0", 7);
        let n = |x: &str| serde_json::from_str::<FileBody>(&format!("{{\"n\":{x}}}")).ok().map(|f| f.n);
        assert_eq!((n(&fits), n(&long)), (Some(Some(7)), None));
        let info = |x: &str| serde_json::from_str::<FileBody>(&format!("{{\"items\":[{{\"id\":\"{id}\",\"kind\":\"crate\",\"info\":{x}}}]}}")).ok().and_then(|f| f.items).map(|k| k.row);
        assert_eq!((info(&fits), info(&format!("[{long}]"))), (Some(json!({"items": [{"id": id, "kind": "crate", "info": 7}]}).to_string()), None));
        for (x, op) in [(&fits, true), (&long, false)] {
            assert_eq!(is_op(format!("{{\"tag\":{x},\"p\":\"hdplay\",\"op\":\"items\"}}").as_bytes()), op);
            assert!(is_op(format!("{{\"pad\":{x},\"p\":\"hdplay\",\"op\":\"items\"}}").as_bytes()));
        }
    }

    /// Over the size of every other op, only an `items` op counts (what the fill takes as an op it can have missed).
    #[test]
    fn a_big_body_is_an_op_only_when_it_is_a_file() {
        let body = |op: &str, pad: usize| json!({"p": P, "op": op, "tag": "a", "pad": "x".repeat(pad)}).to_string().into_bytes();
        for op in ["save", "deploy", "items"] {
            assert!(is_op(&body(op, 10)));
            assert_eq!(is_op(&body(op, BODY_MOST)), op == "items", "{op}");
        }
        assert!(!is_op(json!({"p": "other", "op": "items", "pad": "x".repeat(BODY_MOST)}).to_string().as_bytes()));
    }

    /// serde_json reads its own raw value name alike in every build (Cargo.toml): the JSON in its string, or refused.
    #[test]
    fn the_raw_value_name_reads_alike_in_every_build() {
        let v: Value = serde_json::from_str(&json!({"a": {RAW_VALUE: "[1,2]"}}).to_string()).unwrap();
        assert_eq!(v, json!({"a": [1, 2]}));
        assert!(serde_json::from_str::<Value>(&json!({ RAW_VALUE: 5 }).to_string()).is_err());
    }

    #[test]
    fn kinds_are_checked() {
        let k = kinds_of(&json!({"character": {"roll": [["billy", 25], ["dead", 75]], "sell_opened": true}, "supply": {"on": "dogemap"}})).unwrap();
        assert_eq!(k["supply"]["on"], "dogemap");
        assert_eq!(k["character"]["open"], true);
        assert!(kinds_of(&json!({"x": {"on": "pepemap"}})).is_none());
        assert!(kinds_of(&json!({"x": {"roll": [["a", 0]]}})).is_none());
        assert!(kinds_of(&json!({"Bad": {}})).is_none());
        assert_eq!(kinds_of(&Value::Null), Some(json!({})));
    }

    #[test]
    fn the_signer_is_the_redeem_scripts_key() {
        let p = &arcade_chain::params::DOGECOIN_MAIN;
        let sk = secp256k1::SecretKey::from_slice(&[9; 32]).unwrap();
        let pk = secp256k1::PublicKey::from_secret_key(secp256k1::SECP256K1, &sk).serialize();
        let redeem = [vec![33u8], pk.to_vec(), vec![0xad, 0x75, 0x75, 0x51]].concat();
        let mut s = vec![3, b'o', b'r', b'd', 0x51, 10];
        s.extend_from_slice(b"text/plain");
        s.extend_from_slice(&[0, 2, b'h', b'i', 71]);
        s.extend_from_slice(&[0x30; 71]);
        let redeem_len = redeem.len();
        s.push(redeem_len as u8);
        s.extend_from_slice(&redeem);
        let want = crate::address::base58check(p.p2pkh_version, &arcade_chain::hash::hash160(&pk));
        assert_eq!(signer_of(p, &s), Some(want));
        // No key first: no signer.
        let mut bare = s[..s.len() - redeem.len() - 1].to_vec();
        bare.extend_from_slice(&[1, 0x51]);
        assert_eq!(signer_of(p, &bare), None);
        // A script that goes on without a right signature proves nothing.
        let with = |redeem: Vec<u8>| signer_of(p, &[&s[..s.len() - redeem_len - 1], &[redeem.len() as u8][..], &redeem[..]].concat());
        let lock = |tail: &[u8]| with([&[33u8][..], &pk[..], tail].concat());
        assert!(lock(&[0xad, 0x75, 0x75, 0x51]).is_some() && lock(&[0xad, 0x51]).is_some() && lock(&[0xad, 0x6d, 0x51]).is_some());
        for tail in [&[0xac, 0x75, 0x75, 0x51][..], &[0xac], &[0xad], &[0xad, 0x75], &[0x75, 0xad, 0x51], &[0x63, 0xad, 0x68, 0x51], &[0xad, 0x51, 0x51]] {
            assert_eq!(lock(tail), None, "{tail:02x?}");
        }
    }
}
