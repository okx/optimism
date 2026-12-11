#![allow(missing_docs)]
//! Compares one SLH-DSA-SHA2-128s verification with one `ecrecover` and prints the ratio, as input
//! for recalibrating the flat `SLH_DSA_SHA2_128S_GAS` constant. Run with the backend the node uses:
//! `cargo bench -p alloy-op-evm --bench xlayer_slh_dsa --features revm/secp256k1`. Without it
//! revm falls back to the much slower pure-Rust `k256` and the ratio is badly understated.

use alloy_op_evm::xlayer_slh_dsa::{SLH_DSA_SHA2_128S_GAS, slh_dsa_sha2_128s_run};
use alloy_primitives::{hex, keccak256};
use criterion::{Criterion, criterion_group, criterion_main};
use revm::precompile::secp256k1::ec_recover_run;
use slh_dsa::{Sha2_128s, SigningKey, signature::Keypair};
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

/// Gas charged by the `ecrecover` precompile.
const ECRECOVER_GAS: u64 = 3_000;

const ECRECOVER_INPUT: [u8; 128] = hex!(
    "0000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000001ba3eb8a3051b84c92c81278bac5dc78fd5e2ac6a81052422e66857cce4f8db5ed1fb707adf6fffd4da49a83cd6b99708ef135fda19abb51a38afc6c8aa7d03216"
);

/// A valid `pk ++ msg ++ sig` input over a 32-byte digest, signed with the `slh-dsa` crate.
fn slh_dsa_input() -> Vec<u8> {
    let sk = SigningKey::<Sha2_128s>::slh_keygen_internal(&[1; 16], &[2; 16], &[3; 16]);
    let digest = keccak256(b"xlayer");
    let sig = sk.try_sign_with_context(digest.as_slice(), &[], None).unwrap();
    [sk.verifying_key().to_vec(), digest.to_vec(), sig.to_vec()].concat()
}

fn mean(iterations: u32, mut f: impl FnMut()) -> Duration {
    let start = Instant::now();
    for _ in 0..iterations {
        f();
    }
    start.elapsed() / iterations
}

fn print_ratio(slh_input: &[u8]) {
    let slh = mean(200, || {
        let out = slh_dsa_sha2_128s_run(black_box(slh_input), u64::MAX).unwrap();
        assert_eq!(out.bytes.last(), Some(&1));
    });
    let ecrecover = mean(2_000, || {
        black_box(ec_recover_run(black_box(&ECRECOVER_INPUT), u64::MAX).unwrap());
    });
    let ratio = slh.as_secs_f64() / ecrecover.as_secs_f64();
    println!(
        "slh-dsa-sha2-128s verify: {slh:?}, ecrecover: {ecrecover:?}, ratio: {ratio:.2}x, \
         ecrecover-equivalent gas: {:.0} (current: {})",
        ratio * ECRECOVER_GAS as f64,
        SLH_DSA_SHA2_128S_GAS,
    );
}

fn slh_dsa_vs_ecrecover(c: &mut Criterion) {
    let slh_input = slh_dsa_input();
    print_ratio(&slh_input);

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
