#![allow(missing_docs)]
//! Compares one ML-DSA-65 verification with one `ecrecover` and prints the ratio, as input for
//! calibrating `BASE_GAS` / `GAS_PER_MESSAGE_WORD`. Run with the backend the node uses
//! (`secp256k1` is the C libsecp256k1 binding):
//! `cargo bench -p alloy-op-evm --bench xlayer_ml_dsa --features revm/secp256k1`. Without it
//! revm falls back to the much slower pure-Rust `k256` and the ratio is badly understated.

use alloy_op_evm::xlayer_ml_dsa::{required_gas, run};
use alloy_primitives::hex;
use criterion::{Criterion, criterion_group, criterion_main};
use libcrux_ml_dsa::ml_dsa_65::portable;
use revm::precompile::secp256k1::ec_recover_run;
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

/// Gas charged by the `ecrecover` precompile.
const ECRECOVER_GAS: u64 = 3_000;

const ECRECOVER_INPUT: [u8; 128] = hex!(
    "0000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000001ba3eb8a3051b84c92c81278bac5dc78fd5e2ac6a81052422e66857cce4f8db5ed1fb707adf6fffd4da49a83cd6b99708ef135fda19abb51a38afc6c8aa7d03216"
);

/// A valid `public_key ++ signature ++ message` input over a `msg_len`-byte message.
fn ml_dsa_input(msg_len: usize) -> Vec<u8> {
    let key_pair = portable::generate_key_pair([42; 32]);
    let message = vec![0x5a; msg_len];
    let signature = portable::sign(&key_pair.signing_key, &message, &[], [0; 32]).unwrap();
    [key_pair.verification_key.as_ref().as_slice(), signature.as_ref().as_slice(), &message]
        .concat()
}

fn mean(iterations: u32, mut f: impl FnMut()) -> Duration {
    let start = Instant::now();
    for _ in 0..iterations {
        f();
    }
    start.elapsed() / iterations
}

fn print_ratio(label: &str, input: &[u8], expect_valid: bool, ecrecover: Duration) {
    let ml = mean(200, || {
        let out = run(black_box(input), u64::MAX).unwrap();
        assert_eq!(out.bytes.last(), Some(&u8::from(expect_valid)));
    });
    let ratio = ml.as_secs_f64() / ecrecover.as_secs_f64();
    println!(
        "{label}: ml-dsa-65 verify {ml:?}, ecrecover {ecrecover:?}, ratio {ratio:.2}x, \
         ecrecover-equivalent gas {:.0} (current: {})",
        ratio * ECRECOVER_GAS as f64,
        required_gas(input.len()),
    );
}

fn ml_dsa_vs_ecrecover(c: &mut Criterion) {
    let ecrecover = mean(2_000, || {
        black_box(ec_recover_run(black_box(&ECRECOVER_INPUT), u64::MAX).unwrap());
    });

    let valid_32 = ml_dsa_input(32);
    let valid_1k = ml_dsa_input(1024);
    // Tampered signature: still goes through the full verification path, so it is the worst case
    // an attacker can force with invalid input.
    let mut invalid_32 = valid_32.clone();
    invalid_32[1952 + 100] ^= 1;

    print_ratio("valid, 32 B msg", &valid_32, true, ecrecover);
    print_ratio("valid, 1 KiB msg", &valid_1k, true, ecrecover);
    print_ratio("invalid sig, 32 B msg", &invalid_32, false, ecrecover);

    let mut g = c.benchmark_group("xlayer_ml_dsa");
    g.bench_function("verify_valid_32B", |b| b.iter(|| run(black_box(&valid_32), u64::MAX)));
    g.bench_function("verify_valid_1KiB", |b| b.iter(|| run(black_box(&valid_1k), u64::MAX)));
    g.bench_function("verify_invalid_32B", |b| b.iter(|| run(black_box(&invalid_32), u64::MAX)));
    g.bench_function("ecrecover", |b| {
        b.iter(|| ec_recover_run(black_box(&ECRECOVER_INPUT), u64::MAX))
    });
    g.finish();
}

criterion_group!(benches, ml_dsa_vs_ecrecover);
criterion_main!(benches);
