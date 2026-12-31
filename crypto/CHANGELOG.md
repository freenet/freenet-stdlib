# Changelog

Every entry says whether output bytes change. A release that changes any
output byte re-keys every contract and delegate that upgrades to it.

## 0.1.2 (unreleased)

No output byte changes.

- Fix (feature `serde`): values whose encoding is longer than 4096 bytes, such
  as an ML-DSA-87 or SLH-DSA signature or a set that holds one, could be
  written as CBOR with `ciborium` but not read back with
  `ciborium::from_reader`. They now read back, including data that earlier
  versions wrote.
- With `ciborium`, a tagged value or set of any size is now also accepted as an
  indefinite-length byte string (writing never produces one), and a byte string
  is read in full before its length is checked. When reading from an untrusted
  stream, limit the reader.

## 0.1.1 (2026-12-04)

No output byte changes. The known-answer tests in `tests/kat.rs` pass
unchanged, including the SLH-DSA vectors.

- `slh-dsa` (feature `slh-dsa`) moves from `=0.2.0-rc.5` to the final
  `=0.2.0`. Upstream's changes since rc.5: `sha3` replaced by `shake` (used
  only by the SHAKE parameter sets), `signature` required as `3` instead of
  `3.0.0-rc.10` (both resolve to 3.0.0), MSRV 1.87, and `Hash` for
  `Signature` and `VerifyingKey`. The SHA2-128s code path is unchanged.
- Code hashes: this crate's own code changes only in comments. Any version
  bump can still change a rebuilt contract's or delegate's WASM (symbol
  names embed a hash of each crate's version), and with the `slh-dsa`
  feature the linked `slh-dsa` changes too. So upgrading may re-key a
  contract or delegate even though every key, signature and verification
  result is byte-identical.
- The docs no longer tell you to keep the `slh-dsa` feature out of WASM:
  that warning was about the release candidate. They now state the audit
  status of `ml-kem`, `ml-dsa` and `slh-dsa`: none has been independently
  audited, according to upstream.

## 0.1.0 (2026-12-03)

First release.

- Algorithm registry: Ed25519 `0x0001`, ML-DSA-65 `0x0002`, ML-DSA-87
  `0x0003`, SLH-DSA-SHA2-128s `0x0004` (behind the `slh-dsa` feature),
  X25519+ML-KEM-768 `0x0101`, X25519+ML-KEM-1024 `0x0102`.
- Tagged wire form, verifying-key and signature sets, and `key_set_id`.
- Hybrid signatures with `verify` and `verify_exact` against a
  verifier-supplied required set, `HYBRID_DEFAULT` and `contains_post_quantum`.
- Hybrid KEM with deterministic and (feature `getrandom`) random
  encapsulation, and keygen from a seed.
- `tests/kat.rs` records the output for fixed inputs, so a change to any
  output byte fails it.
