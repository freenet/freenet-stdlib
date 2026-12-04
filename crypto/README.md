# freenet-crypto

Algorithm-tagged hybrid post-quantum signatures and key encapsulation for
Freenet contracts, delegates and apps.

- Hybrid signatures: Ed25519 with ML-DSA-65, ML-DSA-87 and (behind the
  `slh-dsa` feature) SLH-DSA-SHA2-128s. The verifier supplies the set of
  required algorithms.
- Hybrid key encapsulation: X25519 with ML-KEM-768 or ML-KEM-1024, including a
  deterministic encapsulation for delegates, which have no random number
  generator. The 1024 suite derives from the River lane's design
  (freenet/river#43).
- A tagged wire form, `alg: u16 BE | len: u32 BE | bytes`, with an exact length
  for every known algorithm.
- `key_set_id`, a 32-byte hash of a verifying-key set, for contract parameters.

The API documentation is in the crate's rustdoc (`cargo doc -p freenet-crypto
--open`). It includes the full specification of the signed message, the KEM
construction and the encodings.

## Requirements

- Rust 1.87 or later (required by `ml-kem` and `ml-dsa`). freenet-stdlib itself
  needs only 1.80, because it does not depend on this crate.
- Builds for `wasm32-unknown-unknown` with default features, and links neither
  `getrandom` nor `rand`. CI checks both.

## Features

| Feature | Default | Effect |
|---|---|---|
| `serde` | off | `Serialize`/`Deserialize` for tagged values and sets, as bytes |
| `getrandom` | off | OS-random key generation and encapsulation. Never enable in a contract or delegate |
| `slh-dsa` | off | SLH-DSA-SHA2-128s. Builds for WASM without `getrandom`. Verifying is fast (about 1 ms natively), signing is slow (about 0.75 s natively on an x86-64 desktop, slower in WASM, against the node's default 5 s limit per contract or delegate call) |

## Audit status

`ml-kem`, `ml-dsa` and `slh-dsa` are final releases, but each states upstream
that it has never been independently audited. This crate has not been audited
either.

## Stability: every output byte is a wire format

A contract or delegate that links this crate gets a new code hash, and so a
new key, whenever this crate's code or output changes. So:

- `ml-kem`, `ml-dsa` and `slh-dsa` are pinned with `=` in `Cargo.toml`.
- Applications that build contracts or delegates should commit their
  `Cargo.lock`, so that the other dependencies (`ed25519-dalek`,
  `x25519-dalek`, `sha3`, `blake3`) do not move between builds either.
- `freenet-stdlib` never depends on this crate. CI fails if it does.
- Releases are rare and each one says whether it changes output bytes.

## Releasing

There is no release workflow for this crate. A release is a manual publish
from `main`, after the release PR has merged:

1. In a PR, bump `version` in `crypto/Cargo.toml` and add a section to
   `crypto/CHANGELOG.md`. The section must say whether any output byte
   changes (keys derived from a seed, signatures, ciphertexts, shared keys,
   `key_set_id`, encodings). If one does, it is a breaking release, and every
   app that upgrades re-keys its contracts and delegates.
2. Get the PR reviewed and merged with CI green. The known-answer tests in
   `crypto/tests/kat.rs` must pass unchanged unless the changelog says the
   output changes.
3. From an up-to-date `main` whose HEAD is the merge commit, after
   confirming CI is green on that commit (`gh run list --branch main
   --commit <sha>`):

   ```bash
   cargo login   # once, with a crates.io token that can publish the crate
   cargo test -p freenet-crypto --features slh-dsa,getrandom,serde
   cargo publish -p freenet-crypto --dry-run
   cargo publish -p freenet-crypto
   git tag freenet-crypto-v<version>
   git push origin freenet-crypto-v<version>
   ```

`scripts/release-rust-ver.sh` and `.github/workflows/release.yml` cover only
freenet-stdlib, freenet-macros and the TypeScript package. They do not release
this crate.

## License

LGPL-3.0-only, like the rest of this repository.
