//! The tagged wire form: `alg: u16 BE | len: u32 BE | bytes`.
//!
//! - A known algorithm must have exactly its registered length for the
//!   expected [`Kind`]; anything else is rejected.
//! - An unknown algorithm is kept as opaque bytes, up to
//!   [`MAX_UNKNOWN_LEN`]. It can be carried and re-encoded but never verifies,
//!   encapsulates or counts towards a required set.
//! - Id `0x0000` is reserved and always rejected.
//!
//! A set (of keys or signatures) is the concatenation of its entries in
//! strictly ascending algorithm order, with at most [`MAX_SET_ENTRIES`]
//! entries. Strict ordering makes the encoding canonical and rules out
//! duplicates.

use crate::{AlgId, Error, Kind};
use alloc::vec::Vec;

/// Bytes in the `alg | len` header.
pub const HEADER_LEN: usize = 6;
/// The largest body accepted for an algorithm id this build does not know.
/// Large enough for every standardised SLH-DSA signature (49,856 bytes at
/// SLH-DSA-256f), small enough to bound the work of carrying unknown entries.
pub const MAX_UNKNOWN_LEN: usize = 64 * 1024;
/// The most entries a key or signature set may hold.
pub const MAX_SET_ENTRIES: usize = 16;

/// An algorithm id plus a body whose length has been checked for its [`Kind`].
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Tagged {
    alg: AlgId,
    bytes: Vec<u8>,
}

impl core::fmt::Debug for Tagged {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Tagged({:?}, {} bytes)", self.alg, self.bytes.len())
    }
}

fn check_len(kind: Kind, alg: AlgId, len: usize) -> Result<(), Error> {
    if alg.0 == 0 {
        return Err(Error::ReservedAlg);
    }
    match crate::alg::exact_len(alg, kind)? {
        Some(expected) if expected != len => Err(Error::BadLength {
            alg,
            expected,
            got: len,
        }),
        Some(_) => Ok(()),
        None if len > MAX_UNKNOWN_LEN => Err(Error::UnknownTooLong { alg, len }),
        None => Ok(()),
    }
}

/// Per-algorithm body checks that make the encoding unique per value.
/// Ed25519 verifying keys must decode to a point and re-encode to the same
/// bytes, so one key cannot appear under two encodings (and two
/// `key_set_id`s). ML-DSA and SLH-DSA verifying keys have no non-canonical
/// encodings.
fn check_body(kind: Kind, alg: AlgId, body: &[u8]) -> Result<(), Error> {
    if kind == Kind::VerifyingKey && alg == AlgId::ED25519 {
        let arr: [u8; 32] = body.try_into().expect("length checked first");
        let canonical = ed25519_dalek::VerifyingKey::from_bytes(&arr)
            .map(|k| k.to_edwards().compress().to_bytes() == arr)
            .unwrap_or(false);
        if !canonical {
            return Err(Error::InvalidKey(alg));
        }
    }
    Ok(())
}

impl Tagged {
    /// Wrap `bytes` as a value of `kind` under `alg`, checking its length.
    pub fn new(kind: Kind, alg: AlgId, bytes: Vec<u8>) -> Result<Self, Error> {
        check_len(kind, alg, bytes.len())?;
        check_body(kind, alg, &bytes)?;
        Ok(Self { alg, bytes })
    }

    /// Decode one tagged value from the front of `input`, returning it and
    /// the remaining bytes.
    pub fn decode_prefix(kind: Kind, input: &[u8]) -> Result<(Self, &[u8]), Error> {
        if input.len() < HEADER_LEN {
            return Err(Error::Truncated);
        }
        let alg = AlgId(u16::from_be_bytes([input[0], input[1]]));
        let len = u32::from_be_bytes([input[2], input[3], input[4], input[5]]);
        // Checked before slicing so a huge declared length is rejected
        // without being trusted.
        let len = usize::try_from(len).map_err(|_| Error::Truncated)?;
        check_len(kind, alg, len)?;
        let body = &input[HEADER_LEN..];
        if body.len() < len {
            return Err(Error::Truncated);
        }
        let (bytes, rest) = body.split_at(len);
        check_body(kind, alg, bytes)?;
        Ok((
            Self {
                alg,
                bytes: bytes.to_vec(),
            },
            rest,
        ))
    }

    /// Decode exactly one tagged value; trailing bytes are an error.
    pub fn decode(kind: Kind, input: &[u8]) -> Result<Self, Error> {
        let (v, rest) = Self::decode_prefix(kind, input)?;
        if !rest.is_empty() {
            return Err(Error::TrailingBytes);
        }
        Ok(v)
    }

    /// Append the encoding to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.alg.0.to_be_bytes());
        // Lengths are bounded by MAX_UNKNOWN_LEN or a registry length.
        out.extend_from_slice(&(self.bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.bytes);
    }

    /// The encoding as a new vector.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.bytes.len());
        self.encode_into(&mut out);
        out
    }

    /// The algorithm id.
    pub fn alg(&self) -> AlgId {
        self.alg
    }

    /// The body, without the header.
    pub fn body(&self) -> &[u8] {
        &self.bytes
    }
}

/// Decode a set: entries in strictly ascending algorithm order.
pub(crate) fn decode_set(kind: Kind, mut input: &[u8]) -> Result<Vec<Tagged>, Error> {
    let mut out: Vec<Tagged> = Vec::new();
    while !input.is_empty() {
        if out.len() == MAX_SET_ENTRIES {
            return Err(Error::TooManyEntries);
        }
        let (v, rest) = Tagged::decode_prefix(kind, input)?;
        if let Some(prev) = out.last() {
            if v.alg == prev.alg {
                return Err(Error::DuplicateAlg(v.alg));
            }
            if v.alg < prev.alg {
                return Err(Error::NotSorted);
            }
        }
        out.push(v);
        input = rest;
    }
    Ok(out)
}

/// Sort entries by algorithm and reject duplicates and oversized sets.
pub(crate) fn canonicalize(mut entries: Vec<Tagged>) -> Result<Vec<Tagged>, Error> {
    if entries.len() > MAX_SET_ENTRIES {
        return Err(Error::TooManyEntries);
    }
    entries.sort_by_key(|e| e.alg);
    for w in entries.windows(2) {
        if w[0].alg == w[1].alg {
            return Err(Error::DuplicateAlg(w[0].alg));
        }
    }
    Ok(entries)
}

pub(crate) fn encode_set(entries: &[Tagged]) -> Vec<u8> {
    let mut out = Vec::new();
    for e in entries {
        e.encode_into(&mut out);
    }
    out
}

/// Serde as a byte string of the encoding, decoded with the same checks as
/// `from_bytes`.
#[cfg(feature = "serde")]
macro_rules! serde_via_bytes {
    ($ty:ty) => {
        impl serde::Serialize for $ty {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_bytes(&self.to_bytes())
            }
        }
        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> serde::de::Visitor<'de> for V {
                    type Value = $ty;
                    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                        f.write_str("tagged bytes")
                    }
                    fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<$ty, E> {
                        <$ty>::from_bytes(v).map_err(E::custom)
                    }
                    fn visit_seq<A: serde::de::SeqAccess<'de>>(
                        self,
                        mut seq: A,
                    ) -> Result<$ty, A::Error> {
                        // Formats without a native byte type (JSON) encode
                        // bytes as a sequence. Bound it before allocating.
                        let mut buf = alloc::vec::Vec::new();
                        while let Some(b) = seq.next_element::<u8>()? {
                            if buf.len() >= $crate::tagged::MAX_SERDE_LEN {
                                return Err(serde::de::Error::custom("tagged value too long"));
                            }
                            buf.push(b);
                        }
                        <$ty>::from_bytes(&buf).map_err(serde::de::Error::custom)
                    }
                }
                // Not `deserialize_bytes`: ciborium then rejects any byte
                // string longer than its scratch buffer (4096 bytes in
                // `from_reader`), which an ML-DSA-87 signature exceeds.
                d.deserialize_byte_buf(V)
            }
        }
    };
}

#[cfg(feature = "serde")]
pub(crate) const MAX_SERDE_LEN: usize = MAX_SET_ENTRIES * (HEADER_LEN + MAX_UNKNOWN_LEN);

#[cfg(feature = "serde")]
pub(crate) use serde_via_bytes;

macro_rules! tagged_type {
    ($(#[$m:meta])* $name:ident, $kind:expr) => {
        $(#[$m])*
        #[derive(Clone, PartialEq, Eq, Hash, Debug)]
        pub struct $name(Tagged);

        impl $name {
            /// The [`Kind`] of this type.
            pub const KIND: Kind = $kind;

            /// Wrap a raw body under `alg`, checking its length.
            pub fn new(alg: AlgId, body: Vec<u8>) -> Result<Self, Error> {
                Tagged::new(Self::KIND, alg, body).map(Self)
            }
            /// Decode from the tagged wire form.
            pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
                Tagged::decode(Self::KIND, bytes).map(Self)
            }
            /// Encode to the tagged wire form.
            pub fn to_bytes(&self) -> Vec<u8> {
                self.0.to_bytes()
            }
            /// The algorithm id.
            pub fn alg(&self) -> AlgId {
                self.0.alg()
            }
            /// The body, without the header.
            pub fn body(&self) -> &[u8] {
                self.0.body()
            }
            /// The underlying tagged value.
            pub fn as_tagged(&self) -> &Tagged {
                &self.0
            }
            #[allow(dead_code)]
            pub(crate) fn from_tagged(t: Tagged) -> Self {
                Self(t)
            }
        }

        #[cfg(feature = "serde")]
        serde_via_bytes!($name);
    };
}

tagged_type!(
    /// A tagged signature verifying key.
    VerifyingKey,
    Kind::VerifyingKey
);
tagged_type!(
    /// A tagged signature.
    Signature,
    Kind::Signature
);
tagged_type!(
    /// A tagged hybrid KEM public key. Only its length is checked on decode;
    /// [`KemPublicKey::validate`] (and every encapsulation) also runs the
    /// FIPS 203 and X25519 checks.
    KemPublicKey,
    Kind::KemPublicKey
);
tagged_type!(
    /// A tagged hybrid KEM ciphertext.
    KemCiphertext,
    Kind::KemCiphertext
);
