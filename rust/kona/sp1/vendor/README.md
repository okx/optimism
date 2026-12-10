# Guest-only SHAKE dependency

`libcrux-sha3-0.0.12` comes from the Apache-2.0 crates.io release (`LICENSE` is kept alongside).
The guest workspace (`programs/Cargo.toml`) patches that version locally to dispatch the portable
scalar 24-round Keccak-f[1600] permutation to SP1. The typed bridge accepts exactly 25 aligned u64
lanes. It leaves other backends and native builds on the original code path.

The native alloy-op-evm build uses the unmodified crates.io dependency. This directory is applied only by
the nested SP1 guest workspace patch.

## Changes from the crates.io release

Every source change is gated on `cfg(target_os = "zkvm")`:

- `src/traits.rs`: `KeccakItem::try_sp1_keccak_f1600`, defaulting to `false` (not handled).
- `src/simd/portable.rs`: the scalar `u64` lane implementation forwards the state to
  `sp1_keccak_bridge::permute` and returns `true`.
- `src/generic_keccak.rs`: `keccakf1600` returns early when the hook handled the permutation.
  libcrux stores the state as `st[5 * y + x]`, the same lane order as SP1's `keccak_permute`.
- `Cargo.toml`: adds the zkvm-only `sp1-keccak-bridge` path dependency and an empty `[workspace]`,
  and drops the test, bench and example targets (and their sources), which are not vendored.

`sp1-keccak-bridge` wraps SP1's `syscall_keccak_permute`. The symbol is provided by `sp1-zkvm`,
which the range program links.

To review the patch, diff this directory against the published crate
(`https://static.crates.io/crates/libcrux-sha3/libcrux-sha3-0.0.12.crate`).
