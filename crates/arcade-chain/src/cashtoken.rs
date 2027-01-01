//! CashTokens (Bitcoin Cash, May 2023; cashtokens.org, Bitcoin Cash Node primitives/token.{h,cpp}):
//! an output's script may start with a token prefix, ahead of the locking script:
//!
//!   0xEF <category: 32 bytes> <bitfield> [<compact size> <commitment>] [<compact size amount>]
//!
//! The category is the id of the transaction whose output 0 the creating transaction spent, in the
//! same byte order as an outpoint's txid. The bitfield's high nibble says what follows (0x10 an
//! amount of fungible tokens, 0x20 an NFT, 0x40 a commitment; 0x80 reserved), its low nibble the
//! NFT's capability (0 none, 1 mutable, 2 minting).
//!
//! On the wire and in the coin store the prefix stays part of the output's script bytes, as in
//! Bitcoin Cash Node's serialization. [`split`] reads it off. A script starting with 0xEF whose prefix
//! doesn't parse is [`Prefix::Unparseable`]: the whole blob is then the locking script, and the
//! output is invalid once tokens are on (bad-txns-vout-tokenprefix).

pub const PREFIX: u8 = 0xef;

pub const HAS_AMOUNT: u8 = 0x10;
pub const HAS_NFT: u8 = 0x20;
pub const HAS_COMMITMENT_LENGTH: u8 = 0x40;
pub const RESERVED: u8 = 0x80;

pub const MUTABLE: u8 = 0x01;
pub const MINTING: u8 = 0x02;

/// The longest commitment from May 2023 (Upgrade 9) and from May 2026 (Upgrade 12, "Layla").
pub const MAX_COMMITMENT_2023: usize = 40;
pub const MAX_COMMITMENT_2026: usize = 128;

/// Bitcoin Cash Node's serialize.h MAX_SIZE: the most a compact size may say for a byte string.
const MAX_SIZE: u64 = 0x0200_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub category: [u8; 32],
    pub bitfield: u8,
    /// Empty when the bitfield has no commitment.
    pub commitment: Vec<u8>,
    /// 0 when the bitfield has no amount.
    pub amount: i64,
}

impl Token {
    pub fn has_amount(&self) -> bool {
        self.bitfield & HAS_AMOUNT != 0
    }
    pub fn has_nft(&self) -> bool {
        self.bitfield & HAS_NFT != 0
    }
    pub fn has_commitment_length(&self) -> bool {
        self.bitfield & HAS_COMMITMENT_LENGTH != 0
    }
    pub fn capability(&self) -> u8 {
        self.bitfield & 0x0f
    }
    pub fn is_fungible_only(&self) -> bool {
        !self.has_nft()
    }
    pub fn is_immutable(&self) -> bool {
        self.has_nft() && self.capability() == 0
    }
    pub fn is_mutable(&self) -> bool {
        self.has_nft() && self.capability() == MUTABLE
    }
    pub fn is_minting(&self) -> bool {
        self.has_nft() && self.capability() == MINTING
    }
}

/// OutputData::IsValidBitfield.
pub fn valid_bitfield(b: u8) -> bool {
    let s = b & 0xf0;
    if s >= RESERVED || s == 0 {
        return false;
    }
    if b & 0x0f > 2 {
        return false;
    }
    let (nft, amount, commitment) = (b & HAS_NFT != 0, b & HAS_AMOUNT != 0, b & HAS_COMMITMENT_LENGTH != 0);
    if !nft && !amount {
        return false;
    }
    if !nft && (b & 0x0f != 0 || commitment) {
        return false;
    }
    true
}

/// What starts an output's script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prefix<'a> {
    /// No token prefix: the whole blob is the locking script.
    None,
    /// A token, and the locking script after it.
    Token(Token, &'a [u8]),
    /// 0xEF that doesn't parse as a token prefix: the whole blob is the locking script.
    Unparseable,
}

/// Read an output's script bytes (UnwrapScriptPubKey).
pub fn split(blob: &[u8]) -> Prefix<'_> {
    if blob.first() != Some(&PREFIX) {
        return Prefix::None;
    }
    match parse(&blob[1..]) {
        Some((t, used)) => Prefix::Token(t, &blob[1 + used..]),
        None => Prefix::Unparseable,
    }
}

/// The locking script of an output's script bytes: after a token prefix that parses, else all of them.
pub fn locking(blob: &[u8]) -> &[u8] {
    match split(blob) {
        Prefix::Token(_, l) => l,
        _ => blob,
    }
}

/// The token an output's script bytes carry, if any parses.
pub fn token(blob: &[u8]) -> Option<Token> {
    match split(blob) {
        Prefix::Token(t, _) => Some(t),
        _ => None,
    }
}

/// A canonical (shortest-form) compact size, as Bitcoin Cash Node's ReadCompactSize: the value and its length.
fn compact_size(b: &[u8]) -> Option<(u64, usize)> {
    let first = *b.first()?;
    let (v, n) = match first {
        0..=0xfc => (first as u64, 1),
        0xfd => (u16::from_le_bytes(b.get(1..3)?.try_into().ok()?) as u64, 3),
        0xfe => (u32::from_le_bytes(b.get(1..5)?.try_into().ok()?) as u64, 5),
        0xff => (u64::from_le_bytes(b.get(1..9)?.try_into().ok()?), 9),
    };
    let min = match n {
        1 => 0,
        3 => 0xfd,
        5 => 0x1_0000,
        _ => 0x1_0000_0000,
    };
    if v < min {
        return None;
    }
    Some((v, n))
}

/// The token data after the prefix byte (OutputData's SERIALIZE_METHODS): the token and how many bytes it took.
fn parse(b: &[u8]) -> Option<(Token, usize)> {
    let category: [u8; 32] = b.get(..32)?.try_into().ok()?;
    let bitfield = *b.get(32)?;
    if !valid_bitfield(bitfield) {
        return None;
    }
    let mut at = 33;
    let mut commitment = Vec::new();
    if bitfield & HAS_COMMITMENT_LENGTH != 0 {
        let (len, n) = compact_size(b.get(at..)?)?;
        if len > MAX_SIZE || len == 0 {
            return None;
        }
        at += n;
        let end = at.checked_add(len as usize)?;
        commitment = b.get(at..end)?.to_vec();
        at = end;
    }
    let mut amount = 0i64;
    if bitfield & HAS_AMOUNT != 0 {
        // CompactSizeFormatter<false>: no MAX_SIZE limit, but canonical.
        let (v, n) = compact_size(b.get(at..)?)?;
        if v == 0 || v > i64::MAX as u64 {
            return None;
        }
        amount = v as i64;
        at += n;
    }
    Some((Token { category, bitfield, commitment, amount }, at))
}

/// Write a token prefix and the locking script after it (WrapScriptPubKey).
pub fn wrap(t: &Token, locking: &[u8]) -> Vec<u8> {
    let mut o = vec![PREFIX];
    o.extend_from_slice(&t.category);
    o.push(t.bitfield);
    if t.has_commitment_length() {
        crate::encode::write_varint(&mut o, t.commitment.len() as u64);
        o.extend_from_slice(&t.commitment);
    }
    if t.has_amount() {
        crate::encode::write_varint(&mut o, t.amount as u64);
    }
    o.extend_from_slice(locking);
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn reads_an_amount_and_an_nft() {
        let cat = "aa".repeat(32);
        let b = hex(&format!("ef{cat}1001"));
        let Prefix::Token(t, rest) = split(&b) else { panic!() };
        assert_eq!((t.amount, t.has_nft(), rest.len()), (1, false, 0));
        let b = hex(&format!("ef{cat}6202cafe76a9"));
        let Prefix::Token(t, rest) = split(&b) else { panic!() };
        assert!(t.is_minting());
        assert_eq!((t.commitment.as_slice(), rest), (&[0xca, 0xfe][..], &[0x76, 0xa9][..]));
        assert_eq!(wrap(&t, rest), b);
    }

    #[test]
    fn refuses_bad_prefixes() {
        let cat = "bb".repeat(32);
        for bad in [
            format!("ef{cat}00"),       // no tokens
            format!("ef{cat}80"),       // reserved bit
            format!("ef{cat}13"),       // capability on a fungible-only token
            format!("ef{cat}23"),       // capability 3
            format!("ef{cat}6000"),     // empty commitment
            format!("ef{cat}1000"),     // amount 0
            format!("ef{cat}10fd0100"), // non-canonical amount
            format!("ef{cat}30ff0000000000000080"), // amount over i64::MAX
            format!("ef{}", "bb".repeat(31)), // short category
        ] {
            assert_eq!(split(&hex(&bad)), Prefix::Unparseable, "{bad}");
        }
        assert_eq!(split(&[0x76, 0xa9]), Prefix::None);
        assert_eq!(locking(&hex(&format!("ef{cat}00ac"))), hex(&format!("ef{cat}00ac")).as_slice());
    }
}

#[cfg(test)]
mod bchn_vectors {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// Bitcoin Cash Node's token_tests_prefix_{valid,invalid}.json: every valid prefix reads back as its data and
    /// writes back the same bytes; every invalid one doesn't parse.
    #[test]
    fn bitcoin_cash_node_prefix_vectors() {
        let valid: serde_json::Value = serde_json::from_str(include_str!("../testdata/bchn/token_tests_prefix_valid.json")).unwrap();
        let invalid: serde_json::Value = serde_json::from_str(include_str!("../testdata/bchn/token_tests_prefix_invalid.json")).unwrap();
        let (valid, invalid) = (valid.as_array().unwrap(), invalid.as_array().unwrap());
        assert_eq!((valid.len(), invalid.len()), (62, 55));
        for v in valid {
            let b = hex(v["prefix"].as_str().unwrap());
            let Prefix::Token(t, rest) = split(&b) else { panic!("{v}") };
            assert!(rest.is_empty(), "{v}");
            let d = &v["data"];
            // Shown as a txid is (bytes from the last), stored as an outpoint's txid.
            let mut cat = t.category;
            cat.reverse();
            assert_eq!(cat.to_vec(), hex(d["category"].as_str().unwrap()), "{v}");
            assert_eq!(t.amount.to_string(), d.get("amount").and_then(|a| a.as_str()).unwrap_or("0"), "{v}");
            match d.get("nft") {
                None => assert!(!t.has_nft(), "{v}"),
                Some(n) => {
                    assert!(t.has_nft(), "{v}");
                    assert_eq!(t.commitment, hex(n["commitment"].as_str().unwrap()), "{v}");
                    let cap = match t.capability() { 0 => "none", 1 => "mutable", _ => "minting" };
                    assert_eq!(cap, n["capability"].as_str().unwrap(), "{v}");
                }
            }
            assert_eq!(wrap(&t, &[]), b, "{v}");
        }
        for v in invalid {
            let b = hex(v["prefix"].as_str().unwrap());
            assert!(!matches!(split(&b), Prefix::Token(_, r) if r.is_empty()), "{v}");
        }
    }
}
