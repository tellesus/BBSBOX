// SPDX-License-Identifier: AGPL-3.0-or-later
//! Byte strings that serialize as CBOR bstr rather than integer arrays.
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bytes(pub Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}
impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Bytes;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a byte string")
            }
            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Bytes, E> {
                Ok(Bytes(v.to_vec()))
            }
            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Bytes, E> {
                Ok(Bytes(v))
            }
        }
        // ciborium only yields byte strings longer than its scratch buffer through byte_buf.
        deserializer.deserialize_byte_buf(Visitor)
    }
}
impl From<Vec<u8>> for Bytes {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}
impl Bytes {
    pub fn array<const N: usize>(&self) -> Option<[u8; N]> {
        self.0.as_slice().try_into().ok()
    }
}

/// CBOR encoding helpers shared by the exchange and Pigeon formats.
pub fn encode<T: Serialize>(value: &T) -> crate::Result<Vec<u8>> {
    let mut out = Vec::new();
    ciborium::into_writer(value, &mut out).map_err(|e| crate::Error::Encoding(e.to_string()))?;
    Ok(out)
}
/// Decodes CBOR with a hard input bound checked before parsing.
pub fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8], max: usize) -> crate::Result<T> {
    if bytes.len() > max {
        return Err(crate::Error::Protocol("message_too_large"));
    }
    ciborium::from_reader(bytes).map_err(|e| crate::Error::Encoding(e.to_string()))
}
