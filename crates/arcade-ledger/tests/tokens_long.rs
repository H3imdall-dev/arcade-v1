//! DRC-20's long ticks (1 to 6 bytes) on a Dogecoin-shaped test chain ("dogereg", long ticks from block 5):
//! not counted below that height, counted from it by the tokens rider; and an ord index that read past it under the
//! 4-byte rule, read again for them once (tokens::catch_up_long_ticks), ends with the same rows as one that had the
//! rule all along: deploy, mints, a transfer note and its move.
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, DIGIBYTE_MAIN};
use arcade_chain::{Block, Hash256, Header, Tx};
use arcade_chaindb::ChainDb;
use arcade_ledger::tokens;
use std::sync::Arc;

fn push(v: &[u8]) -> Vec<u8> {
    // OP_PUSHDATA1 past 75 bytes (a deploy's JSON is longer).
    let mut s = match v.len() {
        0..=75 => vec![v.len() as u8],
        76..=255 => vec![0x4c, v.len() as u8],
        n => [vec![0x4d], (n as u16).to_le_bytes().to_vec()].concat(),
    };
    s.extend_from_slice(v);
    s
}

/// Who holds with a bare 1-of-2 multisig of uncompressed keys: 135 bytes, no address, 270 characters as hex.
const MULTISIG: u8 = 77;

fn script(who: u8) -> Vec<u8> {
    if who == MULTISIG {
        return [vec![0x51, 65], vec![4; 65], vec![65], vec![5; 65], vec![0x52, 0xae]].concat();
    }
    [vec![0x76, 0xa9, 0x14], vec![who; 20], vec![0x88, 0xac]].concat()
}

/// One input (or a coinbase with `nonce`), one output of `value` to `who`.
fn tx(input: Option<(Hash256, Vec<u8>)>, value: u64, who: u8, nonce: u32) -> Tx {
    let mut o = 1i32.to_le_bytes().to_vec();
    write_varint(&mut o, 1);
    match input {
        None => {
            o.extend_from_slice(&[0; 32]);
            o.extend_from_slice(&u32::MAX.to_le_bytes());
            write_varint(&mut o, 4);
            o.extend_from_slice(&nonce.to_le_bytes());
        }
        Some((prev, sig)) => {
            o.extend_from_slice(&prev.0);
            o.extend_from_slice(&0u32.to_le_bytes());
            write_varint(&mut o, sig.len() as u64);
            o.extend_from_slice(&sig);
        }
    }
    o.extend_from_slice(&u32::MAX.to_le_bytes());
    write_varint(&mut o, 1);
    o.extend_from_slice(&value.to_le_bytes());
    let s = script(who);
    write_varint(&mut o, s.len() as u64);
    o.extend_from_slice(&s);
    o.extend_from_slice(&0u32.to_le_bytes());
    Tx::parse(&o).unwrap()
}

fn block(prev: Hash256, txs: Vec<Tx>, time: u32) -> Block {
    let ids: Vec<_> = txs.iter().map(|t| t.txid).collect();
    let header = Header { version: 1, prev, merkle_root: merkle_root(&ids), time, bits: 0x207fffff, nonce: 0 };
    let mut raw = header.encode().to_vec();
    write_varint(&mut raw, txs.len() as u64);
    for t in &txs {
        raw.extend_from_slice(&t.raw);
    }
    Block::parse(&raw).unwrap()
}

/// What goes in a block: an inscription (its text, to `who`) or a move of an earlier inscription's coin to `who`.
#[derive(Clone)]
enum Step {
    Inscribe(&'static str, u8),
    Move(usize, u8),
}

struct Chain {
    db: ChainDb,
    p: &'static ChainParams,
    tip: Hash256,
    nonce: u32,
    /// Every inscription's reveal so far, in order (for moves).
    reveals: Vec<Tx>,
    _dir: tempfile::TempDir,
}

impl Chain {
    fn new(riders: &[&str]) -> Chain {
        let dir = tempfile::tempdir().unwrap();
        let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        let g = block(Hash256::ZERO, vec![tx(None, 50, 0, 0)], 1);
        let mut p: ChainParams = DIGIBYTE_MAIN.clone();
        p.net = "dogereg";
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        p.format = arcade_chain::params::PEPECOIN_TEST.format.clone();
        let p: &'static ChainParams = Box::leak(Box::new(p));
        db.add_indexer(p.chain_no, Arc::new(arcade_ledger::ord::OrdIndexer::new(riders))).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        Chain { db, p, tip: g.hash(), nonce: 1, reveals: vec![], _dir: dir }
    }

    fn connect(&mut self, txs: Vec<Tx>) {
        let b = block(self.tip, txs, self.nonce);
        // Made-up transactions (null inputs): connected without Block::check, which would refuse them.
        self.db.connect_blocks_checked(self.p, &[b.clone()], false).unwrap();
        self.tip = b.hash();
    }

    /// Two blocks: the coinbases the inscriptions spend, then the steps (in order, after a coinbase).
    fn steps(&mut self, steps: &[Step]) {
        let mut cbs = Vec::new();
        for _ in 0..steps.len().max(1) {
            self.nonce += 1;
            cbs.push(tx(None, 5000, 200, self.nonce));
        }
        self.connect(cbs.clone());
        self.nonce += 1;
        let mut txs = vec![tx(None, 5000, 201, self.nonce)];
        for (cb, s) in cbs.iter().zip(steps) {
            self.nonce += 1;
            match s {
                Step::Inscribe(text, who) => {
                    // Long text as a wallet writes it, in 240-byte pieces counted down (one piece over 255 bytes isn't read
                    // on Dogecoin: Dialect::Dogecoin's length quirk).
                    let parts: Vec<&[u8]> = text.as_bytes().chunks(240).collect();
                    let n = parts.len() as u8;
                    assert!((1..=16).contains(&n));
                    let mut sig = [push(b"ord"), vec![0x50 + n], push(b"text/plain;charset=utf-8")].concat();
                    for (i, part) in parts.iter().enumerate() {
                        let left = n - 1 - i as u8;
                        sig.push(if left == 0 { 0 } else { 0x50 + left });
                        sig.extend(push(part));
                    }
                    sig.extend(push(&[0x30; 71]));
                    let t = tx(Some((cb.txid, sig)), 4000, *who, self.nonce);
                    self.reveals.push(t.clone());
                    txs.push(t);
                }
                Step::Move(i, who) => txs.push(tx(Some((self.reveals[*i].txid, vec![0x51])), 4000, *who, self.nonce)),
            }
        }
        self.connect(txs);
    }

    fn height(&self) -> u32 {
        self.db.tip(self.p.chain_no).unwrap().unwrap().height
    }

    fn holder(&self, who: u8) -> String {
        arcade_ledger::ord::holder(self.p, &script(who))
    }

    /// kabosu's row and every holder's (overall, transferable), in whole tokens (dec 18).
    fn kabosu(&self) -> (Option<(String, String)>, Vec<(u8, u128, u128)>) {
        let c = self.p.chain_no;
        let t = tokens::tick(&self.db, c, "KABOSU").map(|v| (v["shown"].as_str().unwrap().to_string(), v["minted"].as_str().unwrap().to_string()));
        let one = 10u128.pow(18);
        let mut out = Vec::new();
        for who in [1u8, 2, 3] {
            for (tick, o, tr) in tokens::balances(&self.db, c, &self.holder(who)) {
                if tick == "kabosu" {
                    out.push((who, o.parse::<u128>().unwrap() / one, tr.parse::<u128>().unwrap() / one));
                }
            }
        }
        (t, out)
    }
}

const DEPLOY: &str = r#"{"p":"drc-20","op":"deploy","tick":"Kabosu","max":"1000000000","lim":"1000"}"#;
const MINT: &str = r#"{"p":"drc-20","op":"mint","tick":"kabosu","amt":"1000","n":"25"}"#;
const XFER: &str = r#"{"p":"drc-20","op":"transfer","tick":"KABOSU","amt":"400"}"#;
const DOGI: &str = r#"{"p":"drc-20","op":"deploy","tick":"dogi","max":"21000000","lim":"1000"}"#;

/// The same blocks for every run: before block 5 a long-tick deploy (not an operation then) and a 4-byte one; from
/// block 5 on the real deploy, mints to 1 and 2, then 1's transfer note, then its move to 3.
fn build(ch: &mut Chain) {
    ch.steps(&[Step::Inscribe(DEPLOY, 9), Step::Inscribe(DOGI, 9)]); // blocks 1-2
    assert_eq!(ch.height(), 2);
    ch.steps(&[Step::Inscribe(MINT, 1)]); // 3-4: before the deploy counts, nothing
    ch.steps(&[Step::Inscribe(DEPLOY, 9), Step::Inscribe(MINT, 1), Step::Inscribe(MINT, 2)]); // 5-6
    ch.steps(&[Step::Inscribe(MINT, 1), Step::Inscribe(XFER, 1)]); // 7-8
    let note = ch.reveals.len() - 1;
    ch.steps(&[Step::Move(note, 3)]); // 9-10
}

const WANT_ROWS: [(u8, u128, u128); 3] = [(1, 1600, 0), (2, 1000, 0), (3, 400, 0)];

#[test]
fn long_ticks_count_from_their_height() {
    let mut ch = Chain::new(&["tokens"]);
    build(&mut ch);
    let (t, rows) = ch.kabosu();
    // Deployed at block 6 (the one at block 2 was no operation: its tick was too long then), 3 mints of 1,000.
    assert_eq!(t, Some(("Kabosu".to_string(), (3000u128 * 10u128.pow(18)).to_string())));
    assert_eq!(rows, WANT_ROWS);
    // The 4-byte tick counted from the start, as always.
    assert!(tokens::tick(&ch.db, ch.p.chain_no, "dogi").is_some());
    // Already read with the rule: nothing to catch up.
    assert_eq!(tokens::catch_up_long_ticks(&ch.db, ch.p, None).unwrap(), None);
}

#[test]
fn an_index_past_the_height_reads_the_stretch_again_once() {
    // An ord index without the long ticks (here: no tokens rider at all while the blocks went in; the rider is
    // registered afterwards for its tables, as on an arcade that had it).
    let mut ch = Chain::new(&[]);
    build(&mut ch);
    let c = ch.p.chain_no;
    ch.db.remove_indexer(c, "ord.v1");
    ch.db.add_indexer(c, Arc::new(arcade_ledger::ord::OrdIndexer::new(&["tokens"]))).unwrap();
    assert_eq!(ch.kabosu(), (None, vec![]));
    ch.db.remove_indexer(c, "ord.v1");
    let r = tokens::catch_up_long_ticks(&ch.db, ch.p, None).unwrap().expect("read again");
    assert_eq!((r.upto, r.ops, r.moved, r.missing), (10, 5, 1, 0));
    let (t, rows) = ch.kabosu();
    assert_eq!(t, Some(("Kabosu".to_string(), (3000u128 * 10u128.pow(18)).to_string())));
    assert_eq!(rows, WANT_ROWS);
    // Only the long ticks: a 4-byte one is the 4-byte rule's, already read by it.
    assert!(tokens::tick(&ch.db, c, "dogi").is_none());
    // Once.
    assert_eq!(tokens::catch_up_long_ticks(&ch.db, ch.p, None).unwrap(), None);
    assert_eq!(ch.kabosu().1, WANT_ROWS);
}

#[test]
fn an_index_that_reached_the_height_with_the_rule_is_never_read_again() {
    let mut ch = Chain::new(&["tokens"]);
    ch.steps(&[Step::Inscribe(DEPLOY, 9)]); // to block 2
    let c = ch.p.chain_no;
    ch.db.remove_indexer(c, "ord.v1");
    assert_eq!(tokens::catch_up_long_ticks(&ch.db, ch.p, None).unwrap(), None);
    // The rider reads the rest with the rule and marks it: a later start never reads it again (no double mints).
    ch.db.add_indexer(c, Arc::new(arcade_ledger::ord::OrdIndexer::new(&["tokens"]))).unwrap();
    ch.steps(&[]);
    ch.steps(&[Step::Inscribe(DEPLOY, 9), Step::Inscribe(MINT, 1)]); // 5-6
    ch.db.remove_indexer(c, "ord.v1");
    assert_eq!(tokens::catch_up_long_ticks(&ch.db, ch.p, None).unwrap(), None);
    assert_eq!(ch.kabosu().1, vec![(1, 1000, 0)]);
}

/// A holder whose script has no address and is long: its mint, and a note sent to it, are counted like anyone's, and
/// the chain goes on. (Before, the balance row's key ended the chain's thread, at this block at every start.)
#[test]
fn a_holder_with_a_long_script_is_counted() {
    let mut ch = Chain::new(&["tokens"]);
    let c = ch.p.chain_no;
    ch.steps(&[]);
    ch.steps(&[]);
    ch.steps(&[Step::Inscribe(DEPLOY, 9), Step::Inscribe(MINT, 1), Step::Inscribe(MINT, MULTISIG)]);
    ch.steps(&[Step::Inscribe(XFER, 1)]);
    let note = ch.reveals.len() - 1;
    ch.steps(&[Step::Move(note, MULTISIG)]);
    assert_eq!(ch.height(), 10);
    let who = ch.holder(MULTISIG);
    assert_eq!(who.len(), 270);
    let one = 10u128.pow(18);
    assert_eq!(tokens::balances(&ch.db, c, &who), vec![("kabosu".to_string(), (1400 * one).to_string(), "0".to_string())]);
    assert_eq!(ch.kabosu().1, vec![(1, 600, 0)]);
    assert!(tokens::owner_name(&who).starts_with("script:") && tokens::owner_name("D9x") == "D9x");
    // The mint's block taken back takes the balance back.
    for _ in 0..5 {
        ch.db.disconnect_tip(c).unwrap();
    }
    assert!(tokens::balances(&ch.db, c, &who).is_empty());
}

/// A name too long for a row is no claim; the next name in the same block is, and the chain goes on.
#[test]
fn a_name_too_long_for_a_row_is_no_claim() {
    let mut ch = Chain::new(&["names"]);
    let c = ch.p.chain_no;
    let reg = |n: &str| -> &'static str { Box::leak(format!(r#"{{"p":"dns","op":"reg","name":"{n}"}}"#).into_boxed_str()) };
    let (long, fits) = (format!("{}.doge", "a".repeat(3000)), format!("{}.doge", "b".repeat(1000)));
    ch.steps(&[Step::Inscribe(reg(&long), 1), Step::Inscribe(reg(&fits), 1), Step::Inscribe(reg("frog.doge"), 1)]);
    assert_eq!(ch.height(), 2);
    assert!(arcade_ledger::names::lookup(&ch.db, c, &long).is_empty());
    // Too long a label for the "spec" reading, claimed under the other two; the short one under all three.
    let rules = |n: &str| arcade_ledger::names::lookup(&ch.db, c, n).into_iter().map(|r| r.0).collect::<Vec<_>>();
    assert_eq!(rules(&fits), ["json", "doge2023"]);
    assert_eq!(rules("frog.doge"), ["spec", "json", "doge2023"]);
    // The long one was read as an inscription like the others: only its claim is left out.
    assert_eq!(arcade_ledger::ord::count(&ch.db, c), 3);
}

#[test]
fn the_tick_rule() {
    let doge = arcade_chain::params::by_key("doge").unwrap();
    assert!(!tokens::long_ticks(doge, tokens::DRC20_LONG_TICKS_FROM - 1));
    assert!(tokens::long_ticks(doge, tokens::DRC20_LONG_TICKS_FROM));
    let op = |long: bool, tick: &str| {
        let body = format!(r#"{{"p":"drc-20","op":"mint","tick":"{tick}","amt":"1000","n":"25"}}"#);
        tokens::token_op_at("drc-20", false, long, "text/plain", body.as_bytes()).is_some()
    };
    for t in ["a", "ab", "abc", "abcde", "kabosu", "Ab cd", "ñañ"] {
        assert!(op(true, t), "{t}");
        assert!(!op(false, t), "{t}");
    }
    for t in ["dogi", "DOGI", "a|bc"] {
        assert!(op(true, t) && op(false, t), "{t}");
    }
    // Too long (7 bytes; 5 characters but 8 bytes), a "|", empty: never.
    for t in ["kabosus", "ñañañ", "ab|cd", ""] {
        assert!(!op(true, t), "{t}");
    }
    // Other protocols keep their own lengths.
    assert!(tokens::token_op_at("prc-20", false, true, "text/plain", br#"{"p":"prc-20","op":"mint","tick":"kabosu","amt":"1000"}"#).is_none());
}
