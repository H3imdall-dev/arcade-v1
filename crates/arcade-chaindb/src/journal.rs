//! Index journals (docs/ARCADECHAIN.md §2.2, §14.17): for each block, what it changed in an
//! index's tables, in one fixed form, so every arcade that keeps the same index has the same
//! bytes for a range of heights and those bytes can be listed, sealed and earned as a family
//! of segments, as blocks are. The tables are the index's current state; the journals are its
//! history, and the tables can be rebuilt from them.
//!
//! A block's record: u32 LE count, then per changed row, ordered by (table, key):
//! table name (u8 length + bytes), key (u32 LE length + bytes), then 0 when the row is gone
//! after the block, or 1 + value (u32 LE length + bytes). Writes and rewrites within the block
//! collapse into the row's value after it. A height before the index starts has the empty
//! record (four zero bytes).
//!
//! In `core.v1.journal` a very long record is kept in parts (its row says how many): the same
//! bytes, only stored apart, so no row grows with the block. [`read`] gives the whole record.
//!
//! Families: 1 ord, 2 ledger, 3 profiles, 4 messages, 5 names, 6 tokens, 7 maps, 8 tags, 12
//! dogefeed, 14 dunes, 15 hdplay (0 is the blocks; 11 is kept for collections, which has no journal yet). The riders on
//! the ord index (names, tokens, maps, hdplay) journal apart from it. Dogefeed's journals are written on
//! every network; the ARCADE catalog lists them from rules version 4 (arcade_arc::segment::family_at).

use crate::schema::{k_journal, k_state, JOURNAL, STATE};
use crate::db::Rd;
use crate::undo::Logged;
use arcade_store::{Result, StoreError, WriteTxn};

/// The index families (arcade_arc::segment::FAMILIES). 0 is the blocks.
pub const ORD: u8 = 1;
pub const LEDGER: u8 = 2;
pub const PROFILES: u8 = 3;
pub const MESSAGES: u8 = 4;
pub const NAMES: u8 = 5;
pub const TOKENS: u8 = 6;
pub const MAPS: u8 = 7;
pub const TAGS: u8 = 8;
/// The dogefeed (D://) index (arcade_ledger::dproto), journaled from its start like the others.
pub const DOGEFEED: u8 = 12;
/// The dunes index (arcade_ledger::dunes, docs/DUNES.md): journaled from its start like the others; listed from
/// the rules version that takes it (arcade_arc::segment::family_at).
pub const DUNES: u8 = 14;
/// HDPlay (arcade_ledger::hdplay, docs/HDPLAY.md): the ord rider kept with the maps index, journaled apart from it from
/// its own start block; listed from the rules version that takes it (arcade_arc::segment::family_at).
pub const HDPLAY: u8 = 15;
/// The coins each block spends (not a journal of tables: made from the blocks themselves, arcaded::arcseg::coins_record).
pub const COINS: u8 = 9;

/// The family of an ord rider (an OrdHook), by its name.
pub fn rider_family(name: &str) -> Option<u8> {
    match name {
        "names" => Some(NAMES),
        "tokens" => Some(TOKENS),
        "maps" => Some(MAPS),
        "hdplay" => Some(HDPLAY),
        _ => None,
    }
}

/// The record of a block that changed nothing.
pub const EMPTY: [u8; 4] = [0; 4];

fn field(o: &mut Vec<u8>, b: &[u8]) {
    o.extend_from_slice(&(b.len() as u32).to_le_bytes());
    o.extend_from_slice(b);
}

/// The record for these rows, each with its value after the block (None: gone).
pub fn encode(rows: &[(String, Vec<u8>, Option<Vec<u8>>)]) -> Vec<u8> {
    let mut o = Vec::new();
    o.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for (table, key, val) in rows {
        row(&mut o, table, key, val.as_deref());
    }
    o
}

fn row(o: &mut Vec<u8>, table: &str, key: &[u8], val: Option<&[u8]>) {
    o.push(table.len() as u8);
    o.extend_from_slice(table.as_bytes());
    field(o, key);
    match val {
        None => o.push(0),
        Some(v) => {
            o.push(1);
            field(o, v);
        }
    }
}

pub fn decode(b: &[u8]) -> Result<Vec<(String, Vec<u8>, Option<Vec<u8>>)>> {
    let bad = || StoreError::Corrupt { table: JOURNAL, why: "truncated journal record" };
    let mut pos = 0usize;
    let mut take = |n: usize| -> Result<&[u8]> {
        let s = b.get(pos..pos + n).ok_or_else(bad)?;
        pos += n;
        Ok(s)
    };
    let n = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
    let mut out = Vec::with_capacity(n.min(1 << 16));
    for _ in 0..n {
        let tl = take(1)?[0] as usize;
        let table = String::from_utf8(take(tl)?.to_vec()).map_err(|_| bad())?;
        let kl = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
        let key = take(kl)?.to_vec();
        let val = match take(1)?[0] {
            0 => None,
            1 => {
                let vl = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
                Some(take(vl)?.to_vec())
            }
            _ => return Err(bad()),
        };
        out.push((table, key, val));
    }
    Ok(out)
}

/// STATE key: the first height from which a family's journals run on a chain here.
pub fn from_key(c: u16, family: u8) -> Vec<u8> {
    k_state(c, &format!("journal_from:{family}"))
}

/// How the row of a record kept in parts starts (as a record it would hold 4 billion rows): then the number of
/// parts u32 LE, of rows u32 LE, and the record's length u64 LE.
const IN_PARTS: &[u8; 9] = b"\xff\xff\xff\xffparts";

/// The length of that row.
const PARTS_ROW: u64 = 25;

/// Whether a `core.v1.journal` value says its record is in parts.
pub(crate) fn is_in_parts(v: &[u8]) -> bool {
    v.len() as u64 == PARTS_ROW && v[..9] == IN_PARTS[..]
}

/// (parts, rows, length) of a record in parts.
fn parts_of(v: &[u8]) -> Option<(u32, u32, u64)> {
    let u32le = |i: usize| u32::from_le_bytes(v[i..i + 4].try_into().unwrap());
    is_in_parts(v).then(|| (u32le(9), u32le(13), u64::from_le_bytes(v[17..25].try_into().unwrap())))
}

fn part_key(key: &[u8], i: u32) -> Vec<u8> {
    [key, &i.to_be_bytes()].concat()
}

/// The record in the row `key` ([`k_journal`]), whole.
pub fn read<R: Rd>(r: &R, key: &[u8]) -> Result<Option<Vec<u8>>> {
    match r.get(JOURNAL, key)? {
        Some(v) => whole(r, key, v).map(Some),
        None => Ok(None),
    }
}

/// The record the value `v` of the row `key` stands for: itself, or its parts put together. An error when one of them
/// isn't here, so the row that only says "in parts" is never taken for a record.
pub fn whole<R: Rd>(r: &R, key: &[u8], v: Vec<u8>) -> Result<Vec<u8>> {
    let Some((parts, rows, len)) = parts_of(&v) else { return Ok(v) };
    let bad = || StoreError::Corrupt { table: JOURNAL, why: "a part of a journal record is missing" };
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..parts {
        out.extend_from_slice(&r.get(JOURNAL, &part_key(key, i))?.ok_or_else(bad)?);
    }
    if out.len() as u64 != len || out.len() < 4 {
        return Err(bad());
    }
    out[..4].copy_from_slice(&rows.to_le_bytes());
    Ok(out)
}

/// Delete the record in the row `key`, its parts too, without reading it. Its length; None when there is none.
pub(crate) fn forget(w: &WriteTxn, key: &[u8]) -> Result<Option<u64>> {
    let (mut len, mut keys) = (None, Vec::new());
    w.for_each_key(JOURNAL, key, |k, n| {
        if k == key {
            len = Some(n as u64);
        }
        keys.push(k.to_vec());
        Ok(true)
    })?;
    // (Only a row as short as the one that says "in parts" is read.)
    if len == Some(PARTS_ROW) {
        if let Some(p) = w.get(JOURNAL, key)?.as_deref().and_then(parts_of) {
            len = Some(p.2);
        }
    }
    for k in keys {
        w.del(JOURNAL, &k)?;
    }
    Ok(len)
}

/// After an indexer connected block `height`: its journal record (what the rows of `tables` changed since `from`, a
/// [`Logged::len`], hold now), kept in `tables` only. Written through the log, so a reorg takes it back. The first
/// journal of a family on a chain also notes its height (journals run on from there).
pub fn write(l: &Logged, c: u16, family: u8, tables: &[&str], height: u32, from: usize) -> Result<()> {
    let key = k_journal(c, family, height);
    let had = l.get(JOURNAL, &key)?.and_then(|v| parts_of(&v)).map_or(0, |p| p.0);
    let most = l.part().unwrap_or(usize::MAX);
    // The number of rows goes first, once it is known.
    let mut buf = vec![0u8; 4];
    let (mut rows, mut parts, mut len) = (0u32, 0u32, 0u64);
    l.touched_since(tables, from, &mut |table, k| {
        if buf.len() >= most {
            l.put(JOURNAL, &part_key(&key, parts), &buf)?;
            len += buf.len() as u64;
            parts += 1;
            buf.clear();
        }
        row(&mut buf, table, k, l.get(table, k)?.as_deref());
        rows += 1;
        Ok(())
    })?;
    if parts == 0 {
        buf[..4].copy_from_slice(&rows.to_le_bytes());
        l.put(JOURNAL, &key, &buf)?;
    } else {
        l.put(JOURNAL, &part_key(&key, parts), &buf)?;
        len += buf.len() as u64;
        parts += 1;
        l.put(JOURNAL, &key, &[&IN_PARTS[..], &parts.to_le_bytes(), &rows.to_le_bytes(), &len.to_le_bytes()].concat())?;
    }
    for i in parts..had {
        l.del(JOURNAL, &part_key(&key, i))?;
    }
    if l.get(STATE, &from_key(c, family))?.is_none() {
        l.put(STATE, &from_key(c, family), &height.to_be_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_reads_back() {
        let rows = vec![
            ("ord.v1.at".to_string(), vec![1, 2, 3], Some(vec![9; 40])),
            ("ord.v1.insc".to_string(), vec![4], None),
        ];
        let b = encode(&rows);
        assert_eq!(decode(&b).unwrap(), rows);
        assert!(decode(&b[..b.len() - 1]).is_err());
        assert_eq!(encode(&[]), EMPTY.to_vec());
        assert_eq!(decode(&EMPTY).unwrap(), vec![]);
    }
}
