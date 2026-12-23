# ML-DSA-65 verification test vectors

`ml_dsa_65_verify_vectors.json` is a public set of ML-DSA-65 (FIPS 204) verification test cases:
each case is a public key, a message, a signature, an optional context and the expected result
(`valid` or `invalid`). The invalid cases cover tampered signatures and messages as well as
malformed encodings (bad hints, out-of-range coefficients, wrong lengths).

Source (copied unmodified, Apache-2.0): the C2SP Wycheproof project,
<https://github.com/C2SP/wycheproof>

- Path: `testvectors_v1/mldsa_65_verify_test.json`
- Commit: `c0cfeee0654850a5f407628a00381e6e685227cd`
- SHA-256: `1ca235f61928421a173a171780beb00264ae9155dc33c52a11e1766cc7979034`
- Contents: 210 cases, 79 `valid` and 131 `invalid`. 7 cases use a non-empty context.

Consumer: `alloy-op-evm` (`src/xlayer_ml_dsa_tests.rs`) checks every case against the verifier
with the case's context, and every case through the ML-DSA precompile ABI, whose context is fixed
to empty (so the two valid non-empty-context cases must return `0` there).

To refresh, replace the file, update the commit and hash above, and update the case counts asserted
by the tests.
