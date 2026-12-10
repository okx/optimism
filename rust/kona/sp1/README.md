# `sp1`

This directory contains an integration of [SP1](https://github.com/succinctlabs/sp1) zero-knowledge proof capabilities into Kona, enabling validity proofs for OP Stack state transitions. This integration is derived from the [OP-Succinct](https://github.com/succinctlabs/op-succinct) project.

> **⚠️ Experimental**: The SP1 fault proof integration is currently experimental and under active development. It is not yet recommended for production use.

## Overview

The SP1 integration provides zkVM-based fault proofs for the OP Stack, allowing verifiable state transitions to be proven on-chain. This enables trustless bridging and enhanced security for rollup chains.

## Structure

### Programs (`programs/`)

zkVM programs that execute inside the SP1 prover:

- **`range`**: Verifies OP Stack state transitions across a range of L2 blocks with Ethereum DA. Generates proofs for multi-block execution that can be verified on-chain.
- **`aggregation`**: Aggregates multiple range program proofs into a single proof, enabling efficient verification of longer block ranges.

### Crates (`crates/`)

Supporting libraries for the SP1 fault proof system:

- **`build`**: Build utilities for compiling SP1 programs
- **`client`**: Client-side utilities and types for witness execution in the zkVM
- **`elfs`**: Management and references to compiled ELF binaries
- **`ethereum`**: Ethereum-specific data availability utilities
  - `client/`: Client-side Ethereum DA utilities
  - `host/`: Host-side Ethereum DA witness generation
- **`host`**: Host utilities for witness generation, proof orchestration, and preimage serving
- **`proof`**: High-level proof generation utilities and workflows

### ELF Binaries (`elf/`)

Compiled ELF binaries for the zkVM programs, used by the prover:

- **`aggregation-elf`**: Compiled aggregation program
- **`range-elf`**: Compiled range program. SP1 v6.2.4 no longer exposes a
  separate bump-allocator feature, so this port keeps one range artifact instead
  of separate bump and embedded variants.

In the optimism monorepo port, these files are generated on demand and ignored
by git, matching the Cannon prestate artifact workflow. Generate real v6.2.4
ELFs with `just build-elfs`. Host-toolchain workspace builds embed empty
build-output placeholders when generated ELFs are absent, so proving fails fast
until the real artifacts are built.

## CI TODOs

TODO(#18326): the monorepo's CircleCI runs the
workspace-wide build, clippy, tests, cargo-hack, udeps, docs, typos, and zepter
gates over the SP1 host-side crates that are workspace members. The guest
program entrypoints live in their own workspace for SP1 patch scoping and are
not covered by those host workspace gates. The following standalone-kona GitHub
workflow behavior is not yet reproduced:

- ELF build (`sp1/justfile build-elfs`, Dockerized `cargo-prove --tag v6.2.4`).
  This requires the SP1 v6.2.4 toolchain from `sp1up` and Docker in CI.
- Codecov flag wiring for SP1 coverage.
- no-std checks for the SP1/zkVM crates. The monorepo `rust-check-no-std` job is
  package-allowlisted and does not include SP1; add SP1 there if no-std coverage
  is wanted.

### Guest Precompile Patches

The guest programs (`programs/range` and `programs/aggregation`) are isolated in
`programs/Cargo.toml`, a nested Cargo workspace with its own `Cargo.lock` and
`[patch.crates-io]` table. That workspace patches `sha2`, `sha3`,
`crypto-bigint`, `k256`, `p256`, and `substrate-bn` to the SP1 forks, so the
generated ELFs get zkVM precompile-accelerated crypto without changing the host
`rust/` workspace dependency graph.

The nested workspace also patches `libcrux-sha3` to the vendored copy in `vendor/` (see
[X Layer ML-DSA-65 precompile](#x-layer-ml-dsa-65-precompile-prototype)). The patch only takes
effect when the guest enables `xlayer-mldsa65`.

The range guest also enables `revm`'s `bn` feature in the nested workspace. That
forwards to `revm-precompile`'s `substrate-bn` backend for EIP-196/197 bn128
precompiles. EIP-2537 BLS pairing still uses arkworks and is not SP1 accelerated.

## Usage

The SP1 integration follows the same fault proof workflow as the native Kona implementation, but generates cryptographic proofs of execution:

1. **Range Proof Generation**: The `range` program executes state transitions for a block range in the zkVM, producing a validity proof
2. **Proof Aggregation**: The `aggregation` program combines multiple range proofs into a single proof for efficient on-chain verification
3. **On-chain Verification**: Proofs are submitted to the dispute game contract and verified on L1

## Building

Build utilities are provided in the `build` crate. Programs can be compiled for the zkVM target using the SP1 toolchain.

## Testing (SP1 execute action tests)

The `range-executor` crate (`crates/range-executor`) builds a host binary,
`kona-sp1-range-executor`, that runs the `range` guest in SP1 **execute** mode (no
proving) against a real chain's witness. It accepts the same boot inputs as the native
kona-host `single` CLI, generates the witness via the kona-host preimage server, runs the
`range` ELF in the SP1 emulator, and exits `0` (valid claim) / `1` (invalid claim) / `2`
(infrastructure error) — mirroring the native fault-proof program convention.

The op-e2e action test `TestSP1RangeSimpleEmptyChain`
(`rust/kona/tests/proofs/sp1_simple_program_test.go`) drives this binary against an
in-process action-test chain, exercising the program end-to-end on real inputs. Run it
with:

```bash
cd rust/kona/tests && just action-tests-sp1
```

That recipe builds the guest ELFs (`just build-elfs`, Dockerized SP1 toolchain), builds
the `range-executor` binary (which embeds the `range` ELF), and runs the test with
`KONA_SP1_RANGE_EXECUTOR_PATH` set. The test skips when that variable is unset, so the
heavy SP1 toolchain is only required when explicitly running the SP1 action tests.

For faster coverage of the range-program logic, the same executor also supports
`--native-core`. This mode still generates the real witness, but runs the shared range
core natively instead of executing the SP1 ELF. Use the default SP1 execute path for a
small smoke test of the ELF, SP1 stdin, and public-values boundary; use `--native-core`
when broad action-test coverage would otherwise multiply SP1 emulator cost.

The test covers both an honest claim and an invalid claim. Note the invalid-claim path is
driven by **corrupting the claim in the witness**, not by passing a wrong claimed output
root: witness generation runs on the configured `--claimed-l2-output-root`, and the
host-side generator rejects a wrong one *before* the guest runs (a confusing infra error,
exit 2). So an invalid-claim test keeps the real claim and sets the `--corrupt-claimed-root`
flag (via `WithCorruptClaim()` in the Go harness), which tampers the claim in the generated
witness so the guest re-derives the real root, finds the mismatch, and aborts (exit 1) — a
soundness smoke test that a false transition cannot be executed (and thus could not be
proven). Do **not** write an SP1 negative test by passing a junk `WithL2Claim(...)`.

## X Layer ML-DSA-65 precompile (prototype)

The `XLayerPrecompiles` set in `alloy-op-evm` (`rust/alloy-op-evm/src/xlayer_precompiles.rs`)
serves an ML-DSA-65 (FIPS 204) verification precompile at the X Layer address
`0x786c617965720000000000000000000000000100` (`ML_DSA_PRECOMPILE_ADDRESS`), using the EIP-8355 draft
input/output ABI:

| | |
|---|---|
| Input | `public_key (1952 B) \|\| signature (3309 B) \|\| message`; the context is fixed to empty |
| Output | one 32-byte word: `1` valid, `0` otherwise (never reverts) |
| Gas | `9000 + 6 * ceil(len(message) / 32)`; inputs shorter than 5261 bytes cost `9000` and return `0`; a lower gas limit halts with `OutOfGas` |
| Activation | only with the `xlayer-mldsa65` Cargo feature **and** a Karst (or later) spec |

The feature is off by default; with it off, or on a pre-Karst spec, the scaffold keeps its
not-activated stub at that address. `op-revm` is unchanged and registers nothing there. The feature
is forwarded by `op-reth` → `reth-optimism-evm` → `alloy-op-evm`, and on the proof side by
`kona-sp1-range` / `kona-sp1-range-executor` → `kona-sp1-client-utils` → `alloy-op-evm`.

> **Proof replay gap.** The SP1 guest (`OpZkvmPrecompiles`), its op-succinct counterpart and
> kona-client build their precompile sets from op-revm's `OpPrecompiles`, not from
> `XLayerPrecompiles`, so they do not serve this precompile yet. Until they are switched to
> `XLayerPrecompiles`, a block that calls it is not provable and `TestSP1RangeXLayerMLDSA65` is
> expected to fail.

Verification uses `libcrux-ml-dsa =0.0.12` with `default-features = false` and only `mldsa65`,
calling the portable implementation explicitly, so all nodes and the guest run the same
deterministic code. In the guest workspace only, `[patch.crates-io]` points `libcrux-sha3` at
`vendor/libcrux-sha3-0.0.12`, which routes the portable scalar Keccak-f[1600] permutation to
SP1's `keccak_permute` syscall through `vendor/sp1-keccak-bridge`. Native builds use the
unmodified crates.io release. See [`vendor/README.md`](./vendor/README.md).

Status and limits: prototype only. Gas is not final, testnet/mainnet activation is not
approved, and `libcrux-ml-dsa` is a pre-release that has not been independently audited; it
needs a separate review before any mainnet use.

### Tests

- `cargo test -p alloy-op-evm --features xlayer-mldsa65 xlayer_precompiles` checks every Wycheproof
  ML-DSA-65 vector (`rust/alloy-op-evm/testdata/wycheproof`) and the gas, short-input, out-of-gas and
  fork-registration rules.
- `TestSP1RangeXLayerMLDSA65` (`rust/kona/tests/proofs/sp1_mldsa65_test.go`) builds L2 block 1
  (a caller contract) and block 2 with 16 ML-DSA precompile calls: a short input plus 8 valid and 7 invalid
  Wycheproof vectors. It then replays the range 1 → 2 with `--native-core` and in the SP1 guest;
  both must reproduce the reference output root. The in-process Go sequencer answers the precompile from
  the Wycheproof labels via `PrecompileOverrides`, so the reference does not depend on the Rust
  code under test. Each call logs its result and gas delta into the receipts, so the per-call
  verdict and gas are committed to the output root.

```bash
cd rust/kona/tests && just action-tests-sp1-mldsa65
```

Knobs: `KONA_SP1_MLDSA65_BLOCKS` (measured blocks, default `1`) and
`KONA_SP1_MLDSA65_CALLS_PER_BLOCK` (default `16`) extend the range. The calls cycle through
every distinct empty-context vector, so for example `KONA_SP1_MLDSA65_BLOCKS=13` replays all of
them. `KONA_SP1_MLDSA65_NATIVE_ONLY=1` skips the guest replay, for executors built without
ELFs. `KONA_SP1_RANGE_PROVE_CORE=1` adds `--prove-core` to the guest run.

### Measuring proving cost (`--prove-core`)

`kona-sp1-range-executor single ... --prove-core` runs SP1 execute first, logging
`guest_instructions`. If the claim is valid, it then generates a CPU Core proof, verifies it
locally, logs `proof_seconds`, and checks the proven public values against the claim. It is a
measurement tool only, not a production proving path. It is off by default, so runs without it
are unchanged, and it is mutually exclusive with `--native-core`. A failure while proving exits
with `2` (infrastructure error).

## Dependencies

This integration depends on:
- SP1 SDK and zkVM runtime
- Core Kona libraries (`kona-proof`, `kona-derive`, `kona-executor`, etc.)
- Alloy and OP-Alloy for Ethereum types
- RocksDB for witness data storage

## License and Attribution

This implementation is derived from [OP-Succinct](https://github.com/succinctlabs/op-succinct)
by Succinct Labs and incorporates code licensed under the MIT License and Apache License 2.0.
Significant modifications have been made to integrate with the Kona monorepo architecture.

See [LICENSE-THIRD-PARTY](./LICENSE-THIRD-PARTY) for full license details and attribution.
