//! Known-answer tests.
//!
//! Two kinds:
//! - NIST ACVP vectors (tests/data/acvp.json, a subset of ACVP-Server commit
//!   65370b8) and RFC 8032, run against the primitive crates at the exact
//!   versions this crate resolves, so a dependency bump that changes an
//!   algorithm's output fails here.
//! - Pins of this crate's own constructions (key derivation, framing, hybrid
//!   combiner). These catch accidental changes, not spec errors: a change to
//!   any of them is a wire-format change that orphans published keys.

use freenet_crypto::*;
use ml_kem::KeyExport;
use serde_json::Value;
use sha3::{Digest, Sha3_256};

fn acvp() -> Value {
    serde_json::from_str(include_str!("data/acvp.json")).unwrap()
}
fn hx(v: &Value) -> Vec<u8> {
    hex::decode(v.as_str().unwrap()).unwrap()
}
fn sha3(b: &[u8]) -> String {
    hex::encode(Sha3_256::digest(b))
}
fn b3(b: &[u8]) -> String {
    blake3::hash(b).to_hex().to_string()
}

#[test]
fn acvp_ml_kem_keygen() {
    let v = acvp();
    let cases = v["mlkem_keygen"].as_array().unwrap();
    assert_eq!(cases.len(), 4);
    for c in cases {
        let mut seed = ml_kem::Seed::default();
        seed[..32].copy_from_slice(&hx(&c["d"]));
        seed[32..].copy_from_slice(&hx(&c["z"]));
        let ek = match c["param"].as_str().unwrap() {
            "ML-KEM-768" => ml_kem::ml_kem_768::DecapsulationKey::from_seed(seed)
                .encapsulation_key()
                .to_bytes()
                .to_vec(),
            "ML-KEM-1024" => ml_kem::ml_kem_1024::DecapsulationKey::from_seed(seed)
                .encapsulation_key()
                .to_bytes()
                .to_vec(),
            p => panic!("{p}"),
        };
        assert_eq!(
            sha3(&ek),
            c["ek_sha3"].as_str().unwrap(),
            "tc {}",
            c["tcId"]
        );
    }
}

#[test]
fn acvp_ml_kem_encapsulation() {
    let v = acvp();
    let cases = v["mlkem_encaps"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    for c in cases {
        let ek = hx(&c["ek"]);
        let m = ml_kem::B32::try_from(&hx(&c["m"])[..]).unwrap();
        let (ct, k) = match c["param"].as_str().unwrap() {
            "ML-KEM-768" => {
                let ek =
                    ml_kem::ml_kem_768::EncapsulationKey::new(&ek[..].try_into().unwrap()).unwrap();
                let (ct, k) = ek.encapsulate_deterministic(&m);
                (ct.to_vec(), k.to_vec())
            }
            "ML-KEM-1024" => {
                let ek = ml_kem::ml_kem_1024::EncapsulationKey::new(&ek[..].try_into().unwrap())
                    .unwrap();
                let (ct, k) = ek.encapsulate_deterministic(&m);
                (ct.to_vec(), k.to_vec())
            }
            p => panic!("{p}"),
        };
        assert_eq!(sha3(&ct), c["c_sha3"].as_str().unwrap(), "tc {}", c["tcId"]);
        assert_eq!(k, hx(&c["k"]), "tc {}", c["tcId"]);
    }
}

fn mldsa_pk<P: ml_dsa::MlDsaParams>(seed: &[u8]) -> Vec<u8> {
    use ml_dsa::signature::Keypair;
    let seed = ml_dsa::Seed::try_from(seed).unwrap();
    ml_dsa::SigningKey::<P>::from_seed(&seed)
        .verifying_key()
        .encode()
        .to_vec()
}

#[test]
fn acvp_ml_dsa_keygen() {
    let v = acvp();
    let cases = v["mldsa_keygen"].as_array().unwrap();
    assert_eq!(cases.len(), 4);
    for c in cases {
        let seed = hx(&c["seed"]);
        let pk = match c["param"].as_str().unwrap() {
            "ML-DSA-65" => mldsa_pk::<ml_dsa::MlDsa65>(&seed),
            "ML-DSA-87" => mldsa_pk::<ml_dsa::MlDsa87>(&seed),
            p => panic!("{p}"),
        };
        assert_eq!(
            sha3(&pk),
            c["pk_sha3"].as_str().unwrap(),
            "tc {}",
            c["tcId"]
        );
    }
}

fn mldsa_verify_internal<P: ml_dsa::MlDsaParams>(pk: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let enc = ml_dsa::EncodedVerifyingKey::<P>::try_from(pk).unwrap();
    let pk = ml_dsa::VerifyingKey::<P>::decode(&enc);
    match ml_dsa::Signature::<P>::try_from(sig) {
        Ok(s) => pk.verify_internal(msg, &s),
        Err(_) => false,
    }
}

#[test]
fn acvp_ml_dsa_sigver() {
    let v = acvp();
    let cases = v["mldsa_sigver"].as_array().unwrap();
    assert_eq!(cases.len(), 4);
    let mut seen = (0, 0);
    for c in cases {
        let (pk, msg, sig) = (hx(&c["pk"]), hx(&c["message"]), hx(&c["signature"]));
        let ok = match c["param"].as_str().unwrap() {
            "ML-DSA-65" => mldsa_verify_internal::<ml_dsa::MlDsa65>(&pk, &msg, &sig),
            "ML-DSA-87" => mldsa_verify_internal::<ml_dsa::MlDsa87>(&pk, &msg, &sig),
            p => panic!("{p}"),
        };
        let expected = c["passed"].as_bool().unwrap();
        assert_eq!(ok, expected, "tc {} ({})", c["tcId"], c["reason"]);
        if expected {
            seen.0 += 1
        } else {
            seen.1 += 1
        }
    }
    assert_eq!(
        seen,
        (2, 2),
        "one passing and one failing vector per parameter set"
    );
}

#[cfg(feature = "slh-dsa")]
#[test]
fn acvp_slh_dsa_keygen() {
    let v = acvp();
    let cases = v["slhdsa_keygen"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    for c in cases {
        let sk = slh_dsa::SigningKey::<slh_dsa::Sha2_128s>::slh_keygen_internal(
            &hx(&c["skSeed"]),
            &hx(&c["skPrf"]),
            &hx(&c["pkSeed"]),
        );
        let pk: &slh_dsa::VerifyingKey<_> = sk.as_ref();
        assert_eq!(pk.to_bytes().to_vec(), hx(&c["pk"]), "tc {}", c["tcId"]);
    }
}

/// RFC 8032 section 7.1, TEST 1 (empty message).
#[test]
fn rfc8032_ed25519_test1() {
    use ed25519_dalek::Signer;
    let sk: [u8; 32] =
        hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
            .unwrap()
            .try_into()
            .unwrap();
    let sk = ed25519_dalek::SigningKey::from_bytes(&sk);
    assert_eq!(
        hex::encode(sk.verifying_key().to_bytes()),
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
    );
    let sig = sk.sign(b"");
    assert_eq!(
        hex::encode(sig.to_bytes()),
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    );
    sk.verifying_key().verify_strict(b"", &sig).unwrap();
}

// RFC 7748 section 6.1 (X25519 Diffie-Hellman).
const RFC7748_A_PRIV: &str = "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a";
const RFC7748_A_PUB: &str = "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a";
const RFC7748_B_PRIV: &str = "5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb";
const RFC7748_B_PUB: &str = "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f";
const RFC7748_SHARED: &str = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";

fn arr32(h: &str) -> [u8; 32] {
    hex::decode(h).unwrap().try_into().unwrap()
}

#[test]
fn rfc7748_x25519() {
    use x25519_dalek::{PublicKey, StaticSecret};
    let a = StaticSecret::from(arr32(RFC7748_A_PRIV));
    let b = StaticSecret::from(arr32(RFC7748_B_PRIV));
    assert_eq!(PublicKey::from(&a).to_bytes(), arr32(RFC7748_A_PUB));
    assert_eq!(PublicKey::from(&b).to_bytes(), arr32(RFC7748_B_PUB));
    let k = a.diffie_hellman(&PublicKey::from(arr32(RFC7748_B_PUB)));
    assert_eq!(k.to_bytes(), arr32(RFC7748_SHARED));
}

/// Checks `encapsulate` against external vectors and the written
/// specification, not against its own earlier output.
///
/// The recipient key is RFC 7748's Bob X25519 key followed by an ACVP ML-KEM
/// encapsulation key, and the coins are RFC 7748's Alice secret followed by
/// the ACVP message `m`. So the X25519 shared secret, the ML-KEM ciphertext
/// and the ML-KEM shared secret are all known from the vectors, and the
/// expected key is recomputed here from the combiner as specified in the
/// `kem` module docs.
#[test]
fn hybrid_encapsulation_matches_external_vectors_and_spec() {
    let v = acvp();
    let cases = v["mlkem_encaps"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    for c in cases {
        let (alg, label) = match c["param"].as_str().unwrap() {
            "ML-KEM-768" => (
                AlgId::X25519_ML_KEM_768,
                &b"freenet-crypto v1 x25519-mlkem768 combiner"[..],
            ),
            "ML-KEM-1024" => (
                AlgId::X25519_ML_KEM_1024,
                &b"freenet-crypto v1 x25519-mlkem1024 combiner"[..],
            ),
            p => panic!("{p}"),
        };
        let ek = hx(&c["ek"]);
        let pk = KemPublicKey::new(alg, [&arr32(RFC7748_B_PUB)[..], &ek].concat()).unwrap();
        let mut coins = [0u8; 64];
        coins[..32].copy_from_slice(&arr32(RFC7748_A_PRIV));
        coins[32..].copy_from_slice(&hx(&c["m"]));
        let context = b"external vector context";
        let (ct, key) = encapsulate(&pk, &coins, context).unwrap();

        // Ciphertext body = Alice's X25519 public key || ACVP ciphertext.
        let body = ct.body();
        assert_eq!(&body[..32], &arr32(RFC7748_A_PUB));
        let ct_m_digest = c["c_sha3"].as_str().unwrap();
        assert_eq!(sha3(&body[32..]), ct_m_digest, "tc {}", c["tcId"]);

        // Combiner, from the specification.
        let mut h = Sha3_256::new();
        h.update(label);
        h.update(hx(&c["k"])); // ss_mlkem from ACVP
        h.update(arr32(RFC7748_SHARED)); // ss_x25519 from RFC 7748
        h.update(arr32(RFC7748_A_PUB)); // ephemeral public key
        h.update(arr32(RFC7748_B_PUB)); // recipient X25519 public key
        h.update(hex::decode(ct_m_digest).unwrap()); // SHA3-256(mlkem_ct)
        h.update(Sha3_256::digest(&ek)); // SHA3-256(mlkem_ek)
        h.update((context.len() as u32).to_be_bytes());
        h.update(context);
        let expected: [u8; 32] = h.finalize().into();
        assert_eq!(*key, expected, "tc {}", c["tcId"]);
    }
}

/// Recomputes KEM key generation from the steps written in the `kem` module
/// docs, using only the primitives (BLAKE3, X25519, ML-KEM.KeyGen_internal,
/// which `acvp_ml_kem_keygen` checks against NIST).
#[test]
fn kem_keygen_matches_written_spec() {
    use x25519_dalek::{PublicKey, StaticSecret};
    for (alg, context) in [
        (
            AlgId::X25519_ML_KEM_768,
            "freenet-crypto v1 2026-12 x25519-mlkem768 keypair",
        ),
        (
            AlgId::X25519_ML_KEM_1024,
            "freenet-crypto v1 2026-12 x25519-mlkem1024 keypair",
        ),
    ] {
        let seed = [0x5a; 32];
        let mut okm = [0u8; 96];
        blake3::Hasher::new_derive_key(context)
            .update(&seed)
            .finalize_xof()
            .fill(&mut okm);
        assert_eq!(okm[..32], blake3::derive_key(context, &seed));
        let x_pk = PublicKey::from(&StaticSecret::from(
            <[u8; 32]>::try_from(&okm[..32]).unwrap(),
        ));
        let mut dz = ml_kem::Seed::default();
        dz.copy_from_slice(&okm[32..96]);
        let ek = match alg {
            AlgId::X25519_ML_KEM_768 => ml_kem::ml_kem_768::DecapsulationKey::from_seed(dz)
                .encapsulation_key()
                .to_bytes()
                .to_vec(),
            _ => ml_kem::ml_kem_1024::DecapsulationKey::from_seed(dz)
                .encapsulation_key()
                .to_bytes()
                .to_vec(),
        };
        let expected = [&x_pk.to_bytes()[..], &ek].concat();
        let sk = KemSecretKey::from_seed(alg, &seed).unwrap();
        assert_eq!(sk.public_key().body(), &expected[..], "{alg}");
    }
}

/// Recomputes signing-key derivation from the steps written in the `sig`
/// module docs.
#[test]
fn signing_key_derivation_matches_written_spec() {
    use ml_dsa::signature::Keypair;
    let seed = [0x5a; 32];
    let okm = |alg: AlgId| {
        let mut out = [0u8; 48];
        blake3::Hasher::new_derive_key("freenet-crypto v1 2026-12 signing-key seed")
            .update(&alg.0.to_be_bytes())
            .update(&seed)
            .finalize_xof()
            .fill(&mut out);
        out
    };
    let ed = okm(AlgId::ED25519);
    let ed_pk = ed25519_dalek::SigningKey::from_bytes(&ed[..32].try_into().unwrap())
        .verifying_key()
        .to_bytes()
        .to_vec();
    let m65 = okm(AlgId::ML_DSA_65);
    let m65_pk = ml_dsa::SigningKey::<ml_dsa::MlDsa65>::from_seed(
        &ml_dsa::Seed::try_from(&m65[..32]).unwrap(),
    )
    .verifying_key()
    .encode()
    .to_vec();
    let m87 = okm(AlgId::ML_DSA_87);
    let m87_pk = ml_dsa::SigningKey::<ml_dsa::MlDsa87>::from_seed(
        &ml_dsa::Seed::try_from(&m87[..32]).unwrap(),
    )
    .verifying_key()
    .encode()
    .to_vec();
    let vk = SigningKeySet::from_seed(&seed, &[AlgId::ED25519, AlgId::ML_DSA_65, AlgId::ML_DSA_87])
        .unwrap()
        .verifying_keys();
    assert_eq!(vk.get(AlgId::ED25519).unwrap().body(), &ed_pk[..]);
    assert_eq!(vk.get(AlgId::ML_DSA_65).unwrap().body(), &m65_pk[..]);
    assert_eq!(vk.get(AlgId::ML_DSA_87).unwrap().body(), &m87_pk[..]);

    #[cfg(feature = "slh-dsa")]
    {
        let s = okm(AlgId::SLH_DSA_SHA2_128S);
        let sk = slh_dsa::SigningKey::<slh_dsa::Sha2_128s>::slh_keygen_internal(
            &s[..16],
            &s[16..32],
            &s[32..48],
        );
        let pk: &slh_dsa::VerifyingKey<_> = sk.as_ref();
        let vk = SigningKeySet::from_seed(&seed, &[AlgId::SLH_DSA_SHA2_128S])
            .unwrap()
            .verifying_keys();
        assert_eq!(
            vk.get(AlgId::SLH_DSA_SHA2_128S).unwrap().body(),
            &pk.to_bytes()[..]
        );
    }
}

/// Pins the whole KEM construction (keygen KDF, body layout, combiner) for
/// both suites, in the tagged form.
#[test]
fn kem_known_answers() {
    for (alg, pk_len, ct_len, pk_digest, ct_digest, key) in [
        (
            AlgId::X25519_ML_KEM_768,
            1216,
            1120,
            KAT768_PK,
            KAT768_CT,
            KAT768_KEY,
        ),
        (
            AlgId::X25519_ML_KEM_1024,
            1600,
            1600,
            KAT1024_PK,
            KAT1024_CT,
            KAT1024_KEY,
        ),
    ] {
        let sk = KemSecretKey::from_seed(alg, &[0x42; 32]).unwrap();
        let (ct, k) = encapsulate(sk.public_key(), &[0x24; 64], b"kat").unwrap();
        let pk = sk.public_key().to_bytes();
        assert_eq!(&pk[..2], &alg.0.to_be_bytes());
        assert_eq!(&pk[2..6], &(pk_len as u32).to_be_bytes());
        assert_eq!(pk.len(), 6 + pk_len);
        assert_eq!(ct.to_bytes().len(), 6 + ct_len);
        assert_eq!(b3(&pk), pk_digest, "{alg} public key changed");
        assert_eq!(b3(&ct.to_bytes()), ct_digest, "{alg} ciphertext changed");
        assert_eq!(hex::encode(*k), key, "{alg} shared key changed");
        assert_eq!(*sk.decapsulate(&ct, b"kat").unwrap(), *k);
    }
}

const KAT768_PK: &str = "d2b28f2afcc887ca703788f6411b4f776a610c5186671f4d9b73c8295b4e7362";
const KAT768_CT: &str = "ccc7b41fec2b6742185b7ca0bbcf7f0d9214239eba1202e0b479f4712fef1028";
const KAT768_KEY: &str = "be49c7256c58324ba590558adc8134a141f8c8472aa5141ac208256b720f573e";
const KAT1024_PK: &str = "b6e7ed58aefc1c63f7ca2d8d7a72afa757e6437210d1052601ab03675f4c81b9";
const KAT1024_CT: &str = "1f32d33bfe0411745b324e525fc31bea7e1132515a16b04ea0e13dfa442833cd";
const KAT1024_KEY: &str = "2be17fa5b4ca20fa8eb1a922fbf22242865441a0b56c10a5fddc8ed5d5e4c0f9";

/// Pins key derivation, the signed-message framing, the set encoding and
/// `key_set_id` for the default algorithms. ML-DSA signing is deterministic,
/// so the signature bytes are pinned too.
#[test]
fn signature_set_known_answer() {
    let algs = [AlgId::ED25519, AlgId::ML_DSA_65, AlgId::ML_DSA_87];
    let sk = SigningKeySet::from_seed(&[0x42; 32], &algs).unwrap();
    let vk = sk.verifying_keys();
    let sigs = sk.sign(b"freenet-crypto kat", b"payload").unwrap();
    assert_eq!(b3(&vk.to_bytes()), KAT_SIG_VK);
    assert_eq!(b3(&sigs.to_bytes()), KAT_SIG_SIGS);
    assert_eq!(
        hex::encode(key_set_id(b"freenet-crypto kat", &vk).unwrap()),
        KAT_KEY_SET_ID
    );
    vk.verify(&algs, b"freenet-crypto kat", b"payload", &sigs)
        .unwrap();
}

const KAT_SIG_VK: &str = "5b73c60d86e935389c73d10fd7471616ce243f0df67bbb95ea81d09f0b3cffbe";
const KAT_SIG_SIGS: &str = "7820645c8ec96a0d62840f7cbd147c4be6315c675e2a9aba47139b7225f4fc5d";
const KAT_KEY_SET_ID: &str = "4646a27e02c3cab78d36d95b44a600118c55dc2756b443151d54ff2556853f73";

#[cfg(feature = "slh-dsa")]
#[test]
fn slh_dsa_known_answer() {
    let sk = SigningKeySet::from_seed(&[0x42; 32], &[AlgId::SLH_DSA_SHA2_128S]).unwrap();
    let vk = sk.verifying_keys();
    let sigs = sk.sign(b"freenet-crypto kat", b"payload").unwrap();
    assert_eq!(b3(&vk.to_bytes()), KAT_SLH_VK);
    assert_eq!(b3(&sigs.to_bytes()), KAT_SLH_SIGS);
    vk.verify(
        &[AlgId::SLH_DSA_SHA2_128S],
        b"freenet-crypto kat",
        b"payload",
        &sigs,
    )
    .unwrap();
}

#[cfg(feature = "slh-dsa")]
const KAT_SLH_VK: &str = "fa97eff1174c74a3b838c92c071090a7a510f9ba434909d80f04667696fee708";
#[cfg(feature = "slh-dsa")]
const KAT_SLH_SIGS: &str = "3f26954847fad12a9de35863b1314948f025b9de0801b2f6b48fa0a4eb7b189b";
