//! Script numbers (script.h CScriptNum, ScriptBigInt, FastBigNum; script_num_encoding.cpp): little-endian
//! sign-magnitude. Before May 2025 at most 8 bytes, every result checked to stay in (-2^63, 2^63); from May 2025 up
//! to 10,000 bytes, in [-(2^79999 - 1), 2^79999 - 1].

use crate::ScriptError;
use num_bigint::{BigInt, Sign};
use std::cmp::Ordering;

/// CScriptNum's 64-bit size (MAXIMUM_ELEMENT_SIZE_64_BIT).
pub const MAX_SIZE_64: usize = 8;
/// ScriptBigInt's size (MAXIMUM_ELEMENT_SIZE_BIG_INT).
pub const MAX_SIZE_BIG: usize = crate::may2025::MAX_SCRIPT_ELEMENT_SIZE;
/// The most bits a big number's magnitude may have (MAX_BIG_INT_BITS).
pub const MAX_BIG_BITS: u64 = MAX_SIZE_BIG as u64 * 8 - 1;

/// A script number: small ones as i64 (never i64::MIN), the rest big.
#[derive(Clone, Debug)]
pub enum Num {
    S(i64),
    B(BigInt),
}

impl Num {
    pub fn from_i64(x: i64) -> Num {
        if x == i64::MIN { Num::B(BigInt::from(x)) } else { Num::S(x) }
    }

    fn norm(b: BigInt) -> Num {
        match i64::try_from(&b) {
            Ok(x) if x != i64::MIN => Num::S(x),
            _ => Num::B(b),
        }
    }

    pub fn big(&self) -> BigInt {
        match self {
            Num::S(x) => BigInt::from(*x),
            Num::B(b) => b.clone(),
        }
    }

    pub fn is_zero(&self) -> bool {
        matches!(self, Num::S(0))
    }

    pub fn is_neg(&self) -> bool {
        match self {
            Num::S(x) => *x < 0,
            Num::B(b) => b.sign() == Sign::Minus,
        }
    }

    /// getint64: None when it doesn't fit.
    pub fn i64(&self) -> Option<i64> {
        match self {
            Num::S(x) => Some(*x),
            Num::B(b) => i64::try_from(b).ok(),
        }
    }

    /// getint32: clamped to the i32 range.
    pub fn i32_clamped(&self) -> i32 {
        match self {
            Num::S(x) => (*x).clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            Num::B(b) => {
                if b.sign() == Sign::Minus { i32::MIN } else { i32::MAX }
            }
        }
    }

    /// absValNumBits: bits of the magnitude, 1 for 0.
    pub fn abs_bits(&self) -> u64 {
        match self {
            Num::S(x) => (64 - x.unsigned_abs().leading_zeros() as u64).max(1),
            Num::B(b) => b.bits().max(1),
        }
    }

    /// The encoding (CScriptNum::serialize, BigInt::serialize): shortest little-endian sign-magnitude, 0 empty.
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Num::S(x) => encode_i64(*x),
            Num::B(b) => {
                let (sign, mut mag) = b.to_bytes_le();
                if sign == Sign::NoSign {
                    return vec![];
                }
                let neg = sign == Sign::Minus;
                if mag.last().unwrap() & 0x80 != 0 {
                    mag.push(if neg { 0x80 } else { 0 });
                } else if neg {
                    *mag.last_mut().unwrap() |= 0x80;
                }
                mag
            }
        }
    }

    pub fn cmp_num(&self, o: &Num) -> Ordering {
        match (self, o) {
            (Num::S(a), Num::S(b)) => a.cmp(b),
            _ => self.big().cmp(&o.big()),
        }
    }
}

pub fn encode_i64(value: i64) -> Vec<u8> {
    if value == 0 {
        return vec![];
    }
    let neg = value < 0;
    let mut abs = value.unsigned_abs();
    let mut r = Vec::with_capacity(9);
    while abs != 0 {
        r.push((abs & 0xff) as u8);
        abs >>= 8;
    }
    if r.last().unwrap() & 0x80 != 0 {
        r.push(if neg { 0x80 } else { 0 });
    } else if neg {
        *r.last_mut().unwrap() |= 0x80;
    }
    r
}

/// ScriptNumEncoding::IsMinimallyEncoded.
pub fn is_minimally_encoded(v: &[u8], max: usize) -> bool {
    if v.len() > max {
        return false;
    }
    if let Some(&last) = v.last() {
        if last & 0x7f == 0 && (v.len() <= 1 || v[v.len() - 2] & 0x80 == 0) {
            return false;
        }
    }
    true
}

/// ScriptNumEncoding::MinimallyEncode, in place; whether it changed.
pub fn minimally_encode(data: &mut Vec<u8>) -> bool {
    let Some(&last) = data.last() else { return false };
    if last & 0x7f != 0 {
        return false;
    }
    if data.len() == 1 {
        data.clear();
        return true;
    }
    if data[data.len() - 2] & 0x80 != 0 {
        return false;
    }
    let mut i = data.len() - 1;
    while i > 0 {
        if data[i - 1] != 0 {
            if data[i - 1] & 0x80 != 0 {
                data[i] = last;
                i += 1;
            } else {
                data[i - 1] |= last;
            }
            data.truncate(i);
            return true;
        }
        i -= 1;
    }
    data.clear();
    true
}

/// The range error for numbers of at most `max` bytes (throwIfInvalidScriptNumEncoding).
pub fn range_error(max: usize) -> ScriptError {
    match max.cmp(&MAX_SIZE_64) {
        Ordering::Greater => ScriptError::InvalidNumberRangeBigInt,
        Ordering::Equal => ScriptError::InvalidNumberRange64Bit,
        Ordering::Less => ScriptError::InvalidNumberRange32Bit,
    }
}

/// throwIfInvalidScriptNumEncoding.
pub fn check_encoding(v: &[u8], minimal: bool, max: usize) -> Result<(), ScriptError> {
    if v.len() > max {
        return Err(range_error(max));
    }
    if minimal && !is_minimally_encoded(v, max) {
        return Err(ScriptError::MinimalNum);
    }
    Ok(())
}

/// Read a number of at most `max` bytes (CScriptNum / ScriptBigInt constructors).
pub fn parse(v: &[u8], minimal: bool, max: usize) -> Result<Num, ScriptError> {
    check_encoding(v, minimal, max)?;
    if v.len() <= 8 {
        return Ok(Num::S(decode_i64(v)));
    }
    let neg = v[v.len() - 1] & 0x80 != 0;
    let mut mag = v.to_vec();
    *mag.last_mut().unwrap() &= 0x7f;
    let b = BigInt::from_bytes_le(if neg { Sign::Minus } else { Sign::Plus }, &mag);
    Ok(Num::norm(b))
}

/// CScriptNum::set_vch, for at most 8 bytes.
pub fn decode_i64(v: &[u8]) -> i64 {
    if v.is_empty() {
        return 0;
    }
    let mut r: u64 = 0;
    for (i, b) in v.iter().enumerate() {
        r |= (*b as u64) << (8 * i);
    }
    let top = 0x80u64 << (8 * (v.len() - 1));
    if r & top != 0 {
        -((r & !top) as i64)
    } else {
        r as i64
    }
}

/// Whether a big number is in the consensus range.
fn in_range(b: &BigInt) -> bool {
    b.bits() <= MAX_BIG_BITS
}

fn checked(r: Option<i64>, slow: impl FnOnce() -> BigInt, big: bool) -> Option<Num> {
    match r {
        Some(x) if x != i64::MIN => Some(Num::S(x)),
        _ if big => {
            let b = slow();
            in_range(&b).then(|| Num::norm(b))
        }
        _ => None,
    }
}

/// a + b, None out of range (safeAddInPlace).
pub fn add(a: &Num, b: &Num, big: bool) -> Option<Num> {
    if let (Num::S(x), Num::S(y)) = (a, b) {
        return checked(x.checked_add(*y), || a.big() + b.big(), big);
    }
    let r = a.big() + b.big();
    in_range(&r).then(|| Num::norm(r))
}

pub fn sub(a: &Num, b: &Num, big: bool) -> Option<Num> {
    if let (Num::S(x), Num::S(y)) = (a, b) {
        return checked(x.checked_sub(*y), || a.big() - b.big(), big);
    }
    let r = a.big() - b.big();
    in_range(&r).then(|| Num::norm(r))
}

pub fn mul(a: &Num, b: &Num, big: bool) -> Option<Num> {
    if let (Num::S(x), Num::S(y)) = (a, b) {
        return checked(x.checked_mul(*y), || a.big() * b.big(), big);
    }
    let r = a.big() * b.big();
    in_range(&r).then(|| Num::norm(r))
}

/// a / b, truncated toward zero (C++ and GMP's tdiv); b is not 0.
pub fn div(a: &Num, b: &Num) -> Num {
    match (a, b) {
        (Num::S(x), Num::S(y)) => Num::from_i64(x / y),
        _ => Num::norm(a.big() / b.big()),
    }
}

/// a % b, with a's sign; b is not 0.
pub fn rem(a: &Num, b: &Num) -> Num {
    match (a, b) {
        (Num::S(x), Num::S(y)) => Num::S(x % y),
        _ => Num::norm(a.big() % b.big()),
    }
}

pub fn neg(a: &Num) -> Num {
    match a {
        Num::S(x) => Num::S(-x),
        Num::B(b) => Num::norm(-b.clone()),
    }
}

/// checkedLeftShift (big numbers only): a * 2^bits, None past the range.
pub fn shl(a: &Num, bits: u64) -> Option<Num> {
    if a.is_zero() {
        return Some(Num::S(0));
    }
    if bits + a.abs_bits() > MAX_BIG_BITS {
        return None;
    }
    let r = a.big() << bits;
    in_range(&r).then(|| Num::norm(r))
}

/// checkedRightShift (big numbers only): a / 2^bits, rounded toward negative infinity.
pub fn shr(a: &Num, bits: u64) -> Option<Num> {
    if a.is_zero() {
        return Some(Num::S(0));
    }
    if bits >= a.abs_bits() {
        return Some(Num::S(if a.is_neg() { -1 } else { 0 }));
    }
    let r = a.big() >> bits;
    in_range(&r).then(|| Num::norm(r))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bchvm_num_round_trips() {
        for x in [0i64, 1, -1, 127, 128, -128, 255, -255, 256, i64::MAX, -i64::MAX, 0x7fff_ffff, -0x8000_0000] {
            let e = encode_i64(x);
            assert!(is_minimally_encoded(&e, 9), "{x}");
            assert_eq!(parse(&e, true, 9).unwrap().i64(), Some(x));
            assert_eq!(Num::B(BigInt::from(x)).encode(), e);
        }
        // Shifts round toward negative infinity.
        assert_eq!(shr(&Num::S(-1), 1).unwrap().i64(), Some(-1));
        assert_eq!(shr(&Num::S(-3), 1).unwrap().i64(), Some(-2));
        assert_eq!(shr(&Num::S(3), 1).unwrap().i64(), Some(1));
        assert_eq!(shr(&Num::S(-5), 100).unwrap().i64(), Some(-1));
        assert_eq!(rem(&Num::S(-7), &Num::S(2)).i64(), Some(-1));
        assert_eq!(div(&Num::S(-7), &Num::S(2)).i64(), Some(-3));
        // i64::MIN is out of the 64-bit range, a big number after May 2025.
        assert!(sub(&Num::S(-i64::MAX), &Num::S(1), false).is_none());
        assert!(sub(&Num::S(-i64::MAX), &Num::S(1), true).unwrap().encode().len() == 9);
        let mut v = vec![1, 0, 0, 0x80];
        assert!(minimally_encode(&mut v));
        assert_eq!(v, vec![0x81]);
        let mut v = vec![0xff, 0, 0];
        assert!(minimally_encode(&mut v));
        assert_eq!(v, vec![0xff, 0]);
    }
}
