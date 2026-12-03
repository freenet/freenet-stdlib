//! Property tests for the decoders: they never panic on any input, accepted
//! input re-encodes to the same bytes, and a mutated signature set never
//! verifies.
//!
//! Inputs come from three sources: real encodings of every kind of value,
//! mutated; headers with lengths keyed to each algorithm's registered
//! lengths; and arbitrary bytes.

use freenet_crypto::*;
use proptest::prelude::*;
use std::sync::OnceLock;

/// Real encodings: every key, signature, KEM key and ciphertext this build
/// can produce, plus whole sets.
fn samples() -> &'static [Vec<u8>] {
    static S: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    S.get_or_init(|| {
        let algs = [AlgId::ED25519, AlgId::ML_DSA_65, AlgId::ML_DSA_87];
        let sk = SigningKeySet::from_seed(&[1; 32], &algs).unwrap();
        let vk = sk.verifying_keys();
        let sigs = sk.sign(b"props", b"payload").unwrap();
        let mut out = vec![vk.to_bytes(), sigs.to_bytes()];
        out.extend(vk.keys().iter().map(VerifyingKey::to_bytes));
        out.extend(sigs.signatures().iter().map(Signature::to_bytes));
        for alg in [AlgId::X25519_ML_KEM_768, AlgId::X25519_ML_KEM_1024] {
            let k = KemSecretKey::from_seed(alg, &[2; 32]).unwrap();
            let (ct, _) = encapsulate(k.public_key(), &[3; 64], b"").unwrap();
            out.push(k.public_key().to_bytes());
            out.push(ct.to_bytes());
        }
        out
    })
}

#[derive(Debug, Clone)]
enum Mutation {
    FlipBit(prop::sample::Index, u8),
    Truncate(prop::sample::Index),
    Append(Vec<u8>),
    SetAlg(prop::sample::Index, u16),
    SetLen(prop::sample::Index, u32),
}

fn mutation() -> impl Strategy<Value = Mutation> {
    prop_oneof![
        (any::<prop::sample::Index>(), 0u8..8).prop_map(|(i, b)| Mutation::FlipBit(i, b)),
        any::<prop::sample::Index>().prop_map(Mutation::Truncate),
        prop::collection::vec(any::<u8>(), 1..8).prop_map(Mutation::Append),
        (any::<prop::sample::Index>(), alg()).prop_map(|(i, a)| Mutation::SetAlg(i, a)),
        (any::<prop::sample::Index>(), any::<u32>()).prop_map(|(i, l)| Mutation::SetLen(i, l)),
    ]
}

/// Apply a mutation. Header edits land at a random offset, so they also hit
/// the headers of later entries in a set.
fn apply(mut v: Vec<u8>, m: &Mutation) -> Vec<u8> {
    let at = |i: &prop::sample::Index, v: &Vec<u8>, w: usize| {
        if v.len() < w {
            None
        } else {
            Some(i.index(v.len() - w + 1))
        }
    };
    match m {
        Mutation::FlipBit(i, b) if !v.is_empty() => {
            let i = i.index(v.len());
            v[i] ^= 1 << b;
        }
        Mutation::Truncate(i) => v.truncate(i.index(v.len() + 1)),
        Mutation::Append(t) => v.extend_from_slice(t),
        Mutation::SetAlg(i, a) => {
            if let Some(p) = at(i, &v, 2) {
                v[p..p + 2].copy_from_slice(&a.to_be_bytes());
            }
        }
        Mutation::SetLen(i, l) => {
            if let Some(p) = at(i, &v, 4) {
                v[p..p + 4].copy_from_slice(&l.to_be_bytes());
            }
        }
        _ => {}
    }
    v
}

fn mutated_sample() -> impl Strategy<Value = Vec<u8>> {
    (
        any::<prop::sample::Index>(),
        prop::collection::vec(mutation(), 0..3),
    )
        .prop_map(|(i, ms)| {
            let base = samples()[i.index(samples().len())].clone();
            ms.iter().fold(base, apply)
        })
}

/// Ids worth hitting often: every registered one, the range edges, and a few
/// unknown ones.
fn alg() -> impl Strategy<Value = u16> {
    prop_oneof![
        prop::sample::select(vec![
            0x0000u16, 0x0001, 0x0002, 0x0003, 0x0004, 0x00f0, 0x00ff, 0x0100, 0x0101, 0x0102,
            0x01f0, 0x01ff, 0x0200, 0xffff
        ]),
        any::<u16>(),
    ]
}

/// A header whose declared length is one of the registered lengths (or a
/// neighbour), followed by a body whose actual length is near it.
fn framed() -> impl Strategy<Value = Vec<u8>> {
    let lens = vec![
        0usize, 1, 32, 64, 1120, 1216, 1600, 1952, 2592, 3309, 4627, 7856,
    ];
    (
        alg(),
        prop::sample::select(lens),
        -1i64..=1,
        -2i64..=2,
        any::<u8>(),
    )
        .prop_map(|(a, len, declared_skew, actual_skew, fill)| {
            let declared = (len as i64 + declared_skew).max(0) as u32;
            let mut v = a.to_be_bytes().to_vec();
            v.extend_from_slice(&declared.to_be_bytes());
            let actual = (declared as i64 + actual_skew).max(0) as usize;
            v.extend(std::iter::repeat_n(fill, actual));
            v
        })
}

fn input() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        3 => mutated_sample(),
        2 => framed(),
        1 => prop::collection::vec(framed(), 0..4).prop_map(|v| v.concat()),
        1 => prop::collection::vec(any::<u8>(), 0..64),
    ]
}

fn check_round_trip<T, E: std::fmt::Debug>(
    bytes: &[u8],
    decode: impl Fn(&[u8]) -> Result<T, E>,
    encode: impl Fn(&T) -> Vec<u8>,
) -> bool {
    match decode(bytes) {
        Ok(v) => {
            assert_eq!(encode(&v), bytes, "accepted input must be canonical");
            true
        }
        Err(_) => false,
    }
}

#[test]
fn every_sample_decodes() {
    // Guards the generator: if the samples stopped decoding, the mutation
    // strategy would only ever exercise rejection paths.
    for s in samples() {
        let ok = VerifyingKey::from_bytes(s).is_ok()
            || Signature::from_bytes(s).is_ok()
            || KemPublicKey::from_bytes(s).is_ok()
            || KemCiphertext::from_bytes(s).is_ok()
            || VerifyingKeySet::from_bytes(s).is_ok()
            || SignatureSet::from_bytes(s).is_ok();
        assert!(ok);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    #[test]
    fn decoders_never_panic_and_accept_only_canonical(bytes in input()) {
        check_round_trip(&bytes, VerifyingKey::from_bytes, VerifyingKey::to_bytes);
        check_round_trip(&bytes, Signature::from_bytes, Signature::to_bytes);
        check_round_trip(&bytes, KemCiphertext::from_bytes, KemCiphertext::to_bytes);
        check_round_trip(&bytes, VerifyingKeySet::from_bytes, VerifyingKeySet::to_bytes);
        check_round_trip(&bytes, SignatureSet::from_bytes, SignatureSet::to_bytes);
        if let Ok(pk) = KemPublicKey::from_bytes(&bytes) {
            prop_assert_eq!(&pk.to_bytes(), &bytes);
            let _ = pk.validate();
            let _ = encapsulate(&pk, &[7; 64], b"");
        }
        let _ = Tagged::decode_prefix(Kind::Signature, &bytes);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Flip one bit anywhere in an encoded signature set: it either fails to
    /// decode or fails to verify.
    #[test]
    fn mutated_signature_set_never_verifies(pos in any::<prop::sample::Index>(), bit in 0u8..8) {
        let algs = [AlgId::ED25519, AlgId::ML_DSA_65];
        let sk = SigningKeySet::from_seed(&[1; 32], &algs).unwrap();
        let vk = sk.verifying_keys();
        let mut bytes = sk.sign(b"props", b"payload").unwrap().to_bytes();
        let i = pos.index(bytes.len());
        bytes[i] ^= 1 << bit;
        if let Ok(sigs) = SignatureSet::from_bytes(&bytes) {
            prop_assert!(vk.verify(&algs, b"props", b"payload", &sigs).is_err());
        }
    }

    /// Any KEM ciphertext body of the right length decapsulates without
    /// panicking.
    #[test]
    fn decapsulate_never_panics(body in prop::collection::vec(any::<u8>(), 1120)) {
        let sk = KemSecretKey::from_seed(AlgId::X25519_ML_KEM_768, &[2; 32]).unwrap();
        let ct = KemCiphertext::new(AlgId::X25519_ML_KEM_768, body).unwrap();
        let _ = sk.decapsulate(&ct, b"");
    }
}
