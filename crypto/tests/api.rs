//! Round trips and every rejection path.

use freenet_crypto::*;

const DOMAIN: &[u8] = b"freenet-crypto test";
const DEFAULT: [AlgId; 2] = [AlgId::ED25519, AlgId::ML_DSA_65];
const ALL: [AlgId; 3] = [AlgId::ED25519, AlgId::ML_DSA_65, AlgId::ML_DSA_87];
const UNKNOWN: AlgId = AlgId(0x00f0);

/// A canonical Ed25519 verifying key (the identity point).
const ED_KEY: [u8; 32] = {
    let mut k = [0u8; 32];
    k[0] = 1;
    k
};

fn header(alg: u16, len: u32) -> Vec<u8> {
    let mut v = alg.to_be_bytes().to_vec();
    v.extend_from_slice(&len.to_be_bytes());
    v
}

fn entry(alg: u16, body: &[u8]) -> Vec<u8> {
    let mut v = header(alg, body.len() as u32);
    v.extend_from_slice(body);
    v
}

fn keys(seed: u8, algs: &[AlgId]) -> SigningKeySet {
    SigningKeySet::from_seed(&[seed; 32], algs).unwrap()
}

// ---- tagged wire form ----

#[test]
fn tagged_round_trip_and_header_layout() {
    let k = keys(1, &[AlgId::ED25519]).verifying_keys();
    let vk = k.get(AlgId::ED25519).unwrap();
    let bytes = vk.to_bytes();
    assert_eq!(&bytes[..6], &header(0x0001, 32)[..]);
    assert_eq!(VerifyingKey::from_bytes(&bytes).unwrap(), *vk);
}

#[test]
fn tagged_rejects_truncation_and_trailing_bytes() {
    assert_eq!(VerifyingKey::from_bytes(&[]), Err(Error::Truncated));
    assert_eq!(
        VerifyingKey::from_bytes(&[0, 1, 0, 0, 0]),
        Err(Error::Truncated)
    );
    let mut e = entry(0x0001, &ED_KEY);
    e.pop();
    assert_eq!(VerifyingKey::from_bytes(&e), Err(Error::Truncated));
    let mut e = entry(0x0001, &ED_KEY);
    e.push(0);
    assert_eq!(VerifyingKey::from_bytes(&e), Err(Error::TrailingBytes));
}

#[test]
fn tagged_rejects_wrong_length_for_known_alg() {
    for (alg, kind, len) in [
        (AlgId::ED25519, Kind::VerifyingKey, 32usize),
        (AlgId::ED25519, Kind::Signature, 64),
        (AlgId::ML_DSA_65, Kind::Signature, 3309),
        (AlgId::ML_DSA_87, Kind::VerifyingKey, 2592),
        (AlgId::SLH_DSA_SHA2_128S, Kind::Signature, 7856),
        (AlgId::X25519_ML_KEM_768, Kind::KemPublicKey, 1216),
        (AlgId::X25519_ML_KEM_1024, Kind::KemCiphertext, 1600),
    ] {
        assert!(Tagged::new(kind, alg, vec![0; len]).is_ok());
        for bad in [len - 1, len + 1, 0] {
            assert_eq!(
                Tagged::decode(kind, &entry(alg.0, &vec![0; bad])),
                Err(Error::BadLength {
                    alg,
                    expected: len,
                    got: bad
                })
            );
        }
    }
}

#[test]
fn tagged_rejects_reserved_and_wrong_kind() {
    assert_eq!(
        Signature::from_bytes(&entry(0, &[1, 2])),
        Err(Error::ReservedAlg)
    );
    assert_eq!(
        Signature::new(AlgId::X25519_ML_KEM_768, vec![0; 1120]),
        Err(Error::WrongKind {
            alg: AlgId::X25519_ML_KEM_768,
            kind: Kind::Signature
        })
    );
    assert!(matches!(
        KemPublicKey::new(AlgId::ED25519, vec![0; 32]),
        Err(Error::WrongKind { .. })
    ));
    // Unknown ids must still sit in their kind's range: signatures
    // 0x0001..=0x00ff, KEMs 0x0101..=0x01ff, nothing else.
    for id in [0x0100u16, 0x0101, 0x01f0, 0x0200, 0xffff] {
        assert_eq!(
            Signature::from_bytes(&entry(id, b"x")),
            Err(Error::WrongKind {
                alg: AlgId(id),
                kind: Kind::Signature
            })
        );
    }
    for id in [0x00f0u16, 0x0100, 0x0200] {
        assert!(matches!(
            KemCiphertext::from_bytes(&entry(id, b"x")),
            Err(Error::WrongKind { .. })
        ));
    }
    assert!(KemCiphertext::from_bytes(&entry(0x01f0, b"x")).is_ok());
    // The range edges are accepted.
    assert!(Signature::from_bytes(&entry(0x00ff, b"x")).is_ok());
    assert!(KemCiphertext::from_bytes(&entry(0x01ff, b"x")).is_ok());
}

#[test]
fn non_canonical_ed25519_key_is_rejected() {
    // y = p + 1 encodes the same point as y = 1, non-canonically.
    let mut y = [0xffu8; 32];
    y[0] = 0xee;
    y[31] = 0x7f;
    assert_eq!(
        VerifyingKey::new(AlgId::ED25519, y.to_vec()),
        Err(Error::InvalidKey(AlgId::ED25519))
    );
    assert_eq!(
        VerifyingKey::from_bytes(&entry(0x0001, &y)),
        Err(Error::InvalidKey(AlgId::ED25519))
    );
    // The identity has x = 0, so setting the sign bit is a non-canonical
    // encoding of it. Rejected on its own and inside a set.
    let mut neg_zero = [0u8; 32];
    neg_zero[0] = 1;
    neg_zero[31] = 0x80;
    assert_eq!(
        VerifyingKey::new(AlgId::ED25519, neg_zero.to_vec()),
        Err(Error::InvalidKey(AlgId::ED25519))
    );
    let ml = keys(18, &[AlgId::ML_DSA_65]).verifying_keys().to_bytes();
    assert_eq!(
        VerifyingKeySet::from_bytes(&[entry(0x0001, &neg_zero), ml.clone()].concat()),
        Err(Error::InvalidKey(AlgId::ED25519))
    );
    assert!(VerifyingKeySet::from_bytes(&[entry(0x0001, &ED_KEY), ml].concat()).is_ok());
    // The canonical encoding of the same point is accepted.
    let mut one = [0u8; 32];
    one[0] = 1;
    assert!(VerifyingKey::new(AlgId::ED25519, one.to_vec()).is_ok());
}

#[test]
fn unknown_alg_is_opaque_and_bounded() {
    let e = entry(UNKNOWN.0, b"future algorithm");
    let s = Signature::from_bytes(&e).unwrap();
    assert_eq!(s.alg(), UNKNOWN);
    assert_eq!(s.body(), b"future algorithm");
    assert_eq!(s.to_bytes(), e);
    assert!(!UNKNOWN.is_supported());
    assert!(Signature::from_bytes(&entry(UNKNOWN.0, &vec![0; MAX_UNKNOWN_LEN])).is_ok());
    let too_long = MAX_UNKNOWN_LEN + 1;
    assert_eq!(
        Signature::from_bytes(&entry(UNKNOWN.0, &vec![0; too_long])),
        Err(Error::UnknownTooLong {
            alg: UNKNOWN,
            len: too_long
        })
    );
    // A huge declared length is rejected from the header alone.
    assert!(matches!(
        Signature::from_bytes(&header(UNKNOWN.0, u32::MAX)),
        Err(Error::UnknownTooLong { .. })
    ));
}

// ---- sets ----

#[test]
fn sets_reject_duplicates_disorder_and_oversize() {
    let ed = entry(0x0001, &[9; 64]);
    let unk = entry(UNKNOWN.0, b"x");
    assert_eq!(
        SignatureSet::from_bytes(&[ed.clone(), ed.clone()].concat()),
        Err(Error::DuplicateAlg(AlgId::ED25519))
    );
    assert_eq!(
        SignatureSet::from_bytes(&[unk.clone(), ed.clone()].concat()),
        Err(Error::NotSorted)
    );
    assert!(SignatureSet::from_bytes(&[ed.clone(), unk].concat()).is_ok());
    assert_eq!(SignatureSet::from_bytes(&[]).unwrap().signatures().len(), 0);

    let many: Vec<u8> = (0..=MAX_SET_ENTRIES as u16)
        .flat_map(|i| entry(0x0010 + i, b"x"))
        .collect();
    assert_eq!(SignatureSet::from_bytes(&many), Err(Error::TooManyEntries));

    let s = Signature::new(AlgId::ED25519, vec![0; 64]).unwrap();
    assert_eq!(
        SignatureSet::new(vec![s.clone(), s]),
        Err(Error::DuplicateAlg(AlgId::ED25519))
    );
}

#[test]
fn set_new_sorts_so_the_encoding_is_canonical() {
    let vk = keys(2, &ALL).verifying_keys();
    let mut reversed = vk.keys().to_vec();
    reversed.reverse();
    let rebuilt = VerifyingKeySet::new(reversed).unwrap();
    assert_eq!(rebuilt.to_bytes(), vk.to_bytes());
    assert_eq!(VerifyingKeySet::from_bytes(&vk.to_bytes()).unwrap(), vk);
}

// ---- hybrid signatures ----

#[test]
fn sign_and_verify_round_trip() {
    let sk = keys(3, &ALL);
    let vk = sk.verifying_keys();
    let sigs = sk.sign(DOMAIN, b"hello").unwrap();
    let sigs = SignatureSet::from_bytes(&sigs.to_bytes()).unwrap();
    vk.verify(&ALL, DOMAIN, b"hello", &sigs).unwrap();
    vk.verify(&DEFAULT, DOMAIN, b"hello", &sigs).unwrap();
    vk.verify(&[AlgId::ML_DSA_87], DOMAIN, b"hello", &sigs)
        .unwrap();
    assert_eq!(sigs.get(AlgId::ML_DSA_65).unwrap().body().len(), 3309);
}

#[test]
fn signing_is_deterministic_and_seed_separated() {
    let a = keys(4, &DEFAULT).sign(DOMAIN, b"m").unwrap();
    let b = keys(4, &DEFAULT).sign(DOMAIN, b"m").unwrap();
    assert_eq!(a, b);
    assert_ne!(
        keys(4, &DEFAULT).verifying_keys(),
        keys(5, &DEFAULT).verifying_keys()
    );
    // Per-algorithm keys come from separate derivations of one seed.
    let one = keys(4, &[AlgId::ED25519]).verifying_keys();
    assert_eq!(
        one.get(AlgId::ED25519),
        keys(4, &ALL).verifying_keys().get(AlgId::ED25519)
    );
}

#[test]
fn verify_rejects_missing_required_alg() {
    let sk = keys(6, &DEFAULT);
    let vk = sk.verifying_keys();
    let sigs = sk.sign(DOMAIN, b"m").unwrap();
    assert_eq!(
        vk.verify(&ALL, DOMAIN, b"m", &sigs),
        Err(Error::MissingKey(AlgId::ML_DSA_87))
    );
    // Keys for all three, signature for only two.
    let vk3 = keys(6, &ALL).verifying_keys();
    assert_eq!(
        vk3.verify(&ALL, DOMAIN, b"m", &sigs),
        Err(Error::MissingSignature(AlgId::ML_DSA_87))
    );
    // Stripping a signature from the encoded set is caught.
    let only_ed = SignatureSet::new(vec![sigs.get(AlgId::ED25519).unwrap().clone()]).unwrap();
    assert_eq!(
        vk.verify(&DEFAULT, DOMAIN, b"m", &only_ed),
        Err(Error::MissingSignature(AlgId::ML_DSA_65))
    );
}

#[test]
fn verify_rejects_empty_and_unsupported_required_sets() {
    let sk = keys(7, &DEFAULT);
    let (vk, sigs) = (sk.verifying_keys(), sk.sign(DOMAIN, b"m").unwrap());
    assert_eq!(
        vk.verify(&[], DOMAIN, b"m", &sigs),
        Err(Error::EmptyRequiredSet)
    );
    for bad in [UNKNOWN, AlgId(0), AlgId::X25519_ML_KEM_768] {
        assert_eq!(
            vk.verify(&[AlgId::ED25519, bad], DOMAIN, b"m", &sigs),
            Err(Error::UnsupportedAlg(bad))
        );
    }
    #[cfg(not(feature = "slh-dsa"))]
    assert_eq!(
        vk.verify(&[AlgId::SLH_DSA_SHA2_128S], DOMAIN, b"m", &sigs),
        Err(Error::UnsupportedAlg(AlgId::SLH_DSA_SHA2_128S))
    );
}

#[test]
fn verify_exact_rejects_entries_outside_required() {
    let sk = keys(16, &ALL);
    let vk = sk.verifying_keys();
    let sigs = sk.sign(DOMAIN, b"m").unwrap();
    vk.verify_exact(&ALL, DOMAIN, b"m", &sigs).unwrap();
    // A known signature that is not required.
    assert_eq!(
        vk.verify_exact(&DEFAULT, DOMAIN, b"m", &sigs),
        Err(Error::UnexpectedSignature(AlgId::ML_DSA_87))
    );
    vk.verify(&DEFAULT, DOMAIN, b"m", &sigs).unwrap();
    // An unknown entry.
    let mut bytes = sigs.to_bytes();
    bytes.extend_from_slice(&entry(UNKNOWN.0, b"pad"));
    let padded = SignatureSet::from_bytes(&bytes).unwrap();
    vk.verify(&ALL, DOMAIN, b"m", &padded).unwrap();
    assert_eq!(
        vk.verify_exact(&ALL, DOMAIN, b"m", &padded),
        Err(Error::UnexpectedSignature(UNKNOWN))
    );
    // It still runs every check `verify` runs.
    assert_eq!(
        vk.verify_exact(&ALL, DOMAIN, b"x", &sigs),
        Err(Error::InvalidSignature(AlgId::ED25519))
    );
}

#[test]
fn hybrid_helpers() {
    assert!(contains_post_quantum(HYBRID_DEFAULT));
    assert!(HYBRID_DEFAULT.contains(&AlgId::ED25519));
    assert!(!contains_post_quantum(&[AlgId::ED25519]));
    assert!(!contains_post_quantum(&[]));
    assert!(contains_post_quantum(&[AlgId::SLH_DSA_SHA2_128S]));
    assert!(contains_post_quantum(&[AlgId::ED25519, AlgId::ML_DSA_87]));
    assert!(!contains_post_quantum(&[AlgId::X25519_ML_KEM_768]));
    let sk = keys(17, HYBRID_DEFAULT);
    let sigs = sk.sign(DOMAIN, b"m").unwrap();
    sk.verifying_keys()
        .verify_exact(HYBRID_DEFAULT, DOMAIN, b"m", &sigs)
        .unwrap();
}

#[test]
fn unknown_extra_signatures_are_ignored() {
    let sk = keys(8, &DEFAULT);
    let vk = sk.verifying_keys();
    let mut bytes = sk.sign(DOMAIN, b"m").unwrap().to_bytes();
    bytes.extend_from_slice(&entry(UNKNOWN.0, b"opaque"));
    let sigs = SignatureSet::from_bytes(&bytes).unwrap();
    assert_eq!(sigs.signatures().len(), 3);
    vk.verify(&DEFAULT, DOMAIN, b"m", &sigs).unwrap();
    // An unknown key in the key set is carried and bound by key_set_id.
    let mut kb = vk.to_bytes();
    kb.extend_from_slice(&entry(UNKNOWN.0, b"future key"));
    let vk2 = VerifyingKeySet::from_bytes(&kb).unwrap();
    vk2.verify(&DEFAULT, DOMAIN, b"m", &sigs).unwrap();
    assert_ne!(
        key_set_id(DOMAIN, &vk).unwrap(),
        key_set_id(DOMAIN, &vk2).unwrap()
    );
}

#[test]
fn verify_rejects_wrong_domain_payload_and_framing_shifts() {
    let sk = keys(9, &ALL);
    let vk = sk.verifying_keys();
    let sigs = sk.sign(b"ab", b"c").unwrap();
    vk.verify(&ALL, b"ab", b"c", &sigs).unwrap();
    for alg in ALL {
        let bad = Err(Error::InvalidSignature(alg));
        assert_eq!(vk.verify(&[alg], b"ax", b"c", &sigs), bad);
        assert_eq!(vk.verify(&[alg], b"ab", b"d", &sigs), bad);
        // Length-prefixed domain: moving a byte across the boundary fails.
        assert_eq!(vk.verify(&[alg], b"a", b"bc", &sigs), bad);
    }
    assert_eq!(sk.sign(b"", b"c"), Err(Error::EmptyDomain));
    assert_eq!(vk.verify(&ALL, b"", b"c", &sigs), Err(Error::EmptyDomain));
}

#[test]
fn verify_rejects_tampered_and_foreign_signatures() {
    let sk = keys(10, &ALL);
    let vk = sk.verifying_keys();
    let sigs = sk.sign(DOMAIN, b"m").unwrap();
    for alg in ALL {
        let mut list = sigs.signatures().to_vec();
        let i = list.iter().position(|s| s.alg() == alg).unwrap();
        let mut body = list[i].body().to_vec();
        body[0] ^= 1;
        list[i] = Signature::new(alg, body).unwrap();
        let tampered = SignatureSet::new(list).unwrap();
        assert_eq!(
            vk.verify(&[alg], DOMAIN, b"m", &tampered),
            Err(Error::InvalidSignature(alg))
        );
    }
    let other = keys(11, &ALL).sign(DOMAIN, b"m").unwrap();
    for alg in ALL {
        assert_eq!(
            vk.verify(&[alg], DOMAIN, b"m", &other),
            Err(Error::InvalidSignature(alg))
        );
    }
}

#[test]
fn verify_rejects_small_order_ed25519_key() {
    // The identity point: any "signature" from it is rejected by
    // verify_strict.
    let mut id = [0u8; 32];
    id[0] = 1;
    let vk = VerifyingKeySet::new(vec![VerifyingKey::new(AlgId::ED25519, id.to_vec()).unwrap()])
        .unwrap();
    let mut sig = [0u8; 64];
    sig[0] = 1;
    let sigs =
        SignatureSet::new(vec![Signature::new(AlgId::ED25519, sig.to_vec()).unwrap()]).unwrap();
    assert!(vk.verify(&[AlgId::ED25519], DOMAIN, b"", &sigs).is_err());
}

#[test]
fn key_generation_rejects_bad_alg_lists() {
    let seed = [0u8; 32];
    assert!(matches!(
        SigningKeySet::from_seed(&seed, &[]),
        Err(Error::EmptyAlgList)
    ));
    assert!(matches!(
        SigningKeySet::from_seed(&seed, &[AlgId::ED25519, AlgId::ED25519]),
        Err(Error::DuplicateAlg(AlgId::ED25519))
    ));
    for bad in [UNKNOWN, AlgId::X25519_ML_KEM_1024] {
        assert!(matches!(
            SigningKeySet::from_seed(&seed, &[bad]),
            Err(Error::UnsupportedAlg(a)) if a == bad
        ));
    }
    assert!(format!("{:?}", keys(1, &DEFAULT)).contains("Ed25519"));
}

#[test]
fn key_set_id_binds_domain_and_keys() {
    let vk = keys(12, &DEFAULT).verifying_keys();
    let id = key_set_id(DOMAIN, &vk).unwrap();
    assert_eq!(id, key_set_id(DOMAIN, &vk).unwrap());
    assert_ne!(id, key_set_id(b"other", &vk).unwrap());
    assert_ne!(
        id,
        key_set_id(DOMAIN, &keys(13, &DEFAULT).verifying_keys()).unwrap()
    );
    // Dropping one algorithm's key changes the id.
    let ed_only = VerifyingKeySet::new(vec![vk.get(AlgId::ED25519).unwrap().clone()]).unwrap();
    assert_ne!(id, key_set_id(DOMAIN, &ed_only).unwrap());
    assert_eq!(key_set_id(b"", &vk), Err(Error::EmptyDomain));
}

#[cfg(feature = "slh-dsa")]
#[test]
fn slh_dsa_round_trip_and_rejection() {
    let algs = [AlgId::ED25519, AlgId::SLH_DSA_SHA2_128S];
    let sk = keys(14, &algs);
    let vk = sk.verifying_keys();
    let sigs = sk.sign(DOMAIN, b"m").unwrap();
    vk.verify(&algs, DOMAIN, b"m", &sigs).unwrap();
    assert_eq!(
        vk.verify(&[AlgId::SLH_DSA_SHA2_128S], DOMAIN, b"x", &sigs),
        Err(Error::InvalidSignature(AlgId::SLH_DSA_SHA2_128S))
    );
}

// ---- hybrid KEM ----

const SUITES: [AlgId; 2] = [AlgId::X25519_ML_KEM_768, AlgId::X25519_ML_KEM_1024];

fn coins(tag: u8) -> [u8; ENCAPS_COINS_LEN] {
    let mut c = [0u8; ENCAPS_COINS_LEN];
    blake3::Hasher::new()
        .update(b"test coins")
        .update(&[tag])
        .finalize_xof()
        .fill(&mut c);
    c
}

#[test]
fn kem_round_trip_and_determinism() {
    for alg in SUITES {
        let sk = KemSecretKey::from_seed(alg, &[1; 32]).unwrap();
        let pk = KemPublicKey::from_bytes(&sk.public_key().to_bytes()).unwrap();
        pk.validate().unwrap();
        let (ct, k) = encapsulate(&pk, &coins(1), b"ctx").unwrap();
        let ct = KemCiphertext::from_bytes(&ct.to_bytes()).unwrap();
        assert_eq!(*sk.decapsulate(&ct, b"ctx").unwrap(), *k);
        let (ct2, k2) = encapsulate(&pk, &coins(1), b"ctx").unwrap();
        assert_eq!((ct2, *k2), (ct, *k));
        let again = KemSecretKey::from_seed(alg, &[1; 32]).unwrap();
        assert_eq!(again.public_key(), sk.public_key());
    }
    // The two suites derive unrelated keys from one seed.
    let a = KemSecretKey::from_seed(SUITES[0], &[1; 32]).unwrap();
    let b = KemSecretKey::from_seed(SUITES[1], &[1; 32]).unwrap();
    assert_ne!(a.public_key().body()[..32], b.public_key().body()[..32]);
}

#[test]
fn kem_binds_context_recipient_and_both_halves() {
    for alg in SUITES {
        let sk = KemSecretKey::from_seed(alg, &[2; 32]).unwrap();
        let other = KemSecretKey::from_seed(alg, &[3; 32]).unwrap();
        let (ct, k) = encapsulate(sk.public_key(), &coins(2), b"dm").unwrap();
        assert_ne!(*sk.decapsulate(&ct, b"room").unwrap(), *k);
        assert_ne!(*sk.decapsulate(&ct, b"dm\0").unwrap(), *k);
        assert_ne!(*other.decapsulate(&ct, b"dm").unwrap(), *k);

        // Tampered ML-KEM ciphertext: implicit rejection, different key.
        let mut body = ct.body().to_vec();
        body[100] ^= 1;
        let t = KemCiphertext::new(alg, body).unwrap();
        assert_ne!(*sk.decapsulate(&t, b"dm").unwrap(), *k);
        // Tampered X25519 ephemeral key.
        let mut body = ct.body().to_vec();
        body[5] ^= 1;
        let t = KemCiphertext::new(alg, body).unwrap();
        // (A flipped bit gives a different, non-low-order point.)
        assert_ne!(*sk.decapsulate(&t, b"dm").unwrap(), *k);
        // Each half of the coins changes the key.
        let mut c = coins(2);
        c[40] ^= 0xff;
        assert_ne!(*encapsulate(sk.public_key(), &c, b"dm").unwrap().1, *k);
        let mut c = coins(2);
        c[0] ^= 0xff;
        assert_ne!(*encapsulate(sk.public_key(), &c, b"dm").unwrap().1, *k);
    }
}

#[test]
fn kem_rejects_bad_public_keys() {
    for alg in SUITES {
        let sk = KemSecretKey::from_seed(alg, &[4; 32]).unwrap();
        // FIPS 203 modulus check: 0xffff encodes coefficients >= q.
        let mut body = sk.public_key().body().to_vec();
        body[32] = 0xff;
        body[33] = 0xff;
        let pk = KemPublicKey::new(alg, body).unwrap();
        assert_eq!(pk.validate(), Err(Error::InvalidKey(alg)));
        assert_eq!(
            encapsulate(&pk, &coins(3), b"").unwrap_err(),
            Error::InvalidKey(alg)
        );
        // Low-order X25519 keys: u = 0 and u = 1 are both in the small subgroup.
        for x in [[0u8; 32], {
            let mut p = [0u8; 32];
            p[0] = 1;
            p
        }] {
            let mut body = sk.public_key().body().to_vec();
            body[..32].copy_from_slice(&x);
            let pk = KemPublicKey::new(alg, body).unwrap();
            assert_eq!(pk.validate(), Err(Error::NonContributoryX25519));
        }
        // Low-order ephemeral key in a ciphertext.
        let (ct, _) = encapsulate(sk.public_key(), &coins(4), b"").unwrap();
        let mut body = ct.body().to_vec();
        body[..32].fill(0);
        let ct = KemCiphertext::new(alg, body).unwrap();
        assert_eq!(
            sk.decapsulate(&ct, b"").unwrap_err(),
            Error::NonContributoryX25519
        );
    }
    let unknown = KemPublicKey::new(AlgId(0x01f0), vec![0; 10]).unwrap();
    assert_eq!(
        unknown.validate(),
        Err(Error::UnsupportedAlg(AlgId(0x01f0)))
    );
}

#[test]
fn kem_rejects_suite_mismatch_and_non_kem_algs() {
    let a = KemSecretKey::from_seed(SUITES[0], &[5; 32]).unwrap();
    let b = KemSecretKey::from_seed(SUITES[1], &[5; 32]).unwrap();
    let (ct, _) = encapsulate(b.public_key(), &coins(5), b"").unwrap();
    assert_eq!(
        a.decapsulate(&ct, b"").unwrap_err(),
        Error::AlgMismatch {
            expected: SUITES[0],
            got: SUITES[1]
        }
    );
    assert!(matches!(
        KemSecretKey::from_seed(AlgId::ED25519, &[0; 32]),
        Err(Error::UnsupportedAlg(AlgId::ED25519))
    ));
    assert!(format!("{a:?}").contains("768"));
}

#[cfg(feature = "getrandom")]
#[test]
fn os_random_key_generation_and_encapsulation() {
    let seed = generate_seed().unwrap();
    assert_ne!(*seed, [0u8; 32]);
    let (sk, seed) = KemSecretKey::generate(AlgId::X25519_ML_KEM_768).unwrap();
    assert_eq!(
        KemSecretKey::from_seed(AlgId::X25519_ML_KEM_768, &seed)
            .unwrap()
            .public_key(),
        sk.public_key()
    );
    let (ct, k) = encapsulate_random(sk.public_key(), b"c").unwrap();
    assert_eq!(*sk.decapsulate(&ct, b"c").unwrap(), *k);
}

#[cfg(feature = "serde")]
#[test]
fn serde_round_trips_as_bytes() {
    let sk = keys(15, &DEFAULT);
    let vk = sk.verifying_keys();
    let sigs = sk.sign(DOMAIN, b"m").unwrap();
    let j = serde_json::to_string(&(&vk, &sigs)).unwrap();
    let (vk2, sigs2): (VerifyingKeySet, SignatureSet) = serde_json::from_str(&j).unwrap();
    assert_eq!((vk2, sigs2), (vk.clone(), sigs));
    let one = vk.get(AlgId::ED25519).unwrap();
    let j = serde_json::to_string(one).unwrap();
    assert!(j.starts_with("[0,1,0,0,0,32,"), "{j}");
    assert_eq!(serde_json::from_str::<VerifyingKey>(&j).unwrap(), *one);
    // Decoding runs the same checks: a short key is rejected.
    assert!(serde_json::from_str::<VerifyingKey>("[0,1,0,0,0,1,7]").is_err());
}

/// Writes `v` as CBOR, checks that it is one byte string longer than the
/// 4096-byte scratch buffer `ciborium::from_reader` uses, and reads it back.
#[cfg(feature = "serde")]
fn assert_large_cbor_round_trip<T>(v: &T, encoded: Vec<u8>)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert!(encoded.len() > 4096, "only {} bytes", encoded.len());
    let mut cbor = Vec::new();
    ciborium::into_writer(v, &mut cbor).unwrap();
    let mut expected = Vec::new();
    ciborium::into_writer(&ciborium::Value::Bytes(encoded), &mut expected).unwrap();
    assert_eq!(cbor, expected);
    let back: T = ciborium::from_reader(cbor.as_slice()).unwrap();
    assert_eq!(back, *v);
}

#[cfg(feature = "serde")]
#[test]
fn large_signature_round_trips_through_cbor() {
    let sigs = keys(16, &[AlgId::ML_DSA_87]).sign(DOMAIN, b"m").unwrap();
    let sig = sigs.get(AlgId::ML_DSA_87).unwrap();
    assert_large_cbor_round_trip(sig, sig.to_bytes());
}

#[cfg(feature = "serde")]
#[test]
fn large_sets_round_trip_through_cbor() {
    let sk = keys(17, &ALL);
    let vk = sk.verifying_keys();
    assert_large_cbor_round_trip(&vk, vk.to_bytes());
    let sigs = sk.sign(DOMAIN, b"m").unwrap();
    assert_large_cbor_round_trip(&sigs, sigs.to_bytes());
}

#[cfg(feature = "serde")]
#[test]
fn largest_unknown_entry_round_trips_through_cbor_and_one_more_byte_is_rejected() {
    let sig = Signature::new(UNKNOWN, vec![7; MAX_UNKNOWN_LEN]).unwrap();
    assert_large_cbor_round_trip(&sig, sig.to_bytes());

    let too_long = entry(UNKNOWN.0, &vec![7; MAX_UNKNOWN_LEN + 1]);
    let mut cbor = Vec::new();
    ciborium::into_writer(&ciborium::Value::Bytes(too_long), &mut cbor).unwrap();
    let err = ciborium::from_reader::<Signature, _>(cbor.as_slice()).unwrap_err();
    let want = Error::UnknownTooLong {
        alg: UNKNOWN,
        len: MAX_UNKNOWN_LEN + 1,
    };
    assert!(err.to_string().contains(&want.to_string()), "{err}");
}
