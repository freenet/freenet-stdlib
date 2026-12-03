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

/// River's own known-answer vector for X25519 + ML-KEM-1024, unchanged. The
/// digests are over River's single-byte-suite encoding.
#[test]
fn river_kem_1024_known_answer_is_unchanged() {
    let sk = KemSecretKey::from_seed(AlgId::X25519_ML_KEM_1024, &[0x42; 32]).unwrap();
    let pk = sk.public_key().to_suite_byte_encoding().unwrap();
    let (ct, k) = encapsulate(sk.public_key(), &[0x24; 64], b"kat").unwrap();
    assert_eq!(
        b3(&pk),
        "cd40e5034b49d98bd72e9440f771379e14da065bd8bff678a757494544aabd99"
    );
    assert_eq!(
        b3(&ct.to_suite_byte_encoding().unwrap()),
        "0f9da2b21822d698913877cada6235437df93492129c97f38c17cc3bbc633f10"
    );
    assert_eq!(
        hex::encode(*k),
        "46a01d003e2435049a37b298c89fa8c22692c338825a6f13a0be02bfda615251"
    );
    assert_eq!(*sk.decapsulate(&ct, b"kat").unwrap(), *k);
    // And the tagged form of the same values.
    assert_eq!(&sk.public_key().to_bytes()[6..], &pk[1..]);
    assert_eq!(
        &sk.public_key().to_bytes()[..6],
        &[0x01, 0x02, 0, 0, 0x06, 0x40]
    );
}

#[test]
fn kem_768_known_answer() {
    let sk = KemSecretKey::from_seed(AlgId::X25519_ML_KEM_768, &[0x42; 32]).unwrap();
    let (ct, k) = encapsulate(sk.public_key(), &[0x24; 64], b"kat").unwrap();
    assert_eq!(sk.public_key().to_bytes().len(), 6 + 1216);
    assert_eq!(ct.to_bytes().len(), 6 + 1120);
    assert_eq!(b3(&sk.public_key().to_bytes()), KAT768_PK);
    assert_eq!(b3(&ct.to_bytes()), KAT768_CT);
    assert_eq!(hex::encode(*k), KAT768_KEY);
    assert_eq!(*sk.decapsulate(&ct, b"kat").unwrap(), *k);
}

const KAT768_PK: &str = "d2b28f2afcc887ca703788f6411b4f776a610c5186671f4d9b73c8295b4e7362";
const KAT768_CT: &str = "ccc7b41fec2b6742185b7ca0bbcf7f0d9214239eba1202e0b479f4712fef1028";
const KAT768_KEY: &str = "22cf88b698c5ee859170d70e971e21c49f2ddb323778f9520d1a2392ede3ea40";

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
