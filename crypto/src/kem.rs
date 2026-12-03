//! Hybrid key encapsulation: X25519 + ML-KEM-768 or ML-KEM-1024.
//!
//! # Construction
//!
//! Labels (ASCII, fixed forever):
//!
//! | Suite | `KEYGEN_CONTEXT` | `COMBINER_LABEL` |
//! |---|---|---|
//! | `0x0101` X25519+ML-KEM-768 | `freenet-crypto v1 2026-12 x25519-mlkem768 keypair` | `freenet-crypto v1 x25519-mlkem768 combiner` |
//! | `0x0102` X25519+ML-KEM-1024 | `freenet-crypto v1 2026-12 x25519-mlkem1024 keypair` | `freenet-crypto v1 x25519-mlkem1024 combiner` |
//!
//! The key pair is derived deterministically from a 32-byte seed:
//!
//! 1. `okm` is the first 96 bytes of BLAKE3 extended output in `derive_key`
//!    mode, with context string `KEYGEN_CONTEXT[suite]` and key material =
//!    the 32-byte seed. (In the `blake3` crate:
//!    `Hasher::new_derive_key(context).update(seed).finalize_xof()`; its first
//!    32 bytes equal `blake3::derive_key(context, seed)`.)
//! 2. `x25519_sk = okm[0..32]`, clamped as in RFC 7748;
//!    `x25519_pk = X25519(x25519_sk, 9)`.
//! 3. `d = okm[32..64]`, `z = okm[64..96]`, and
//!    `(mlkem_ek, mlkem_dk) = ML-KEM.KeyGen_internal(d, z)` (FIPS 203).
//! 4. The public body is `x25519_pk(32) || mlkem_ek`.
//!
//! Encapsulation takes 64 bytes of `coins`: `coins[0..32]` is the X25519
//! ephemeral secret (clamped by x25519-dalek) and `coins[32..64]` is the
//! FIPS 203 message `m` passed to `ML-KEM.Encaps_internal`.
//! `ss_mlkem` and `mlkem_ct` are that function's outputs, and `ss_x25519` is
//! the RFC 7748 X25519 output. `tests/kat.rs` checks encapsulation and the
//! combiner below against NIST ACVP and RFC 7748 vectors, and recomputes key
//! generation from the steps above.
//!
//! ```text
//! ciphertext body = x25519_eph_pk(32) || mlkem_ct
//! shared key      = SHA3-256( COMBINER_LABEL[suite]
//!                          || ss_mlkem(32) || ss_x25519(32)
//!                          || x25519_eph_pk(32) || x25519_recipient_pk(32)
//!                          || SHA3-256(mlkem_ct) || SHA3-256(mlkem_ek)
//!                          || len(context) as u32 BE || context )
//! ```
//!
//! The combiner follows X-Wing (draft-connolly-cfrg-xwing-kem) in putting the
//! ML-KEM secret first and binding the X25519 values, and additionally binds
//! the ML-KEM ciphertext and key and a caller context. The extra binding
//! removes any reliance on ML-KEM ciphertext robustness, which X-Wing's proof
//! assumes for ML-KEM-768 only. The key is secure if either X25519 or ML-KEM
//! holds.
//!
//! The 1024 suite derives from the River lane's design (freenet/river#43):
//! the combiner binding, 64 bytes of deterministic coins and seed keygen are
//! River's. Labels and byte order are this crate's own.
//!
//! # Encoding
//!
//! Public keys and ciphertexts are [`KemPublicKey`] and [`KemCiphertext`] in
//! the tagged wire form, whose body is the layout above.

use crate::{AlgId, Error, KemCiphertext, KemPublicKey};
use alloc::boxed::Box;
use alloc::vec::Vec;
use ml_kem::array::Array;
use ml_kem::{Decapsulate, KeyExport};
use sha3::{Digest, Sha3_256};
use x25519_dalek::{PublicKey as XPublic, StaticSecret};
use zeroize::Zeroizing;

/// Randomness consumed by one encapsulation.
pub const ENCAPS_COINS_LEN: usize = 64;

/// The shared key from a hybrid KEM. Wiped on drop.
pub type SharedKey = Zeroizing<[u8; 32]>;

struct Suite {
    keygen_context: &'static str,
    combiner_label: &'static [u8],
}

fn suite(alg: AlgId) -> Result<&'static Suite, Error> {
    // Fixed forever, like the alg ids: changing a label changes every key
    // and shared key derived under it.
    static S768: Suite = Suite {
        keygen_context: "freenet-crypto v1 2026-12 x25519-mlkem768 keypair",
        combiner_label: b"freenet-crypto v1 x25519-mlkem768 combiner",
    };
    static S1024: Suite = Suite {
        keygen_context: "freenet-crypto v1 2026-12 x25519-mlkem1024 keypair",
        combiner_label: b"freenet-crypto v1 x25519-mlkem1024 combiner",
    };
    match alg {
        AlgId::X25519_ML_KEM_768 => Ok(&S768),
        AlgId::X25519_ML_KEM_1024 => Ok(&S1024),
        other => Err(Error::UnsupportedAlg(other)),
    }
}

enum Ek {
    K768(Box<ml_kem::ml_kem_768::EncapsulationKey>),
    K1024(Box<ml_kem::ml_kem_1024::EncapsulationKey>),
}

enum Dk {
    K768(Box<ml_kem::ml_kem_768::DecapsulationKey>),
    K1024(Box<ml_kem::ml_kem_1024::DecapsulationKey>),
}

/// A KEM public key whose checks have passed.
struct Parsed<'a> {
    alg: AlgId,
    x25519: XPublic,
    ek: Ek,
    ek_bytes: &'a [u8],
}

fn parse_public(pk: &KemPublicKey) -> Result<Parsed<'_>, Error> {
    let alg = pk.alg();
    suite(alg)?;
    let invalid = Error::InvalidKey(alg);
    // Length already checked by the tagged type.
    let (x, ek_bytes) = pk.body().split_at(32);
    let x: [u8; 32] = x.try_into().map_err(|_| invalid.clone())?;
    let x25519 = XPublic::from(x);
    // Low-order check: with a clamped scalar (a multiple of the cofactor) the
    // output is all-zero exactly when the point is in the small subgroup.
    if !StaticSecret::from([0x55u8; 32])
        .diffie_hellman(&x25519)
        .was_contributory()
    {
        return Err(Error::NonContributoryX25519);
    }
    // FIPS 203 input check: modulus check on decode, plus a canonical
    // re-encode comparison.
    macro_rules! ek {
        ($m:ident, $v:ident) => {{
            let arr = Array::try_from(ek_bytes).map_err(|_| invalid.clone())?;
            let ek = ml_kem::$m::EncapsulationKey::new(&arr).map_err(|_| invalid.clone())?;
            if ek.to_bytes().as_slice() != ek_bytes {
                return Err(invalid);
            }
            Ek::$v(Box::new(ek))
        }};
    }
    let ek = match alg {
        AlgId::X25519_ML_KEM_768 => ek!(ml_kem_768, K768),
        _ => ek!(ml_kem_1024, K1024),
    };
    Ok(Parsed {
        alg,
        x25519,
        ek,
        ek_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn combine(
    label: &[u8],
    ss_m: &[u8],
    ss_x: &[u8; 32],
    x_eph_pk: &[u8; 32],
    x_recipient_pk: &[u8; 32],
    mlkem_ct: &[u8],
    mlkem_ek: &[u8],
    context: &[u8],
) -> Result<SharedKey, Error> {
    let clen = u32::try_from(context.len()).map_err(|_| Error::ContextTooLong)?;
    let mut h = Sha3_256::new();
    h.update(label);
    h.update(ss_m);
    h.update(ss_x);
    h.update(x_eph_pk);
    h.update(x_recipient_pk);
    h.update(Sha3_256::digest(mlkem_ct));
    h.update(Sha3_256::digest(mlkem_ek));
    h.update(clen.to_be_bytes());
    h.update(context);
    Ok(Zeroizing::new(h.finalize().into()))
}

impl KemPublicKey {
    /// Run the full public-key checks: known suite, FIPS 203 modulus and
    /// canonical encoding of the ML-KEM key, and a non-low-order X25519 key.
    pub fn validate(&self) -> Result<(), Error> {
        parse_public(self).map(|_| ())
    }
}

/// Encapsulate to `recipient` with caller-supplied randomness.
///
/// `coins` MUST be uniformly random, or the output of a PRF keyed with a
/// secret, over input that is unique per call (at minimum the recipient key
/// and a per-message or per-version value). Reusing coins for the same
/// recipient yields the same shared key twice. This is the entry point for
/// delegates, which have no RNG and whose replicas must produce identical
/// bytes. Returns the ciphertext and the shared key.
pub fn encapsulate(
    recipient: &KemPublicKey,
    coins: &[u8; ENCAPS_COINS_LEN],
    context: &[u8],
) -> Result<(KemCiphertext, SharedKey), Error> {
    let pk = parse_public(recipient)?;
    let s = suite(pk.alg)?;
    let mut x_eph = Zeroizing::new([0u8; 32]);
    x_eph.copy_from_slice(&coins[..32]);
    let x_eph = StaticSecret::from(*x_eph);
    let x_eph_pub = XPublic::from(&x_eph);
    let ss_x = x_eph.diffie_hellman(&pk.x25519);
    if !ss_x.was_contributory() {
        return Err(Error::NonContributoryX25519);
    }
    let m: ml_kem::B32 = Array::try_from(&coins[32..64]).expect("32 bytes");
    let (ct_m, ss_m) = match &pk.ek {
        Ek::K768(ek) => {
            let (c, k) = ek.encapsulate_deterministic(&m);
            (c.to_vec(), Zeroizing::new(k))
        }
        Ek::K1024(ek) => {
            let (c, k) = ek.encapsulate_deterministic(&m);
            (c.to_vec(), Zeroizing::new(k))
        }
    };
    let key = combine(
        s.combiner_label,
        ss_m.as_slice(),
        ss_x.as_bytes(),
        x_eph_pub.as_bytes(),
        pk.x25519.as_bytes(),
        &ct_m,
        pk.ek_bytes,
        context,
    )?;
    let mut body = Vec::with_capacity(32 + ct_m.len());
    body.extend_from_slice(x_eph_pub.as_bytes());
    body.extend_from_slice(&ct_m);
    Ok((KemCiphertext::new(pk.alg, body)?, key))
}

/// Encapsulate with fresh OS randomness. Never use in a contract or delegate.
#[cfg(feature = "getrandom")]
pub fn encapsulate_random(
    recipient: &KemPublicKey,
    context: &[u8],
) -> Result<(KemCiphertext, SharedKey), Error> {
    let mut coins = Zeroizing::new([0u8; ENCAPS_COINS_LEN]);
    getrandom::fill(&mut coins[..]).map_err(|_| Error::Randomness)?;
    encapsulate(recipient, &coins, context)
}

/// A hybrid KEM secret key. Holds only material derived from a seed;
/// recreate it from the seed rather than storing it.
pub struct KemSecretKey {
    x25519: StaticSecret,
    dk: Dk,
    public: KemPublicKey,
}

impl core::fmt::Debug for KemSecretKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KemSecretKey")
            .field("alg", &self.public.alg())
            .finish_non_exhaustive()
    }
}

impl KemSecretKey {
    /// Derive the key pair for suite `alg` from a 32-byte seed. The same seed
    /// always gives the same key pair.
    pub fn from_seed(alg: AlgId, seed: &[u8; 32]) -> Result<Self, Error> {
        let s = suite(alg)?;
        let mut okm = Zeroizing::new([0u8; 96]);
        let mut h = blake3::Hasher::new_derive_key(s.keygen_context);
        h.update(seed);
        let mut reader = h.finalize_xof();
        reader.fill(&mut okm[..]);
        zeroize::Zeroize::zeroize(&mut reader);
        zeroize::Zeroize::zeroize(&mut h);

        let mut x_sk = Zeroizing::new([0u8; 32]);
        x_sk.copy_from_slice(&okm[..32]);
        let x25519 = StaticSecret::from(*x_sk);
        let mut mseed = ml_kem::Seed::default();
        mseed.copy_from_slice(&okm[32..96]);
        let mseed = Zeroizing::new(mseed);

        let mut body = Vec::with_capacity(32 + 1568);
        body.extend_from_slice(XPublic::from(&x25519).as_bytes());
        let dk = match alg {
            AlgId::X25519_ML_KEM_768 => {
                let dk = ml_kem::ml_kem_768::DecapsulationKey::from_seed(*mseed);
                body.extend_from_slice(dk.encapsulation_key().to_bytes().as_slice());
                Dk::K768(Box::new(dk))
            }
            _ => {
                let dk = ml_kem::ml_kem_1024::DecapsulationKey::from_seed(*mseed);
                body.extend_from_slice(dk.encapsulation_key().to_bytes().as_slice());
                Dk::K1024(Box::new(dk))
            }
        };
        Ok(Self {
            x25519,
            dk,
            public: KemPublicKey::new(alg, body)?,
        })
    }

    /// Generate a key pair from OS randomness, returning the seed to persist.
    #[cfg(feature = "getrandom")]
    pub fn generate(alg: AlgId) -> Result<(Self, Zeroizing<[u8; 32]>), Error> {
        let seed = crate::generate_seed()?;
        Ok((Self::from_seed(alg, &seed)?, seed))
    }

    /// The matching public key.
    pub fn public_key(&self) -> &KemPublicKey {
        &self.public
    }

    /// Recover the shared key. `context` must equal the sender's.
    ///
    /// Fails only on a suite mismatch or a low-order X25519 ephemeral key.
    /// Any other tampering is not detected here: ML-KEM's implicit rejection
    /// returns a pseudorandom key, so it shows up as an AEAD failure in the
    /// caller.
    pub fn decapsulate(&self, ct: &KemCiphertext, context: &[u8]) -> Result<SharedKey, Error> {
        let alg = self.public.alg();
        if ct.alg() != alg {
            return Err(Error::AlgMismatch {
                expected: alg,
                got: ct.alg(),
            });
        }
        let s = suite(alg)?;
        let (eph, ct_m) = ct.body().split_at(32);
        // Lengths are an invariant of the tagged types, checked on construction.
        let eph: [u8; 32] = eph.try_into().expect("tagged ciphertext length");
        let eph = XPublic::from(eph);
        let ss_x = self.x25519.diffie_hellman(&eph);
        if !ss_x.was_contributory() {
            return Err(Error::NonContributoryX25519);
        }
        let len = "tagged ciphertext length";
        let ss_m = Zeroizing::new(match &self.dk {
            Dk::K768(dk) => dk.decapsulate(&Array::try_from(ct_m).expect(len)),
            Dk::K1024(dk) => dk.decapsulate(&Array::try_from(ct_m).expect(len)),
        });
        let (x_pk, ek) = self.public.body().split_at(32);
        let x_pk: &[u8; 32] = x_pk.try_into().expect("tagged public key length");
        combine(
            s.combiner_label,
            ss_m.as_slice(),
            ss_x.as_bytes(),
            eph.as_bytes(),
            x_pk,
            ct_m,
            ek,
            context,
        )
    }
}
