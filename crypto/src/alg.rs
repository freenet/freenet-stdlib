//! The algorithm id registry.
//!
//! An [`AlgId`] is a raw `u16`, never a serde enum, so code that predates an
//! algorithm can still carry values tagged with it as opaque bytes instead of
//! failing to decode the whole structure around them.
//!
//! **Ids are never reused.** A retired algorithm keeps its id forever, and a
//! new algorithm always gets a fresh one. Changing the meaning of an id would
//! let old signatures or ciphertexts be reinterpreted under a different
//! algorithm.
//!
//! | Id       | Algorithm                          | Public key | Signature / ciphertext |
//! |----------|------------------------------------|-----------:|-----------------------:|
//! | `0x0000` | reserved, never valid              |            |                        |
//! | `0x0001` | Ed25519                            |         32 |                     64 |
//! | `0x0002` | ML-DSA-65 (FIPS 204)               |      1,952 |                  3,309 |
//! | `0x0003` | ML-DSA-87 (FIPS 204)               |      2,592 |                  4,627 |
//! | `0x0004` | SLH-DSA-SHA2-128s (FIPS 205)       |         32 |                  7,856 |
//! | `0x0101` | X25519 + ML-KEM-768 hybrid KEM     |      1,216 |                  1,120 |
//! | `0x0102` | X25519 + ML-KEM-1024 hybrid KEM    |      1,600 |                  1,600 |
//!
//! Signature algorithms use `0x0001..=0x00ff` and KEMs use `0x0101..=0x01ff`.
//! The ranges are enforced on decode, including for unknown ids, so an id
//! registered later can never turn bytes that decode today into a
//! wrong-kind error. Every other id (`0x0000`, `0x0100`, `0x0200..`) is
//! rejected. SLH-DSA has a reserved id and a known length in every build, but
//! signing and verifying with it needs the `slh-dsa` feature.

use core::fmt;

/// A 16-bit algorithm identifier. See the [`alg` module docs](crate::alg) for the registry.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AlgId(pub u16);

impl AlgId {
    /// Ed25519 (RFC 8032), verified with `verify_strict`.
    pub const ED25519: AlgId = AlgId(0x0001);
    /// ML-DSA-65 (FIPS 204), pure mode, empty FIPS 204 context.
    pub const ML_DSA_65: AlgId = AlgId(0x0002);
    /// ML-DSA-87 (FIPS 204), pure mode, empty FIPS 204 context.
    pub const ML_DSA_87: AlgId = AlgId(0x0003);
    /// SLH-DSA-SHA2-128s (FIPS 205), pure mode, empty FIPS 205 context.
    /// Usable only with the `slh-dsa` feature.
    pub const SLH_DSA_SHA2_128S: AlgId = AlgId(0x0004);
    /// X25519 + ML-KEM-768 hybrid KEM with a SHA3-256 combiner.
    pub const X25519_ML_KEM_768: AlgId = AlgId(0x0101);
    /// X25519 + ML-KEM-1024 hybrid KEM with a SHA3-256 combiner.
    pub const X25519_ML_KEM_1024: AlgId = AlgId(0x0102);

    /// Whether this is a post-quantum signature algorithm (ML-DSA or SLH-DSA).
    pub fn is_post_quantum_signature(self) -> bool {
        matches!(
            self,
            AlgId::ML_DSA_65 | AlgId::ML_DSA_87 | AlgId::SLH_DSA_SHA2_128S
        )
    }

    /// Human-readable name, or `None` for an id this build does not know.
    pub fn name(self) -> Option<&'static str> {
        info(self).map(|i| i.name)
    }

    /// Whether this build can sign/verify or encapsulate/decapsulate with
    /// this algorithm. False for unknown ids and for SLH-DSA without the
    /// `slh-dsa` feature.
    pub fn is_supported(self) -> bool {
        match info(self) {
            Some(i) => i.supported,
            None => false,
        }
    }
}

impl fmt::Debug for AlgId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(n) => write!(f, "AlgId(0x{:04x} {n})", self.0),
            None => write!(f, "AlgId(0x{:04x} unknown)", self.0),
        }
    }
}

impl fmt::Display for AlgId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// The recommended required set for hybrid signatures: Ed25519 plus
/// ML-DSA-65. Use ML-DSA-87 instead of (or as well as) ML-DSA-65 where size
/// does not matter.
pub const HYBRID_DEFAULT: &[AlgId] = &[AlgId::ED25519, AlgId::ML_DSA_65];

/// Whether `required` contains at least one post-quantum signature algorithm.
///
/// Check this whenever a required set comes from configuration, and before
/// accepting a change to it: a set without one (`&[AlgId::ED25519]`) gives no
/// protection against a quantum forger.
pub fn contains_post_quantum(required: &[AlgId]) -> bool {
    required.iter().any(|a| a.is_post_quantum_signature())
}

/// What a tagged value is. The same algorithm id has a different exact length
/// for its public key and its signature or ciphertext, so every decode states
/// which kind it expects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A signature verifying key.
    VerifyingKey,
    /// A signature.
    Signature,
    /// A KEM public (encapsulation) key.
    KemPublicKey,
    /// A KEM ciphertext.
    KemCiphertext,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    Signature,
    Kem,
}

pub(crate) struct AlgInfo {
    pub name: &'static str,
    pub family: Family,
    /// Public key length (verifying key or KEM public key).
    pub public_len: usize,
    /// Signature or ciphertext length.
    pub output_len: usize,
    pub supported: bool,
}

pub(crate) fn info(alg: AlgId) -> Option<&'static AlgInfo> {
    const fn sig(name: &'static str, pk: usize, sig: usize, supported: bool) -> AlgInfo {
        AlgInfo {
            name,
            family: Family::Signature,
            public_len: pk,
            output_len: sig,
            supported,
        }
    }
    const fn kem(name: &'static str, pk: usize, ct: usize) -> AlgInfo {
        AlgInfo {
            name,
            family: Family::Kem,
            public_len: pk,
            output_len: ct,
            supported: true,
        }
    }
    static ED25519: AlgInfo = sig("Ed25519", 32, 64, true);
    static ML_DSA_65: AlgInfo = sig("ML-DSA-65", 1952, 3309, true);
    static ML_DSA_87: AlgInfo = sig("ML-DSA-87", 2592, 4627, true);
    static SLH_DSA_128S: AlgInfo = sig("SLH-DSA-SHA2-128s", 32, 7856, cfg!(feature = "slh-dsa"));
    static KEM_768: AlgInfo = kem("X25519+ML-KEM-768", 32 + 1184, 32 + 1088);
    static KEM_1024: AlgInfo = kem("X25519+ML-KEM-1024", 32 + 1568, 32 + 1568);
    match alg {
        AlgId::ED25519 => Some(&ED25519),
        AlgId::ML_DSA_65 => Some(&ML_DSA_65),
        AlgId::ML_DSA_87 => Some(&ML_DSA_87),
        AlgId::SLH_DSA_SHA2_128S => Some(&SLH_DSA_128S),
        AlgId::X25519_ML_KEM_768 => Some(&KEM_768),
        AlgId::X25519_ML_KEM_1024 => Some(&KEM_1024),
        _ => None,
    }
}

impl Kind {
    pub(crate) fn family(self) -> Family {
        match self {
            Kind::VerifyingKey | Kind::Signature => Family::Signature,
            Kind::KemPublicKey | Kind::KemCiphertext => Family::Kem,
        }
    }
}

/// The exact length of a value of `kind` under `alg`.
///
/// `Ok(None)` means the id is unknown to this build, so the value may only be
/// carried as opaque bytes. `Err` means the id is known but belongs to the
/// other family (for example a KEM id in a signature slot).
pub(crate) fn exact_len(alg: AlgId, kind: Kind) -> Result<Option<usize>, crate::Error> {
    let in_range = match kind.family() {
        Family::Signature => (0x0001..=0x00ff).contains(&alg.0),
        Family::Kem => (0x0101..=0x01ff).contains(&alg.0),
    };
    if !in_range {
        return Err(crate::Error::WrongKind { alg, kind });
    }
    let Some(i) = info(alg) else {
        return Ok(None);
    };
    if i.family != kind.family() {
        return Err(crate::Error::WrongKind { alg, kind });
    }
    Ok(Some(match kind {
        Kind::VerifyingKey | Kind::KemPublicKey => i.public_len,
        Kind::Signature | Kind::KemCiphertext => i.output_len,
    }))
}
