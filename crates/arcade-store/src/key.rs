//! Key building. Integers are big-endian so keys sort numerically.

#[derive(Default, Clone)]
pub struct KeyBuf(Vec<u8>, bool);

/// The longest key a table takes: libmdbx's limit on 4 KiB pages (a store made on bigger pages takes longer ones, so
/// this is the limit everywhere: every arcade keeps the same rows). Text from a chain can be longer; a row whose key
/// would be is left out (arcade_chaindb's `Logged`), never a reason to refuse the block it came in.
pub const MAX_KEY: usize = 2022;

impl KeyBuf {
    pub fn new() -> Self {
        KeyBuf(Vec::with_capacity(48), false)
    }
    pub fn u8(mut self, v: u8) -> Self {
        self.0.push(v);
        self
    }
    pub fn u16(mut self, v: u16) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u32(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u64(mut self, v: u64) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn bytes(mut self, b: &[u8]) -> Self {
        self.0.extend_from_slice(b);
        self
    }
    /// Length-prefixed bytes (1-byte length), so variable fields don't run into the next. A field over 255 bytes has
    /// no such form: the key then comes out longer than [`MAX_KEY`], which no table holds (nothing is found under it
    /// and no row is kept).
    pub fn var(mut self, b: &[u8]) -> Self {
        self.1 |= b.len() > 255;
        self.0.push(b.len().min(255) as u8);
        self.0.extend_from_slice(b);
        self
    }
    pub fn done(mut self) -> Vec<u8> {
        if self.1 && self.0.len() <= MAX_KEY {
            self.0.resize(MAX_KEY + 1, 0xff);
        }
        self.0
    }
}

/// Read big-endian integers back out of a key or value.
pub fn be_u16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes(b[at..at + 2].try_into().unwrap())
}
pub fn be_u32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}
pub fn be_u64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn big_endian_sorts_numerically() {
        let a = KeyBuf::new().u32(255).done();
        let b = KeyBuf::new().u32(256).done();
        assert!(a < b);
        assert_eq!(be_u32(&b, 0), 256);
    }

    #[test]
    fn a_field_too_long_for_its_length_byte_makes_a_key_no_table_holds() {
        assert_eq!(KeyBuf::new().var(&[7; 255]).u8(1).done().len(), 257);
        assert!(KeyBuf::new().u16(3).var(&[7; 256]).u8(1).done().len() > MAX_KEY);
        assert!(KeyBuf::new().u16(3).var(&[7; 5000]).done().len() > MAX_KEY);
    }
}
