//! Hybrid signatures: key sets, signature sets, and verification against a
//! verifier-supplied set of required algorithms.
//!
//! # Signed message
//!
//! Each algorithm signs
//!
//! ```text
//! len(domain) as u32 BE || domain || alg as u16 BE || payload
//! ```
//!
//! The domain names the application and purpose (for example
//! `b"myapp room-state v2"`) and must not be empty. The algorithm id is inside
//! the signed bytes, so a signature cannot be presented under another id.
//! ML-DSA and SLH-DSA are used in pure mode with an empty FIPS context string;
//! the domain above does that job.
//!
//! # Signing-key derivation
//!
//! [`SigningKeySet::from_seed`] derives each algorithm's key from one 32-byte
//! master seed. Persisted seeds depend on this, so it is fixed:
//!
//! 1. `okm` is the first 48 bytes of BLAKE3 extended output in `derive_key`
//!    mode, with context string `freenet-crypto v1 2026-12 signing-key seed`
//!    and key material = `alg as u16 BE || seed` (34 bytes).
//! 2. Ed25519: `okm[0..32]` is the RFC 8032 secret key.
//! 3. ML-DSA-65 and ML-DSA-87: `okm[0..32]` is the seed `ξ` passed to
//!    `ML-DSA.KeyGen_internal` (FIPS 204).
//! 4. SLH-DSA-SHA2-128s: `SK.seed = okm[0..16]`, `SK.prf = okm[16..32]`,
//!    `PK.seed = okm[32..48]`, passed to `slh_keygen_internal` (FIPS 205).
//!
//! The remaining bytes of `okm` are unused for Ed25519 and ML-DSA.
//!
//! # Verification policy
//!
//! [`VerifyingKeySet::verify`] takes the required algorithms from the caller
//! (contract parameters or owner-signed configuration), never from the
//! signature set. Every required algorithm must have a key and a valid
//! signature. Signatures under algorithms that are not required, including
//! unknown ones, are ignored. [`VerifyingKeySet::verify_exact`] instead
//! rejects any signature outside the required set.
//!
//! Use [`HYBRID_DEFAULT`](crate::HYBRID_DEFAULT) unless there is a reason not
//! to, and check any configured required set with
//! [`contains_post_quantum`](crate::contains_post_quantum): a change to the
//! required set must never drop the last post-quantum algorithm.
//!
//! # What a signature set does not bind
//!
//! - **Other entries.** Each signature covers only its own algorithm's
//!   message. Anyone can strip a signature that is not required, or add
//!   entries under other ids (up to [`MAX_SET_ENTRIES`](crate::MAX_SET_ENTRIES)
//!   of up to [`MAX_UNKNOWN_LEN`](crate::MAX_UNKNOWN_LEN) bytes each), without
//!   breaking [`verify`](VerifyingKeySet::verify). So one signed payload has
//!   many valid encoded sets. A contract that stores or hashes the encoded set
//!   should use [`verify_exact`](VerifyingKeySet::verify_exact).
//! - **The other keys.** Nothing ties the Ed25519 key to the ML-DSA key: a
//!   verifying-key set can be assembled from components of different
//!   identities. An identity is its [`key_set_id`], and a verifier must check
//!   the keys it is given against that id.

use crate::tagged::{canonicalize, decode_set, encode_set, Tagged};
use crate::{AlgId, Error, Kind, Signature, VerifyingKey};
use alloc::boxed::Box;
use alloc::vec::Vec;
use zeroize::Zeroizing;

/// BLAKE3 `derive_key` context for per-algorithm signing seeds.
const SIGNING_SEED_CONTEXT: &str = "freenet-crypto v1 2026-12 signing-key seed";
/// BLAKE3 `derive_key` context for [`key_set_id`].
const KEY_SET_ID_CONTEXT: &str = "freenet-crypto v1 2026-12 key-set-id";

enum SigningKey {
    Ed25519(Box<ed25519_dalek::SigningKey>),
    MlDsa65(Box<ml_dsa::SigningKey<ml_dsa::MlDsa65>>),
    MlDsa87(Box<ml_dsa::SigningKey<ml_dsa::MlDsa87>>),
    #[cfg(feature = "slh-dsa")]
    SlhDsa128s(Box<slh_dsa::SigningKey<slh_dsa::Sha2_128s>>),
}

/// Derive `out.len()` bytes of key material for `alg` from the master seed.
fn derive_seed(seed: &[u8; 32], alg: AlgId, out: &mut [u8]) {
    let mut h = blake3::Hasher::new_derive_key(SIGNING_SEED_CONTEXT);
    h.update(&alg.0.to_be_bytes());
    h.update(seed);
    let mut reader = h.finalize_xof();
    reader.fill(out);
    zeroize::Zeroize::zeroize(&mut reader);
    zeroize::Zeroize::zeroize(&mut h);
}

impl SigningKey {
    fn from_seed(seed: &[u8; 32], alg: AlgId) -> Result<Self, Error> {
        let mut k = Zeroizing::new([0u8; 48]);
        derive_seed(seed, alg, &mut k[..]);
        let mut k32 = Zeroizing::new([0u8; 32]);
        k32.copy_from_slice(&k[..32]);
        let ml_seed: Zeroizing<ml_dsa::Seed> = Zeroizing::new((*k32).into());
        Ok(match alg {
            AlgId::ED25519 => {
                SigningKey::Ed25519(Box::new(ed25519_dalek::SigningKey::from_bytes(&k32)))
            }
            AlgId::ML_DSA_65 => {
                SigningKey::MlDsa65(Box::new(ml_dsa::SigningKey::from_seed(&ml_seed)))
            }
            AlgId::ML_DSA_87 => {
                SigningKey::MlDsa87(Box::new(ml_dsa::SigningKey::from_seed(&ml_seed)))
            }
            #[cfg(feature = "slh-dsa")]
            AlgId::SLH_DSA_SHA2_128S => SigningKey::SlhDsa128s(Box::new(
                slh_dsa::SigningKey::slh_keygen_internal(&k[..16], &k[16..32], &k[32..48]),
            )),
            other => return Err(Error::UnsupportedAlg(other)),
        })
    }

    fn alg(&self) -> AlgId {
        match self {
            SigningKey::Ed25519(_) => AlgId::ED25519,
            SigningKey::MlDsa65(_) => AlgId::ML_DSA_65,
            SigningKey::MlDsa87(_) => AlgId::ML_DSA_87,
            #[cfg(feature = "slh-dsa")]
            SigningKey::SlhDsa128s(_) => AlgId::SLH_DSA_SHA2_128S,
        }
    }

    fn verifying_key(&self) -> VerifyingKey {
        use ml_dsa::signature::Keypair;
        let body = match self {
            SigningKey::Ed25519(k) => k.verifying_key().to_bytes().to_vec(),
            SigningKey::MlDsa65(k) => k.verifying_key().encode().to_vec(),
            SigningKey::MlDsa87(k) => k.verifying_key().encode().to_vec(),
            #[cfg(feature = "slh-dsa")]
            SigningKey::SlhDsa128s(k) => k.as_ref().as_ref().to_bytes().to_vec(),
        };
        VerifyingKey::new(self.alg(), body).expect("registry length matches the algorithm")
    }

    fn sign(&self, msg: &[u8]) -> Result<Signature, Error> {
        let alg = self.alg();
        let body = match self {
            SigningKey::Ed25519(k) => {
                use ed25519_dalek::Signer;
                k.sign(msg).to_bytes().to_vec()
            }
            // Deterministic signing (FIPS 204's optional variant): delegates
            // have no RNG and replicas must produce identical bytes.
            SigningKey::MlDsa65(k) => k
                .expanded_key()
                .sign_deterministic(msg, b"")
                .map_err(|_| Error::SigningFailed(alg))?
                .encode()
                .to_vec(),
            SigningKey::MlDsa87(k) => k
                .expanded_key()
                .sign_deterministic(msg, b"")
                .map_err(|_| Error::SigningFailed(alg))?
                .encode()
                .to_vec(),
            #[cfg(feature = "slh-dsa")]
            SigningKey::SlhDsa128s(k) => k
                .try_sign_with_context(msg, b"", None)
                .map_err(|_| Error::SigningFailed(alg))?
                .to_bytes()
                .to_vec(),
        };
        Ok(Signature::new(alg, body).expect("registry length matches the algorithm"))
    }
}

/// The bytes each algorithm signs. See the [`sig` module docs](crate::sig).
pub fn signed_message(domain: &[u8], alg: AlgId, payload: &[u8]) -> Result<Vec<u8>, Error> {
    if domain.is_empty() {
        return Err(Error::EmptyDomain);
    }
    let dlen = u32::try_from(domain.len()).map_err(|_| Error::DomainTooLong)?;
    let mut m = Vec::with_capacity(4 + domain.len() + 2 + payload.len());
    m.extend_from_slice(&dlen.to_be_bytes());
    m.extend_from_slice(domain);
    m.extend_from_slice(&alg.0.to_be_bytes());
    m.extend_from_slice(payload);
    Ok(m)
}

fn verify_one(key: &VerifyingKey, sig: &Signature, msg: &[u8]) -> Result<(), Error> {
    let alg = key.alg();
    let bad = Error::InvalidSignature(alg);
    match alg {
        AlgId::ED25519 => {
            let pk: &[u8; 32] = key.body().try_into().map_err(|_| Error::InvalidKey(alg))?;
            let pk =
                ed25519_dalek::VerifyingKey::from_bytes(pk).map_err(|_| Error::InvalidKey(alg))?;
            let s = ed25519_dalek::Signature::from_slice(sig.body()).map_err(|_| bad.clone())?;
            pk.verify_strict(msg, &s).map_err(|_| bad)
        }
        AlgId::ML_DSA_65 => verify_ml_dsa::<ml_dsa::MlDsa65>(key, sig, msg),
        AlgId::ML_DSA_87 => verify_ml_dsa::<ml_dsa::MlDsa87>(key, sig, msg),
        #[cfg(feature = "slh-dsa")]
        AlgId::SLH_DSA_SHA2_128S => {
            use slh_dsa::{Sha2_128s, Signature as S, VerifyingKey as V};
            let pk = V::<Sha2_128s>::try_from(key.body()).map_err(|_| Error::InvalidKey(alg))?;
            let s = S::<Sha2_128s>::try_from(sig.body()).map_err(|_| bad.clone())?;
            pk.try_verify_with_context(msg, b"", &s).map_err(|_| bad)
        }
        other => Err(Error::UnsupportedAlg(other)),
    }
}

fn verify_ml_dsa<P: ml_dsa::MlDsaParams>(
    key: &VerifyingKey,
    sig: &Signature,
    msg: &[u8],
) -> Result<(), Error> {
    let alg = key.alg();
    let enc = ml_dsa::EncodedVerifyingKey::<P>::try_from(key.body())
        .map_err(|_| Error::InvalidKey(alg))?;
    let pk = ml_dsa::VerifyingKey::<P>::decode(&enc);
    let s =
        ml_dsa::Signature::<P>::try_from(sig.body()).map_err(|_| Error::InvalidSignature(alg))?;
    if pk.verify_with_context(msg, b"", &s) {
        Ok(())
    } else {
        Err(Error::InvalidSignature(alg))
    }
}

/// Signing keys for one hybrid identity, derived from a 32-byte master seed.
///
/// Persist the seed, not the keys: [`SigningKeySet::from_seed`] recreates the
/// same keys every time. Each algorithm's key comes from its own BLAKE3
/// `derive_key` output, so the keys are independent of each other and of
/// [`KemSecretKey`](crate::KemSecretKey)s derived from the same seed.
pub struct SigningKeySet {
    keys: Vec<SigningKey>,
}

impl core::fmt::Debug for SigningKeySet {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SigningKeySet")
            .field("algs", &self.algs().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl SigningKeySet {
    /// Derive keys for `algs` from `seed`. `algs` must be non-empty, contain
    /// no duplicates, and name only signature algorithms supported by this
    /// build.
    pub fn from_seed(seed: &[u8; 32], algs: &[AlgId]) -> Result<Self, Error> {
        if algs.is_empty() {
            return Err(Error::EmptyAlgList);
        }
        let mut sorted = algs.to_vec();
        sorted.sort();
        if let Some(w) = sorted.windows(2).find(|w| w[0] == w[1]) {
            return Err(Error::DuplicateAlg(w[0]));
        }
        let keys = sorted
            .into_iter()
            .map(|a| SigningKey::from_seed(seed, a))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { keys })
    }

    /// The algorithms in this set, ascending.
    pub fn algs(&self) -> impl Iterator<Item = AlgId> + '_ {
        self.keys.iter().map(SigningKey::alg)
    }

    /// The matching verifying keys.
    pub fn verifying_keys(&self) -> VerifyingKeySet {
        VerifyingKeySet {
            keys: self.keys.iter().map(SigningKey::verifying_key).collect(),
        }
    }

    /// Sign `payload` under `domain` with every key in the set.
    pub fn sign(&self, domain: &[u8], payload: &[u8]) -> Result<SignatureSet, Error> {
        let sigs = self
            .keys
            .iter()
            .map(|k| k.sign(&signed_message(domain, k.alg(), payload)?))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(SignatureSet { sigs })
    }
}

/// The public half of a hybrid identity: at most one verifying key per
/// algorithm, kept sorted. May carry keys under unknown algorithms.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VerifyingKeySet {
    keys: Vec<VerifyingKey>,
}

impl VerifyingKeySet {
    /// Build a set from individual keys (sorted here; duplicates rejected).
    pub fn new(keys: Vec<VerifyingKey>) -> Result<Self, Error> {
        let tagged = canonicalize(keys.into_iter().map(|k| k.as_tagged().clone()).collect())?;
        Ok(Self {
            keys: tagged.into_iter().map(VerifyingKey::from_tagged).collect(),
        })
    }

    /// Decode the canonical encoding (concatenated tagged keys, strictly
    /// ascending by algorithm).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let keys = decode_set(Kind::VerifyingKey, bytes)?;
        Ok(Self {
            keys: keys.into_iter().map(VerifyingKey::from_tagged).collect(),
        })
    }

    /// The canonical encoding.
    pub fn to_bytes(&self) -> Vec<u8> {
        encode_set(&self.tagged())
    }

    fn tagged(&self) -> Vec<Tagged> {
        self.keys.iter().map(|k| k.as_tagged().clone()).collect()
    }

    /// The key for `alg`, if present.
    pub fn get(&self, alg: AlgId) -> Option<&VerifyingKey> {
        self.keys.iter().find(|k| k.alg() == alg)
    }

    /// All keys, ascending by algorithm.
    pub fn keys(&self) -> &[VerifyingKey] {
        &self.keys
    }

    /// Verify `sigs` over `payload` under `domain`.
    ///
    /// `required` comes from the verifier's own configuration. It must be
    /// non-empty and name only algorithms this build supports; each one must
    /// have a key in this set and a valid signature in `sigs`. Everything
    /// else in `sigs` is ignored.
    pub fn verify(
        &self,
        required: &[AlgId],
        domain: &[u8],
        payload: &[u8],
        sigs: &SignatureSet,
    ) -> Result<(), Error> {
        if required.is_empty() {
            return Err(Error::EmptyRequiredSet);
        }
        for &alg in required {
            if !alg.is_supported() || crate::alg::exact_len(alg, Kind::Signature).is_err() {
                return Err(Error::UnsupportedAlg(alg));
            }
        }
        for &alg in required {
            let key = self.get(alg).ok_or(Error::MissingKey(alg))?;
            let sig = sigs.get(alg).ok_or(Error::MissingSignature(alg))?;
            verify_one(key, sig, &signed_message(domain, alg, payload)?)?;
        }
        Ok(())
    }

    /// Like [`verify`](Self::verify), but also rejects any signature in
    /// `sigs` whose algorithm is not in `required`, known or not. Use it where
    /// the encoded set is stored or hashed.
    ///
    /// This makes the accepted encoding unique against third parties only:
    /// nobody without the signing keys can strip, add or alter an entry. The
    /// signer can still produce other valid signatures for the same payload
    /// (ML-DSA and SLH-DSA both allow randomized signing), so a stored set is
    /// not a unique function of the payload.
    pub fn verify_exact(
        &self,
        required: &[AlgId],
        domain: &[u8],
        payload: &[u8],
        sigs: &SignatureSet,
    ) -> Result<(), Error> {
        self.verify(required, domain, payload, sigs)?;
        match sigs.sigs.iter().find(|s| !required.contains(&s.alg())) {
            Some(extra) => Err(Error::UnexpectedSignature(extra.alg())),
            None => Ok(()),
        }
    }
}

/// At most one signature per algorithm, kept sorted. May carry signatures
/// under unknown algorithms, which never verify.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SignatureSet {
    sigs: Vec<Signature>,
}

impl SignatureSet {
    /// Build a set from individual signatures (sorted here; duplicates rejected).
    pub fn new(sigs: Vec<Signature>) -> Result<Self, Error> {
        let tagged = canonicalize(sigs.into_iter().map(|s| s.as_tagged().clone()).collect())?;
        Ok(Self {
            sigs: tagged.into_iter().map(Signature::from_tagged).collect(),
        })
    }

    /// Decode the canonical encoding (concatenated tagged signatures,
    /// strictly ascending by algorithm).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let sigs = decode_set(Kind::Signature, bytes)?;
        Ok(Self {
            sigs: sigs.into_iter().map(Signature::from_tagged).collect(),
        })
    }

    /// The canonical encoding.
    pub fn to_bytes(&self) -> Vec<u8> {
        let tagged: Vec<Tagged> = self.sigs.iter().map(|s| s.as_tagged().clone()).collect();
        encode_set(&tagged)
    }

    /// The signature for `alg`, if present.
    pub fn get(&self, alg: AlgId) -> Option<&Signature> {
        self.sigs.iter().find(|s| s.alg() == alg)
    }

    /// All signatures, ascending by algorithm.
    pub fn signatures(&self) -> &[Signature] {
        &self.sigs
    }
}

#[cfg(feature = "serde")]
crate::tagged::serde_via_bytes!(VerifyingKeySet);
#[cfg(feature = "serde")]
crate::tagged::serde_via_bytes!(SignatureSet);

/// The 32-byte id of a key set, for contract parameters:
///
/// ```text
/// BLAKE3-derive_key("freenet-crypto v1 2026-12 key-set-id",
///                   len(domain) as u32 BE || domain || canonical set encoding)
/// ```
///
/// Every key in the set is bound, including keys under unknown algorithms,
/// so the id commits to the whole hybrid identity.
pub fn key_set_id(domain: &[u8], keys: &VerifyingKeySet) -> Result<[u8; 32], Error> {
    if domain.is_empty() {
        return Err(Error::EmptyDomain);
    }
    let dlen = u32::try_from(domain.len()).map_err(|_| Error::DomainTooLong)?;
    let mut h = blake3::Hasher::new_derive_key(KEY_SET_ID_CONTEXT);
    h.update(&dlen.to_be_bytes());
    h.update(domain);
    h.update(&keys.to_bytes());
    Ok(*h.finalize().as_bytes())
}
