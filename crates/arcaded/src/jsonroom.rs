//! JSON from other arcades, read within a set room: many tiny values take far more memory than their text, so a limit
//! on the text alone doesn't say what reading it costs. What each value takes is counted while it is read, and the
//! reading stops once that passes the room given.

use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::cell::Cell;

/// What a value takes in memory, roughly and never less than it does: its place in the list holding it (a list's room
/// doubles as it grows), a list's first places, an object's first node, and each name in an object.
const VALUE: usize = 64;
const LIST: usize = 128;
const OBJECT: usize = 640;
const NAME: usize = 128;

/// `b` as JSON, refused once it would take more than `room` bytes of memory.
pub fn read(b: &[u8], room: usize) -> Result<Value, String> {
    let left = Cell::new(room);
    let mut d = serde_json::Deserializer::from_slice(b);
    let v = Within(&left).deserialize(&mut d).map_err(|e| e.to_string())?;
    d.end().map_err(|e| e.to_string())?;
    Ok(v)
}

/// What `v` takes, counted the same way.
pub fn cost(v: &Value) -> usize {
    VALUE
        + match v {
            Value::String(s) => s.len(),
            Value::Array(a) => LIST + a.iter().map(cost).sum::<usize>(),
            Value::Object(o) => OBJECT + o.iter().map(|(k, x)| NAME + k.len() + cost(x)).sum::<usize>(),
            _ => 0,
        }
}

#[derive(Clone, Copy)]
struct Within<'a>(&'a Cell<usize>);

impl Within<'_> {
    fn take<E: Error>(&self, n: usize) -> Result<(), E> {
        self.0.set(self.0.get().checked_sub(n).ok_or_else(|| E::custom("too many parts in one request"))?);
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for Within<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        self.take(VALUE)?;
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Within<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, x: bool) -> Result<Value, E> {
        Ok(x.into())
    }
    fn visit_i64<E>(self, x: i64) -> Result<Value, E> {
        Ok(x.into())
    }
    fn visit_u64<E>(self, x: u64) -> Result<Value, E> {
        Ok(x.into())
    }
    fn visit_f64<E>(self, x: f64) -> Result<Value, E> {
        Ok(x.into())
    }
    fn visit_str<E: Error>(self, s: &str) -> Result<Value, E> {
        self.take(s.len())?;
        Ok(s.into())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        self.take(LIST)?;
        let mut v = Vec::new();
        while let Some(x) = a.next_element_seed(self)? {
            v.push(x);
        }
        Ok(Value::Array(v))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        self.take(OBJECT)?;
        let mut m = Map::new();
        while let Some(k) = a.next_key::<String>()? {
            self.take(NAME + k.len())?;
            m.insert(k, a.next_value_seed(self)?);
        }
        Ok(Value::Object(m))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_as_serde_json_does_within_the_room() {
        let text = r#"{"a":[1,-2,3.5,1e400000,true,null,"xé\n"],"b":{"c":{}},"a2":18446744073709551615,"d":[[],[{}]]}"#;
        assert!(read(text.as_bytes(), 1 << 20).is_err(), "a number out of range, as serde_json has it");
        let text = text.replace("1e400000", "1e40");
        let v = read(text.as_bytes(), 1 << 20).unwrap();
        assert_eq!(v, serde_json::from_str::<Value>(&text).unwrap());
        // What is counted while reading is what `cost` counts, to the byte.
        let c = cost(&v);
        assert!(read(text.as_bytes(), c).is_ok());
        assert!(read(text.as_bytes(), c - 1).unwrap_err().contains("too many parts"));
        for bad in ["", "[1,2", "[1] x", "{\"a\":}", "nul"] {
            assert!(read(bad.as_bytes(), 1 << 20).is_err(), "{bad}");
        }
        assert!(read("[".repeat(100_000).as_bytes(), usize::MAX).is_err(), "nested too deep");
    }

    #[test]
    fn long_text_is_cheap_and_many_small_values_are_not() {
        let long = serde_json::json!(["x".repeat(1 << 20)]).to_string();
        assert!(read(long.as_bytes(), (1 << 20) + 1024).is_ok());
        let many = format!("[{}]", vec!["{}"; 10_000].join(","));
        assert!(many.len() < 32 * 1024);
        assert!(read(many.as_bytes(), 1 << 20).is_err());
    }
}
