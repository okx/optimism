# Wycheproof ML-DSA-65 verification vectors

`mldsa_65_verify_test.json` is copied unmodified from
[C2SP/wycheproof](https://github.com/C2SP/wycheproof) (Apache-2.0):

- Path: `testvectors_v1/mldsa_65_verify_test.json`
- Commit: `c0cfeee0654850a5f407628a00381e6e685227cd`
- SHA-256: `1ca235f61928421a173a171780beb00264ae9155dc33c52a11e1766cc7979034`
- Contents: 210 vectors, 79 `valid` and 131 `invalid`. 7 vectors use a non-empty context.

Consumers:

- `alloy-op-evm` (`src/xlayer_precompiles.rs`, feature `xlayer-mldsa65`) checks every vector against
  the verifier with the vector's context, and every vector through the ML-DSA precompile ABI, whose
  context is fixed to empty (so the two valid non-empty-context vectors must return `0` there).
- `rust/kona/tests/proofs/sp1_mldsa65_test.go` replays the empty-context vectors (203 vectors, 196
  distinct inputs) as ML-DSA precompile calls in an L2 range and requires the native and SP1 range replays to
  reproduce the reference output root.

To refresh, replace the file, update the commit and hash above, and update the vector counts asserted
by the tests.
