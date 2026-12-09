#![allow(missing_docs)]
//! Compares one SLH-DSA-SHA2-128s verification with one `ecrecover` and prints the ratio, as input
//! for recalibrating the placeholder `SLH_DSA_BASE_GAS` / `SLH_DSA_WORD_GAS` constants.

use alloy_op_evm::xlayer_slh_dsa::{SLH_DSA_BASE_GAS, slh_dsa_gas, slh_dsa_sha2_128s_run};
use alloy_primitives::hex;
use criterion::{Criterion, criterion_group, criterion_main};
use revm::precompile::secp256k1::ec_recover_run;
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

/// NIST ACVP SLH-DSA-SHA2-128s vector (pk, message, signature), see `xlayer_slh_dsa_tests`.
const ACVP_TC159: &str = include_str!("../testdata/slh_dsa_sha2_128s_acvp_siggen_tc159.txt");

/// Gas charged by the `ecrecover` precompile.
const ECRECOVER_GAS: u64 = 3_000;

const ECRECOVER_INPUT: [u8; 128] = hex!(
    "0000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000001ba3eb8a3051b84c92c81278bac5dc78fd5e2ac6a81052422e66857cce4f8db5ed1fb707adf6fffd4da49a83cd6b99708ef135fda19abb51a38afc6c8aa7d03216"
);

fn slh_dsa_input() -> (Vec<u8>, usize) {
    let mut lines = ACVP_TC159.lines().map(|line| hex::decode(line.trim()).unwrap());
    let (pk, msg, sig) = (lines.next().unwrap(), lines.next().unwrap(), lines.next().unwrap());
    let msg_len = msg.len();
    ([pk, sig, msg].concat(), msg_len)
}

fn mean(iterations: u32, mut f: impl FnMut()) -> Duration {
    let start = Instant::now();
    for _ in 0..iterations {
        f();
    }
    start.elapsed() / iterations
}

fn print_ratio(slh_input: &[u8], msg_len: usize) {
    let slh = mean(200, || {
        let out = slh_dsa_sha2_128s_run(black_box(slh_input), u64::MAX).unwrap();
        assert_eq!(out.bytes.last(), Some(&1));
    });
    let ecrecover = mean(2_000, || {
        black_box(ec_recover_run(black_box(&ECRECOVER_INPUT), u64::MAX).unwrap());
    });
    let ratio = slh.as_secs_f64() / ecrecover.as_secs_f64();
    println!(
        "slh-dsa-sha2-128s verify ({msg_len}-byte msg): {slh:?}, ecrecover: {ecrecover:?}, \
         ratio: {ratio:.2}x, ecrecover-equivalent gas: {:.0} (current: {}, base {})",
        ratio * ECRECOVER_GAS as f64,
        slh_dsa_gas(msg_len),
        SLH_DSA_BASE_GAS,
    );
}

fn slh_dsa_vs_ecrecover(c: &mut Criterion) {
    let (slh_input, msg_len) = slh_dsa_input();
    print_ratio(&slh_input, msg_len);

    let mut g = c.benchmark_group("xlayer_slh_dsa");
    g.bench_function("slh_dsa_sha2_128s_verify", |b| {
        b.iter(|| slh_dsa_sha2_128s_run(black_box(&slh_input), u64::MAX))
    });
    g.bench_function("ecrecover", |b| {
        b.iter(|| ec_recover_run(black_box(&ECRECOVER_INPUT), u64::MAX))
    });
    g.finish();
}

criterion_group!(benches, slh_dsa_vs_ecrecover);
criterion_main!(benches);
