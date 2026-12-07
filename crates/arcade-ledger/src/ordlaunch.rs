//! Launches and mints on the coin chains (testnets only: peptest, dgbtest, ltctest, dogetest): ord inscriptions with
//! the same JSON as on the ARCADE chain, under the same rules (crate::launchpad).
//!
//! Read, not indexed: every read replays the chain's launch and mint inscriptions in inscription-number order (the ord
//! index tags each one's JSON "p" as `proto`, so the rest are skipped cheaply). A replay is always the chain's own
//! order, so a reorg needs nothing special; the caller keeps one per tip.
//!
//! On a coin chain:
//! - **Creator** of an inscription: the address of output 0 of its last reveal transaction (where the inscriber puts
//!   it). **Maker**: the address the commit transaction's first input spent from (the commit is what the first reveal's
//!   input 0 spends; only that address's key signs it). A launch counts when its maker is the manifest's maker. Not
//!   the creator: anybody can inscribe a launch to the manifest's creator (security review 2026-12-07).
//! - **Payment**: the mint's last reveal transaction pays at least `price` to `pay` (any address kind, SegWit as bech32) in outputs other than output 0
//!   (the one that holds the mint).
//! - **Holder** for `per`: the mint's creator.
//! - **Which item**: sha256(hash of the block the mint is in ‖ the mint's txid), as on ARCADE.
//! - `slots` is an ARCADE-chain rule for now: a coin-chain launch naming slots doesn't count.
use crate::{address, launchpad, ord};
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, Tx};
use arcade_chaindb::ChainDb;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

pub const CHAINS: &[&str] = &["peptest", "dgbtest", "ltctest", "dogetest"];

/// Whether launches are read on `p` (its testnet, and the regtests the tests use).
pub fn runs_on(p: &ChainParams) -> bool {
    CHAINS.contains(&p.key) || p.key.ends_with("regtest")
}

/// One launch or mint inscription as the replay needs it.
pub struct Entry {
    pub id: String,
    pub h: u32,
    pub block: [u8; 32],
    pub body: Value,
    pub creator: Option<String>,
    /// Who paid for it: the address the commit's first input spent from (a launch's maker must be the manifest's).
    pub maker: Option<String>,
    /// The last reveal's outputs: (index, address, value).
    pub outputs: Vec<(usize, Option<String>, u64)>,
    /// The last reveal's txid: one payment counts for one mint, as on ARCADE (the first mint in a transaction).
    pub reveal: String,
}

/// What a replay found.
#[derive(Default)]
pub struct Book {
    /// Launch id -> its row (launchpad::row, with `minted`).
    pub launches: HashMap<String, Value>,
    /// Manifest id -> the launch that counts.
    pub of_manifest: HashMap<String, String>,
    /// Mint id -> (launch, item).
    pub mints: HashMap<String, (String, u64)>,
    /// Launch -> item -> mint id.
    pub items: HashMap<String, BTreeMap<u64, String>>,
    /// Launch -> position -> item (launchpad::take).
    pos: HashMap<String, HashMap<u64, u64>>,
    /// (launch, holder) -> mints.
    per: HashMap<(String, String), u64>,
    /// Reveal transactions whose payment a mint already counted.
    paid_by: std::collections::HashSet<String>,
}

impl Book {
    /// Replay `entries` in chain order; `maker_of(manifest)` answers a manifest's maker.
    pub fn replay(entries: impl IntoIterator<Item = Entry>, maker_of: &dyn Fn(&str) -> Option<String>) -> Book {
        let mut b = Book::default();
        for e in entries {
            if let Some(t) = launchpad::terms(&e.body) {
                let Some(by) = e.maker.as_deref() else { continue };
                if t.slots.is_some() || b.of_manifest.contains_key(&t.manifest) || maker_of(&t.manifest).as_deref() != Some(by) {
                    continue;
                }
                b.of_manifest.insert(t.manifest.clone(), e.id.clone());
                b.launches.insert(e.id.clone(), launchpad::row(&t, by, e.h));
            } else if let Some(lid) = launchpad::mint_of_body(&e.body) {
                let (Some(holder), Some(row)) = (e.creator.clone(), b.launches.get_mut(&lid)) else { continue };
                // Two mints finished in one reveal share its outputs: only the first counts (security review 12-07).
                if b.paid_by.contains(&e.reveal) {
                    continue;
                }
                let mine = b.per.get(&(lid.clone(), holder.clone())).copied().unwrap_or(0);
                let paid = launchpad::paid(e.outputs.iter().cloned(), Some(0), row["pay"].as_str().unwrap_or(""));
                if launchpad::check(row, e.h, mine, paid, false).is_err() {
                    continue;
                }
                let (minted, supply) = (row["minted"].as_u64().unwrap_or(0), row["supply"].as_u64().unwrap_or(0));
                let Ok(txid) = Hash256::from_hex(e.id.split('i').next().unwrap_or("")) else { continue };
                let pos = b.pos.entry(lid.clone()).or_default();
                let cell = std::cell::RefCell::new(pos);
                let n = launchpad::take::<()>(&launchpad::seed(&e.block, &txid.0), minted, supply, |j| Ok(cell.borrow().get(&j).copied()), |j, v| {
                    cell.borrow_mut().insert(j, v);
                    Ok(())
                })
                .unwrap_or(0);
                row["minted"] = json!(minted + 1);
                b.per.insert((lid.clone(), holder), mine + 1);
                b.items.entry(lid.clone()).or_default().insert(n, e.id.clone());
                b.paid_by.insert(e.reveal.clone());
                b.mints.insert(e.id, (lid, n));
            }
        }
        b
    }

    /// Items of a launch not minted yet, at most `most`.
    pub fn not_minted(&self, lid: &str, most: usize) -> Vec<u64> {
        let Some(row) = self.launches.get(lid) else { return Vec::new() };
        let pos = self.pos.get(lid);
        launchpad::not_minted::<()>(row["minted"].as_u64().unwrap_or(0), row["supply"].as_u64().unwrap_or(0), most, |j| Ok(pos.and_then(|p| p.get(&j).copied()))).unwrap_or_default()
    }
}

/// An inscription's last reveal transaction and the height of its row.
fn reveal(db: &ChainDb, p: &ChainParams, row: &Value) -> Option<Tx> {
    let last = row["txs"].as_array()?.last()?.as_str()?;
    let (raw, _) = db.tx_raw(p, &Hash256::from_hex(last).ok()?).ok()??;
    Tx::parse_with(&raw, &p.format).ok()
}

fn creator(p: &ChainParams, tx: &Tx) -> Option<String> {
    tx.outputs.first().and_then(|o| address::wallet_address_of(&o.script_pubkey, p))
}

/// The creator of inscription `id` on `p`.
pub fn creator_of(db: &ChainDb, p: &ChainParams, id: &str) -> Option<String> {
    let iid = ord::resolve(db, p.chain_no, id)?;
    let row: Value = serde_json::from_slice(&db.ord_read(p.chain_no, |o| o.insc(&iid)).ok()??).ok()?;
    creator(p, &reveal(db, p, &row)?)
}

/// Who paid for an inscription (its ord row): the address of the coin its commit transaction's first input spent.
/// The commit is what its first reveal's input 0 spends. None when a transaction isn't kept here.
fn maker(db: &ChainDb, p: &ChainParams, row: &Value) -> Option<String> {
    let get = |t: &Hash256| db.tx_raw(p, t).ok()?.and_then(|(raw, _)| Tx::parse_with(&raw, &p.format).ok());
    let first = Hash256::from_hex(row["txs"].as_array()?.first()?.as_str()?).ok()?;
    let commit = get(&get(&first)?.inputs.first()?.prevout.txid)?;
    let paid_from = commit.inputs.first()?.prevout;
    let funding = get(&paid_from.txid)?;
    address::wallet_address_of(&funding.outputs.get(paid_from.vout as usize)?.script_pubkey, p)
}

/// The maker of inscription `id` on `p` (see [`maker`]).
pub fn maker_of(db: &ChainDb, p: &ChainParams, id: &str) -> Option<String> {
    let iid = ord::resolve(db, p.chain_no, id)?;
    let row: Value = serde_json::from_slice(&db.ord_read(p.chain_no, |o| o.insc(&iid)).ok()??).ok()?;
    maker(db, p, &row)
}

/// Replay `p`'s launches and mints (empty off the chains it runs on).
pub fn read(db: &ChainDb, p: &ChainParams) -> Book {
    if !runs_on(p) {
        return Book::default();
    }
    let c = p.chain_no;
    let mut found: Vec<(String, Value)> = Vec::new();
    let mut after: Option<u64> = None;
    loop {
        let page = db.ord_read(c, |o| {
            let mut rows = Vec::new();
            let nums = o.nums_after(after, 2000)?;
            for (n, iid) in &nums {
                if let Some(v) = o.insc(iid)? {
                    if v.windows(8).any(|w| w == b"\"launch\"") || v.windows(6).any(|w| w == b"\"mint\"") {
                        rows.push((*n, iid.clone(), v));
                    }
                }
            }
            Ok((nums.last().map(|x| x.0), rows))
        });
        let Ok((last, rows)) = page else { break };
        for (_, iid, v) in rows {
            if let Ok(row) = serde_json::from_slice::<Value>(&v) {
                if matches!(row["proto"].as_str(), Some("launch" | "mint")) {
                    found.push((ord::iid_str(&iid), row));
                }
            }
        }
        match last {
            Some(l) => after = Some(l),
            None => break,
        }
    }
    let entries = found.into_iter().filter_map(|(id, row)| {
        let h = row["h"].as_u64()? as u32;
        let tx = reveal(db, p, &row)?;
        let (_, body) = ord::content(db, p, &id).ok()?;
        Some(Entry {
            id,
            h,
            block: db.hash_at(c, h).ok()??.0,
            body: serde_json::from_slice(&body).ok()?,
            creator: creator(p, &tx),
            maker: if row["proto"] == "launch" { maker(db, p, &row) } else { None },
            // Every address kind as a wallet writes it (SegWit as bech32): a DigiByte or Litecoin wallet is paid at
            // its SegWit address, which the ledger's address_of (Legacy and P2SH only) can't name (12-07: a priced
            // Digi mint paid dgbt1q… and didn't count).
            outputs: tx.outputs.iter().enumerate().map(|(k, o)| (k, address::wallet_address_of(&o.script_pubkey, p), o.value)).collect(),
            reveal: tx.txid.to_hex(),
        })
    });
    Book::replay(entries, &|m| maker_of(db, p, m))
}

/// A launch's answer, as arcade.launch_info gives it on ARCADE.
pub fn launch_info(book: &Book, lid: &str, from: u64, most: usize) -> Option<Value> {
    let mut v = book.launches.get(lid)?.clone();
    v["id"] = json!(lid);
    v["left"] = json!(launchpad::left(&v));
    v["sample"] = json!(book.not_minted(lid, 6));
    let mints: Vec<Value> = book.items.get(lid).map(|m| m.range(from..).take(most).map(|(n, id)| json!({"n": n, "id": id})).collect()).unwrap_or_default();
    v["mints"] = json!(mints);
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(b: u8) -> String {
        format!("{}i0", format!("{b:02x}").repeat(32))
    }

    #[test]
    fn coin_chain_launches_and_mints_follow_the_same_rules() {
        let (man, table, l, l2) = (id(1), id(2), id(3), id(4));
        let launch = |lid: &str, by: &str| Entry {
            id: lid.into(),
            h: 10,
            block: [9; 32],
            body: json!({"p": "launch", "v": 1, "c": man, "items": table, "supply": 2, "price": 500, "pay": "maker", "per": 1}),
            creator: Some("maker".into()),
            maker: Some(by.into()),
            outputs: vec![],
            reveal: lid.into(),
        };
        let mint = |mid: String, who: &str, paid: u64, h: u32| Entry {
            id: mid.clone(),
            h,
            block: [h as u8; 32],
            body: json!({"p": "mint", "l": l}),
            creator: Some(who.into()),
            maker: Some(who.into()),
            reveal: mid.clone(),
            outputs: vec![(0, Some(who.into()), 546), (1, Some("maker".into()), paid)],
        };
        let entries = vec![
            launch(&l2, "thief"),
            launch(&l, "maker"),
            mint(id(10), "cat", 499, 11),
            mint(id(11), "cat", 500, 11),
            Entry { reveal: id(11), ..mint(id(15), "dan", 500, 11) },
            mint(id(12), "cat", 500, 12),
            mint(id(13), "dan", 500, 12),
            mint(id(14), "eve", 500, 13),
        ];
        let b = Book::replay(entries, &|m| (m == man).then(|| "maker".to_string()));
        assert_eq!(b.of_manifest.get(&man), Some(&l), "only the manifest's creator launches");
        assert!(!b.mints.contains_key(&id(10)), "underpaid");
        assert!(b.mints.contains_key(&id(11)));
        assert!(!b.mints.contains_key(&id(15)), "a second mint in the same reveal pays nothing more");
        assert!(!b.mints.contains_key(&id(12)), "over per");
        assert!(b.mints.contains_key(&id(13)));
        assert!(!b.mints.contains_key(&id(14)), "sold out");
        let mut got: Vec<u64> = [11, 13].iter().map(|k| b.mints[&id(*k)].1).collect();
        got.sort();
        assert_eq!(got, vec![0, 1]);
        let info = launch_info(&b, &l, 0, 10).unwrap();
        assert_eq!((info["minted"].as_u64(), info["left"].as_u64()), (Some(2), Some(0)));
    }
}
