//! Algorithm-tagged hybrid post-quantum signatures and key encapsulation for
//! Freenet contracts, delegates and apps.
//!
//! - [`AlgId`]: the algorithm registry. Ids are raw `u16`s and are never reused.
//! - [`Tagged`], [`VerifyingKey`], [`Signature`], [`KemPublicKey`],
//!   [`KemCiphertext`]: the wire form `alg: u16 BE | len: u32 BE | bytes`, with
//!   an exact length per known algorithm and opaque carriage of unknown ones.
//! - [`SigningKeySet`], [`VerifyingKeySet`], [`SignatureSet`]: hybrid
//!   signatures, verified against a set of required algorithms that the
//!   verifier supplies.
//! - [`KemSecretKey`], [`encapsulate`]: hybrid X25519 + ML-KEM key
//!   encapsulation with deterministic encapsulation for delegates.
//! - [`key_set_id`]: a 32-byte hash of a verifying-key set, for contract
//!   parameters.
//!
//! # Stability
//!
//! Every byte this crate produces is a wire format: a contract or delegate
//! that depends on it gets a new code hash, and so a new key, whenever its
//! output or its code changes. Releases are rare and are never a dependency of
//! `freenet-stdlib` itself. `ml-kem`, `ml-dsa` and `slh-dsa` are pinned exactly;
//! applications that build contracts or delegates should commit their
//! `Cargo.lock` so the remaining dependencies do not move between builds.
//!
//! # Minimum Rust version
//!
//! 1.87, required by `ml-kem` and `ml-dsa` (freenet-stdlib itself needs only
//! 1.80).
//!
//! # WASM
//!
//! With default features the crate builds for `wasm32-unknown-unknown` and
//! links neither `getrandom` nor `rand`, which the node's WASM runtime cannot
//! instantiate. The `getrandom` feature adds OS-random key generation and
//! encapsulation for native clients only. The `slh-dsa` feature also builds
//! for `wasm32-unknown-unknown` without `getrandom` or `rand`. Verifying an
//! SLH-DSA-SHA2-128s signature is fast (about 1 ms in a native release build
//! on an x86-64 desktop), but signing is slow (about 0.75 s on the same
//! machine, and slower in WASM). The node stops a contract or delegate call
//! after 5 s by default, so signing with SLH-DSA in a delegate on a slow or
//! busy peer can fail.
//!
//! # Audit status
//!
//! The `ml-kem`, `ml-dsa` and `slh-dsa` crates this one builds on are final
//! releases, but each states upstream that it has never been independently
//! audited. This crate has not been audited either.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![no_std]

extern crate alloc;

pub mod alg;
pub mod kem;
pub mod sig;
pub mod tagged;

pub use alg::{contains_post_quantum, AlgId, Kind, HYBRID_DEFAULT};
#[cfg(feature = "getrandom")]
pub use kem::encapsulate_random;
pub use kem::{encapsulate, KemSecretKey, SharedKey, ENCAPS_COINS_LEN};
pub use sig::{key_set_id, signed_message, SignatureSet, SigningKeySet, VerifyingKeySet};
pub use tagged::{
    KemCiphertext, KemPublicKey, Signature, Tagged, VerifyingKey, HEADER_LEN, MAX_SET_ENTRIES,
    MAX_UNKNOWN_LEN,
};

/// Everything that can go wrong. Marked non-exhaustive so new rejection
/// reasons are not a breaking change.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The input ended inside a header or body.
    Truncated,
    /// Bytes followed a value that was decoded on its own.
    TrailingBytes,
    /// A known algorithm's body had the wrong length.
    BadLength {
        /// The algorithm.
        alg: AlgId,
        /// Its registered length for this kind.
        expected: usize,
        /// The length found.
        got: usize,
    },
    /// An unknown algorithm's body exceeded [`MAX_UNKNOWN_LEN`].
    UnknownTooLong {
        /// The algorithm.
        alg: AlgId,
        /// The declared length.
        len: usize,
    },
    /// Algorithm id `0x0000`, which is reserved.
    ReservedAlg,
    /// An id outside the id range of the kind expected (for example a KEM id
    /// in a signature set, or `0x0200`). See the [`alg` module docs](crate::alg).
    WrongKind {
        /// The algorithm.
        alg: AlgId,
        /// The kind expected.
        kind: Kind,
    },
    /// The algorithm is unknown, belongs to the wrong family for this
    /// operation, or is not compiled into this build.
    UnsupportedAlg(AlgId),
    /// A set held two entries for one algorithm.
    DuplicateAlg(AlgId),
    /// A set's entries were not in ascending algorithm order.
    NotSorted,
    /// A set held more than [`MAX_SET_ENTRIES`] entries.
    TooManyEntries,
    /// An empty required set passed to verification.
    EmptyRequiredSet,
    /// An empty algorithm list passed to key generation.
    EmptyAlgList,
    /// A signature outside the required set, rejected by
    /// [`VerifyingKeySet::verify_exact`].
    UnexpectedSignature(AlgId),

    /// An empty signing domain.
    EmptyDomain,
    /// A signing or key-set domain longer than `u32::MAX` bytes.
    DomainTooLong,
    /// A KEM context longer than `u32::MAX` bytes.
    ContextTooLong,
    /// A required algorithm had no key in the verifying-key set.
    MissingKey(AlgId),
    /// A required algorithm had no signature in the signature set.
    MissingSignature(AlgId),
    /// A required algorithm's signature did not verify.
    InvalidSignature(AlgId),
    /// A key failed its algorithm's own checks (Ed25519 point decoding or
    /// canonical encoding, FIPS 203 modulus or canonical-encoding check).
    InvalidKey(AlgId),
    /// An X25519 exchange produced the all-zero output (low-order point).
    NonContributoryX25519,
    /// A ciphertext's algorithm did not match the secret key's.
    AlgMismatch {
        /// The secret key's algorithm.
        expected: AlgId,
        /// The ciphertext's algorithm.
        got: AlgId,
    },
    /// Signing failed inside the algorithm.
    SigningFailed(AlgId),
    /// The OS random source failed.
    Randomness,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "freenet-crypto: {self:?}")
    }
}

impl core::error::Error for Error {}

/// Draw a fresh 32-byte seed from the OS. Never use in a contract or delegate.
#[cfg(feature = "getrandom")]
pub fn generate_seed() -> Result<zeroize::Zeroizing<[u8; 32]>, Error> {
    let mut seed = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut seed[..]).map_err(|_| Error::Randomness)?;
    Ok(seed)
}
