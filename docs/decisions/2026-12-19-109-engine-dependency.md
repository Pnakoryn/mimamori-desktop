# Engine dependency: librqbit with rust-tls (aws-lc-rs)

Issue #109 (port step 9).

## Context
librqbit needs a SHA-1 implementation and TLS for HTTPS trackers. Its features offer two:
`default-tls` (crypto-hash and native TLS: OpenSSL on Linux) and `rust-tls` (aws-lc-rs for
SHA-1, reqwest's rustls with aws-lc-rs). With neither, `librqbit-sha1-wrapper` does not
compile. Decision `2026-12-17-68-anilist-client.md` chose ring for our own HTTP because
aws-lc-rs then needed cmake and broke the Windows `cargo zigbuild`.

## Decision
- `librqbit = "=9.1.0"`, `default-features = false`, `features = ["rust-tls"]`.
- SHA-1 runs on aws-lc-rs. TLS (ours and librqbit's tracker HTTPS) runs on the rustls
  process-default provider: reqwest 0.13.5 prefers it over its built-in aws-lc fallback
  (`async_impl/client.rs:721`). The engine packet installs ring as the process default
  before the engine session starts, so the provider does not depend on start order.
- Fourteen transitive crates younger than 14 days are pinned to their previous release in
  `Cargo.lock` (autocfg, aws-lc-rs, backon, chrono, getrandom 0.4, httpdate, jiff,
  jiff-core, jobserver, leaky-bucket, rand 0.10, rustc-hash 2, tracing-attributes,
  zlib-rs); `scripts/check-crate-age.sh` passes for all 201 new packages.

## Checked (2026-12-19)
- aws-lc-sys 0.47.0 builds for `x86_64-pc-windows-gnu` under `cargo zigbuild` with cmake
  unavailable (`Building with: CC`, its bundled prebuilt NASM objects), so the cmake
  concern of 2026-12-17-68 no longer holds for this version.

## Consequences
- Two crypto libraries in the binary (ring and aws-lc) until our clients move to aws-lc-rs,
  which is now possible but a separate change.
