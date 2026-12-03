//! Property tests for the decoders: they never panic on any input, accepted
//! input re-encodes to the same bytes, and a mutated signature set never
//! verifies.

use freenet_crypto::*;
use proptest::prelude::*;

/// Ids worth hitting often: every registered one, the reserved one, and a few
/// unknown ones in each family's range.
fn alg() -> impl Strategy<Value = u16> {
    prop_oneof![
        prop::sample::select(vec![
            0x0000u16, 0x0001, 0x0002, 0x0003, 0x0004, 0x00ff, 0x0101, 0x0102, 0x01ff, 0xffff
        ]),
        any::<u16>(),
    ]
}

/// A header followed by a body whose length is near the declared one.
fn framed() -> impl Strategy<Value = Vec<u8>> {
    (alg(), 0usize..4000, -2i64..=2, any::<u8>()).prop_map(|(a, len, skew, fill)| {
        let mut v = a.to_be_bytes().to_vec();
        v.extend_from_slice(&(len as u32).to_be_bytes());
        let actual = (len as i64 + skew).max(0) as usize;
        v.extend(std::iter::repeat_n(fill, actual));
        v
    })
}

fn input() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..64),
        framed(),
        prop::collection::vec(framed(), 0..4).prop_map(|v| v.concat()),
    ]
}

fn check_round_trip<T, E: std::fmt::Debug>(
    bytes: &[u8],
    decode: impl Fn(&[u8]) -> Result<T, E>,
    encode: impl Fn(&T) -> Vec<u8>,
) {
    if let Ok(v) = decode(bytes) {
        assert_eq!(encode(&v), bytes, "accepted input must be canonical");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn decoders_never_panic_and_accept_only_canonical(bytes in input()) {
        check_round_trip(&bytes, VerifyingKey::from_bytes, VerifyingKey::to_bytes);
        check_round_trip(&bytes, Signature::from_bytes, Signature::to_bytes);
        check_round_trip(&bytes, KemCiphertext::from_bytes, KemCiphertext::to_bytes);
        check_round_trip(&bytes, VerifyingKeySet::from_bytes, VerifyingKeySet::to_bytes);
        check_round_trip(&bytes, SignatureSet::from_bytes, SignatureSet::to_bytes);
        if let Ok(pk) = KemPublicKey::from_bytes(&bytes) {
            assert_eq!(pk.to_bytes(), bytes);
            let _ = pk.validate();
            let _ = encapsulate(&pk, &[7; 64], b"");
        }
        let _ = KemPublicKey::from_suite_byte_encoding(&bytes);
        let _ = KemCiphertext::from_suite_byte_encoding(&bytes);
        let _ = Tagged::decode_prefix(Kind::Signature, &bytes);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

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
