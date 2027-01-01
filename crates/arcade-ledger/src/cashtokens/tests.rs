use super::*;
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::{Block as ChainBlock, Header};
use std::sync::Arc;

fn p2pkh(tag: u8) -> Vec<u8> {
    let mut s = vec![0x76, 0xa9, 0x14];
    s.extend_from_slice(&[tag; 20]);
    s.extend_from_slice(&[0x88, 0xac]);
    s
}

fn tx(inputs: &[(Hash256, u32)], outputs: &[(u64, Vec<u8>)], nonce: u32) -> Tx {
    let mut o = Vec::new();
    o.extend_from_slice(&2i32.to_le_bytes());
    if inputs.is_empty() {
        write_varint(&mut o, 1);
        o.extend_from_slice(&[0; 32]);
        o.extend_from_slice(&u32::MAX.to_le_bytes());
        write_varint(&mut o, 4);
        o.extend_from_slice(&nonce.to_le_bytes());
        o.extend_from_slice(&u32::MAX.to_le_bytes());
    } else {
        write_varint(&mut o, inputs.len() as u64);
        for (t, v) in inputs {
            o.extend_from_slice(&t.0);
            o.extend_from_slice(&v.to_le_bytes());
            write_varint(&mut o, 0);
            o.extend_from_slice(&u32::MAX.to_le_bytes());
        }
    }
    write_varint(&mut o, outputs.len() as u64);
    for (v, s) in outputs {
        o.extend_from_slice(&v.to_le_bytes());
        write_varint(&mut o, s.len() as u64);
        o.extend_from_slice(s);
    }
    o.extend_from_slice(&nonce.to_le_bytes()); // lock time: keeps otherwise equal transactions apart
    Tx::parse(&o).unwrap()
}

fn block(prev: Hash256, txs: Vec<Tx>, time: u32) -> ChainBlock {
    let ids: Vec<_> = txs.iter().map(|t| t.txid).collect();
    let header = Header { version: 1, prev, merkle_root: merkle_root(&ids), time, bits: 0x207fffff, nonce: 0 };
    let mut raw = header.encode().to_vec();
    write_varint(&mut raw, txs.len() as u64);
    for t in &txs {
        raw.extend_from_slice(&t.raw);
    }
    ChainBlock::parse(&raw).unwrap()
}

/// Testnet4's params on a made-up chain (no coin or block rules: those have their own tests), the index from block 1.
fn params_for(genesis: &ChainBlock) -> &'static ChainParams {
    let mut p = arcade_chain::params::BITCOIN_CASH_TEST.clone();
    p.value_rules = None;
    p.block_rules = None;
    p.checkpoints = &[];
    p.index_start = 1;
    p.genesis = Box::leak(genesis.hash().to_hex().into_boxed_str());
    p.genesis_header = "";
    Box::leak(Box::new(p))
}

fn tok(cat: Hash256, bitfield: u8, commitment: &[u8], amount: i64, lock: &[u8]) -> Vec<u8> {
    cashtoken::wrap(&Token { category: cat.0, bitfield, commitment: commitment.to_vec(), amount }, lock)
}

fn dump(db: &ChainDb) -> Vec<Vec<(Vec<u8>, Vec<u8>)>> {
    TABLES.iter().map(|t| db.scan_all(t).unwrap()).collect()
}

#[test]
fn entries_round_trip() {
    let e = Entry { genesis: [3; 32], height: 9, pos: 2, number: 4, ft_minted: 1000, ft_live: 400, nft_live: 3, nft_minting: 1, nft_mutable: 1, coins: 5, holders: 2, txs: 7, nft_made: 4, genesis_seen: true };
    assert_eq!(Entry::decode(&e.encode()), Some(e.clone()));
    assert_eq!(e.ft_burned(), 600);
    assert_eq!(Entry::decode(&[0; 10]), None);
}

#[test]
fn categories_read_as_txids_and_token_addresses_are_z() {
    let cat = Hash256::from_hex(&"ab".repeat(31).chars().chain("01".chars()).collect::<String>()).unwrap();
    assert_eq!(parse_cat(&cat_hex(&cat.0)), Some(cat.0));
    assert_eq!(parse_cat("xyz"), None);
    let p = &arcade_chain::params::BITCOIN_CASH_MAIN;
    let h = [0x76, 0xa0, 0x40, 0x53, 0xbd, 0xa0, 0xa8, 0x8b, 0xda, 0x51, 0x77, 0xb8, 0x6a, 0x15, 0xc3, 0xb2, 0x9f, 0x55, 0x98, 0x73];
    let s = crate::address::p2pkh_script(&h);
    // Bitcoin Cash Node's cashaddr test: the same key hash as a plain (q…) and a token-aware (z…) address.
    assert_eq!(crate::address::address_of(&s, p).as_deref(), Some("bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a"));
    let z = token_address(p, &s).unwrap();
    assert_eq!(z, "bitcoincash:zpm2qsznhks23z7629mms6s4cwef74vcwvrqekrq9w");
    assert!(is_token_address(p, &z) && !is_token_address(p, "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a"));
    // Both pay the same script.
    assert_eq!(crate::address::script_for_address(p, &z), Some(s));
}

/// A genesis, a spend of its tokens placed ahead of it in its block (CTOR), an NFT minted, fungible tokens burned
/// and some sent to an unspendable output; every figure read back, and each block undone to exactly the rows before.
#[test]
fn the_index_follows_genesis_sends_mints_and_burns_and_undoes_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    let g0 = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(0))], 0)], 1);
    let p = params_for(&g0);
    let c = p.chain_no;
    db.add_indexer(c, Arc::new(CashTokensIndexer)).unwrap();
    db.connect_blocks(p, &[g0.clone()]).unwrap();
    let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
    let b1 = block(g0.hash(), vec![cb1.clone()], 2);
    db.connect_blocks(p, &[b1.clone()]).unwrap();
    let empty = dump(&db);
    assert!(empty.iter().all(|t| t.is_empty()), "no tokens yet");

    // Block 2: the genesis (category = cb1's txid) and, before it in the block, a spend of its fungible tokens.
    let cat = cb1.txid;
    let gen = tx(&[(cb1.txid, 0)], &[(1000, tok(cat, 0x10, &[], 1000, &p2pkh(1))), (800, tok(cat, 0x22, &[], 0, &p2pkh(1))), (0, tok(cat, 0x10, &[], 5, &[0x6a]))], 0);
    let send = tx(&[(gen.txid, 0)], &[(700, tok(cat, 0x10, &[], 600, &p2pkh(2))), (250, tok(cat, 0x10, &[], 400, &p2pkh(1)))], 0);
    let b2 = block(b1.hash(), vec![tx(&[], &[(5000, p2pkh(9))], 2), send.clone(), gen.clone()], 3);
    db.connect_blocks(p, &[b2.clone()]).unwrap();
    let e = entry(&db, c, &cat.0).unwrap();
    assert_eq!((e.genesis, e.height, e.pos, e.number, e.genesis_seen), (gen.txid.0, 2, 2, 0, true));
    assert_eq!((e.ft_minted, e.ft_live, e.ft_burned()), (1005, 1000, 5), "5 went to an OP_RETURN at genesis");
    assert_eq!((e.nft_live, e.nft_minting, e.coins, e.holders, e.txs, e.nft_made), (1, 1, 3, 2, 2, 1));
    assert_eq!(counters(&db, c), [1, 5, 1, 0]);
    let acts = activity(&db, c, &cat.0, 0, 10);
    assert_eq!(acts.iter().map(|a| a["kind"].as_str().unwrap()).collect::<Vec<_>>(), vec!["genesis", "send"], "newest first: genesis at 2, the send at 1");
    let after2 = dump(&db);

    // Block 3: the minting NFT makes an immutable one; the 600 at address 2 are burned; an NFT with a 41-byte commitment.
    let mint = tx(&[(gen.txid, 1)], &[(546, tok(cat, 0x22, &[], 0, &p2pkh(1))), (546, tok(cat, 0x60, &[1, 2], 0, &p2pkh(3))), (546, tok(cat, 0x60, &[7; 41], 0, &p2pkh(3)))], 0);
    let burn = tx(&[(send.txid, 0)], &[(600, p2pkh(2))], 0);
    let b3 = block(b2.hash(), vec![tx(&[], &[(5000, p2pkh(9))], 3), mint.clone(), burn.clone()], 4);
    db.connect_blocks(p, &[b3.clone()]).unwrap();
    let e = entry(&db, c, &cat.0).unwrap();
    assert_eq!((e.ft_minted, e.ft_live, e.ft_burned()), (1005, 400, 605));
    assert_eq!((e.nft_live, e.nft_minting, e.nft_mutable, e.nft_made), (3, 1, 0, 3));
    assert_eq!((e.coins, e.holders, e.txs), (4, 2, 4), "address 2 holds none any more");
    assert_eq!(counters(&db, c), [1, 8, 1, 1]);
    let kinds: Vec<String> = activity(&db, c, &cat.0, 0, 10).iter().map(|a| a["kind"].as_str().unwrap().to_string()).collect();
    assert_eq!(kinds.len(), 4);
    assert!(kinds[..2].contains(&"mint".to_string()) && kinds[..2].contains(&"burn".to_string()), "{kinds:?}");
    // Reads: the list, holders, NFTs, an address's holdings, the coins of a category.
    let l = list(&db, c, 0, 10);
    assert_eq!((l.len(), l[0]["category"].as_str().unwrap()), (1, cat.to_hex().as_str()));
    assert_eq!(l[0]["ft_circulating"], "400");
    let hs = holders(&db, p, &cat.0, 0, 10);
    assert_eq!(hs.len(), 2);
    let a1 = hs.iter().find(|h| h["amount"] == "400").unwrap();
    assert_eq!((a1["nfts"].as_u64(), a1["coins"].as_u64()), (Some(1), Some(2)));
    let ns = nfts(&db, p, &cat.0, 0, 10);
    assert_eq!(ns.len(), 3);
    assert_eq!(ns.iter().filter(|n| n["capability"] == "minting").count(), 1);
    assert!(ns.iter().any(|n| n["commitment"] == "0102" && n["capability"] == "none"));
    let held = holdings(&db, p, &[p2pkh(3)]);
    assert_eq!((held.len(), held[0]["nfts"].as_u64(), held[0]["amount"].as_str()), (1, Some(2), Some("0")));
    assert!(holdings(&db, p, &[p2pkh(2)]).is_empty());
    assert_eq!(coins_of(&db, p, &cat.0, 100).len(), 4);
    assert!(coins_of(&db, p, &cat.0, 100).iter().all(|(op, t)| cashtoken::token(&db.coin(p, op).unwrap().unwrap().script).as_ref() == Some(t)));

    // Undone block by block, the rows are those before each.
    db.disconnect_tip(c).unwrap();
    assert_eq!(dump(&db), after2, "block 3 undone");
    db.disconnect_tip(c).unwrap();
    assert_eq!(dump(&db), empty, "block 2 undone");
    // And connected again, the same as the first time.
    db.connect_blocks(p, &[b2, b3]).unwrap();
    assert_eq!(entry(&db, c, &cat.0).unwrap().ft_live, 400);
    assert_eq!(counters(&db, c), [1, 8, 1, 1]);
}

/// Added to a chain already synced, the index catches up by replaying the stored blocks (a backfill), to the same rows.
#[test]
fn a_backfill_builds_the_same_rows_as_the_walk() {
    let build = |live: bool| {
        let dir = tempfile::tempdir().unwrap();
        let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        let g0 = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(0))], 0)], 1);
        let p = params_for(&g0);
        if live {
            db.add_indexer(p.chain_no, Arc::new(CashTokensIndexer)).unwrap();
        }
        let cb1 = tx(&[], &[(5000, p2pkh(1)), (100, p2pkh(4))], 1);
        let gen = tx(&[(cb1.txid, 0)], &[(1000, tok(cb1.txid, 0x30, &[], 77, &p2pkh(1)))], 0);
        let b1 = block(g0.hash(), vec![cb1.clone()], 2);
        let b2 = block(b1.hash(), vec![tx(&[], &[(5000, p2pkh(9))], 2), gen.clone()], 3);
        let back = tx(&[(gen.txid, 0)], &[(900, tok(cb1.txid, 0x30, &[], 77, &p2pkh(5)))], 0);
        let b3 = block(b2.hash(), vec![tx(&[], &[(5000, p2pkh(9))], 3), back], 4);
        db.connect_blocks(p, &[g0, b1, b2, b3]).unwrap();
        if !live {
            db.add_indexer(p.chain_no, Arc::new(CashTokensIndexer)).unwrap();
            while db.backfill(p, INDEX, 100).unwrap() > 0 {}
            assert_eq!(db.indexed_to(p.chain_no, INDEX).unwrap(), Some(3));
        }
        let rows = dump(&db);
        (dir, rows)
    };
    let (_a, walk) = build(true);
    let (_b, back) = build(false);
    assert!(!walk[0].is_empty());
    assert_eq!(walk, back);
}

/// testnet4 (category 7a3d5e8e…): a supply of nearly i64::MAX moved several times within one block. Outputs go in
/// before spends, so the block's changes are added up before they are applied (the first index saturated and lost it).
#[test]
fn a_whole_supply_moved_many_times_in_one_block_still_adds_up() {
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    let g0 = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(0))], 0)], 1);
    let p = params_for(&g0);
    db.add_indexer(p.chain_no, Arc::new(CashTokensIndexer)).unwrap();
    let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
    let cat = cb1.txid;
    let max = i64::MAX - 7;
    let gen = tx(&[(cb1.txid, 0)], &[(1000, tok(cat, 0x10, &[], max, &p2pkh(1)))], 0);
    let mut chain = vec![gen.clone()];
    for k in 0..4u8 {
        let prev = chain.last().unwrap().txid;
        chain.push(tx(&[(prev, 0)], &[(900, tok(cat, 0x10, &[], max, &p2pkh(2 + k)))], 0));
    }
    let mut txs = vec![tx(&[], &[(5000, p2pkh(9))], 2)];
    txs.extend(chain.into_iter().rev());
    let b1 = block(g0.hash(), vec![cb1.clone()], 2);
    let b2 = block(b1.hash(), txs, 3);
    db.connect_blocks(p, &[g0, b1, b2]).unwrap();
    let e = entry(&db, p.chain_no, &cat.0).unwrap();
    assert_eq!((e.ft_minted, e.ft_live, e.coins, e.holders, e.txs), (max as u64, max as u64, 1, 1, 5));
}
