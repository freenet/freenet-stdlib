# Changelog

Every entry says whether output bytes change. A release that changes any
output byte re-keys every contract and delegate that upgrades to it.

## 0.1.0 (unreleased)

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
