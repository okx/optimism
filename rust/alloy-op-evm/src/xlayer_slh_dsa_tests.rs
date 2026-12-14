//! X Layer SLH-DSA-SHA2-128s precompile tests.
//!
//! Positive cases use the NIST ACVP known-answer vector in `testdata/` and signatures generated
//! by the `slh-dsa` crate. Negative, boundary and gas cases call the precompile directly;
//! registration is checked both on the precompile map and through whole transactions.

use super::*;
use crate::{
    xlayer_config_tests::{CONFIG_TEST_BLOCK, seed_effective_config},
    xlayer_precompiles::SLH_DSA_PRECOMPILE_ADDRESS,
    xlayer_slh_dsa::{
        SLH_DSA_SHA2_128S_GAS, SLH_DSA_SHA2_128S_INPUT_LEN, SLH_DSA_SHA2_128S_MSG_LEN,
        SLH_DSA_SHA2_128S_PK_LEN, SLH_DSA_SHA2_128S_SIG_LEN, slh_dsa_sha2_128s_run, verify,
    },
};
use alloy_evm::{
    Evm, EvmEnv, EvmFactory, EvmInternals,
    precompiles::{Precompile, PrecompileInput},
};
use alloy_primitives::{B256, TxKind, U256, hex, keccak256};
use op_revm::{
    xlayer_config::{FEATURE_CONFIG_ENABLED, FEATURE_SLH_DSA, XLayerConfigSnapshot},
    xlayer_eoa_policy::XLAYER_DEVNET_CHAIN_ID,
};
use revm::{
    context::{BlockEnv, CfgEnv, TxEnv},
    context_interface::result::{ExecutionResult, Output},
    database::InMemoryDB,
    precompile::{PrecompileHalt, PrecompileOutput, PrecompileStatus},
};
use slh_dsa::{Sha2_128s, SigningKey, signature::Keypair};

/// NIST ACVP-Server `SLH-DSA-sigGen-FIPS205` internal projection, `tgId` 19 (SHA2-128s,
/// deterministic, external interface, pure, empty context), `tcId` 159. Lines: pk, message,
/// signature (hex). The message is 1143 bytes, so this vector exercises the verification core
/// directly rather than the fixed-layout precompile input.
const ACVP_TC159: &str = include_str!("../testdata/slh_dsa_sha2_128s_acvp_siggen_tc159.txt");

const VALID: B256 = B256::with_last_byte(1);
const INVALID: B256 = B256::ZERO;
const SENDER: Address = Address::repeat_byte(0x11);

struct Vector {
    pk: Vec<u8>,
    msg: Vec<u8>,
    sig: Vec<u8>,
}

impl Vector {
    /// Precompile input in the fixed `pk ++ msg ++ sig` layout.
    fn input(&self) -> Vec<u8> {
        encode(&self.pk, &self.msg, &self.sig)
    }
}

fn acvp_vector() -> Vector {
    let mut lines = ACVP_TC159.lines().map(|line| hex::decode(line.trim()).unwrap());
    let vector = Vector {
        pk: lines.next().unwrap(),
        msg: lines.next().unwrap(),
        sig: lines.next().unwrap(),
    };
    assert_eq!(vector.pk.len(), SLH_DSA_SHA2_128S_PK_LEN);
    assert_eq!(vector.sig.len(), SLH_DSA_SHA2_128S_SIG_LEN);
    assert_eq!(vector.msg.len(), 1143);
    vector
}

fn signing_key(seed: u8) -> SigningKey<Sha2_128s> {
    SigningKey::<Sha2_128s>::slh_keygen_internal(
        &[seed; 16],
        &[seed ^ 0x55; 16],
        &[seed ^ 0xaa; 16],
    )
}

/// Signs the 32-byte `digest` with the crate's pure FIPS 205 `slh-sign` (empty context,
/// deterministic).
fn digest_vector(seed: u8, digest: B256) -> Vector {
    let sk = signing_key(seed);
    let sig = sk.try_sign_with_context(digest.as_slice(), &[], None).unwrap();
    Vector { pk: sk.verifying_key().to_vec(), msg: digest.to_vec(), sig: sig.to_vec() }
}

/// A valid vector over a 32-byte message, as the precompile is meant to be used.
fn valid_vector() -> Vector {
    digest_vector(1, keccak256(b"xlayer"))
}

fn encode(pk: &[u8], msg: &[u8], sig: &[u8]) -> Vec<u8> {
    [pk, msg, sig].concat()
}

fn run(input: &[u8]) -> (B256, u64) {
    let output = slh_dsa_sha2_128s_run(input, u64::MAX).expect("precompile must not halt");
    (B256::try_from(output.bytes.as_ref()).expect("output must be one word"), output.gas_used)
}

fn flip_bit(bytes: &mut [u8], index: usize) {
    bytes[index] ^= 0x01;
}

// --- valid signatures ---------------------------------------------------------------------------

#[test]
fn input_layout_constants() {
    assert_eq!(SLH_DSA_SHA2_128S_INPUT_LEN, 7920);
    assert_eq!(valid_vector().input().len(), SLH_DSA_SHA2_128S_INPUT_LEN);
}

#[test]
fn acvp_known_answer_vector_verifies() {
    let vector = acvp_vector();
    assert!(verify(&vector.pk, &vector.sig, &vector.msg));

    let mut sig = vector.sig.clone();
    flip_bit(&mut sig, 0);
    assert!(!verify(&vector.pk, &sig, &vector.msg));
    let mut msg = vector.msg.clone();
    flip_bit(&mut msg, 0);
    assert!(!verify(&vector.pk, &vector.sig, &msg));
}

#[test]
fn crate_generated_signature_over_digest_verifies() {
    for seed in [1, 2, 3] {
        let vector = digest_vector(seed, keccak256([seed]));
        assert_eq!(run(&vector.input()), (VALID, SLH_DSA_SHA2_128S_GAS), "seed {seed}");
    }
}

// --- invalid signatures -------------------------------------------------------------------------

#[test]
fn flipped_signature_bit_is_rejected() {
    let vector = valid_vector();
    for index in [0, 16, SLH_DSA_SHA2_128S_SIG_LEN / 2, SLH_DSA_SHA2_128S_SIG_LEN - 1] {
        let mut sig = vector.sig.clone();
        flip_bit(&mut sig, index);
        assert_eq!(
            run(&encode(&vector.pk, &vector.msg, &sig)),
            (INVALID, SLH_DSA_SHA2_128S_GAS),
            "sig byte {index}"
        );
    }
}

#[test]
fn flipped_message_bit_is_rejected() {
    let vector = valid_vector();
    for index in [0, SLH_DSA_SHA2_128S_MSG_LEN - 1] {
        let mut msg = vector.msg.clone();
        flip_bit(&mut msg, index);
        assert_eq!(run(&encode(&vector.pk, &msg, &vector.sig)).0, INVALID, "msg byte {index}");
    }
}

#[test]
fn wrong_public_key_is_rejected() {
    let vector = valid_vector();
    for index in [0, SLH_DSA_SHA2_128S_PK_LEN - 1] {
        let mut pk = vector.pk.clone();
        flip_bit(&mut pk, index);
        assert_eq!(run(&encode(&pk, &vector.msg, &vector.sig)).0, INVALID, "pk byte {index}");
    }

    let other_pk = signing_key(2).verifying_key().to_vec();
    assert_eq!(run(&encode(&other_pk, &vector.msg, &vector.sig)).0, INVALID);
}

#[test]
fn other_field_orders_are_rejected() {
    let vector = valid_vector();
    assert_eq!(run(&encode(&vector.pk, &vector.sig, &vector.msg)).0, INVALID);
    assert_eq!(run(&encode(&vector.msg, &vector.pk, &vector.sig)).0, INVALID);
}

#[test]
fn malformed_input_of_full_length_returns_zero_without_panicking() {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let len = SLH_DSA_SHA2_128S_INPUT_LEN;
    let input: Vec<u8> = (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    assert_eq!(run(&input), (INVALID, SLH_DSA_SHA2_128S_GAS), "random input");
    assert_eq!(run(&vec![0u8; len]).0, INVALID, "zero input");
    assert_eq!(run(&vec![0xffu8; len]).0, INVALID, "0xff input");
}

// --- strict input length ------------------------------------------------------------------------

#[test]
fn wrong_input_length_returns_zero_and_charges_the_flat_gas() {
    let valid = valid_vector().input();
    assert_eq!(run(&valid).0, VALID);

    // Truncated at every field boundary and one byte either side of the total length.
    for len in [
        0,
        1,
        SLH_DSA_SHA2_128S_PK_LEN - 1,
        SLH_DSA_SHA2_128S_PK_LEN,
        SLH_DSA_SHA2_128S_PK_LEN + SLH_DSA_SHA2_128S_MSG_LEN,
        SLH_DSA_SHA2_128S_INPUT_LEN - 1,
    ] {
        assert_eq!(run(&valid[..len]), (INVALID, SLH_DSA_SHA2_128S_GAS), "truncated to {len}");
    }

    // A valid signature followed by trailing bytes must be rejected, not ignored.
    for extra in [1, 32, 1000] {
        let mut extended = valid.clone();
        extended.extend(core::iter::repeat_n(0u8, extra));
        assert_eq!(run(&extended), (INVALID, SLH_DSA_SHA2_128S_GAS), "{extra} trailing bytes");
    }
}

// --- gas ----------------------------------------------------------------------------------------

#[test]
fn gas_is_flat_for_valid_and_invalid_input() {
    assert_eq!(SLH_DSA_SHA2_128S_GAS, 30_000);
    let valid = valid_vector().input();
    let mut bad_sig = valid.clone();
    flip_bit(&mut bad_sig, SLH_DSA_SHA2_128S_INPUT_LEN - 1);
    for input in [&valid[..], &bad_sig[..], &[][..], &[0u8; 3][..]] {
        assert_eq!(run(input).1, SLH_DSA_SHA2_128S_GAS, "input len {}", input.len());
    }
}

#[test]
fn insufficient_gas_is_out_of_gas() {
    let input = valid_vector().input();
    assert_eq!(
        slh_dsa_sha2_128s_run(&input, SLH_DSA_SHA2_128S_GAS - 1).unwrap_err(),
        PrecompileHalt::OutOfGas
    );
    assert_eq!(
        slh_dsa_sha2_128s_run(&input, SLH_DSA_SHA2_128S_GAS).unwrap().gas_used,
        SLH_DSA_SHA2_128S_GAS
    );

    // The flat gas is charged before the input is looked at, so short input is no cheaper.
    assert_eq!(
        slh_dsa_sha2_128s_run(&[], SLH_DSA_SHA2_128S_GAS - 1).unwrap_err(),
        PrecompileHalt::OutOfGas
    );

    let output = execute_registered(&input, SLH_DSA_SHA2_128S_GAS - 1);
    assert_eq!(output.status, PrecompileStatus::Halt(PrecompileHalt::OutOfGas));
    let output = execute_registered(&input, SLH_DSA_SHA2_128S_GAS);
    assert!(output.is_success());
    assert_eq!(output.gas_used, SLH_DSA_SHA2_128S_GAS);
    assert_eq!(output.bytes.as_ref(), VALID.as_slice());
}

/// Calls the precompile registered by the EVM, as the interpreter would.
fn execute_registered(data: &[u8], gas: u64) -> PrecompileOutput {
    let mut evm = OpEvmFactory::<OpTx>::default().create_evm(config_db(), env());
    let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
    let precompile = precompiles.get(&SLH_DSA_PRECOMPILE_ADDRESS).unwrap();
    precompile
        .call(PrecompileInput {
            data,
            gas,
            reservoir: 0,
            caller: SENDER,
            value: U256::ZERO,
            is_static: false,
            target_address: SLH_DSA_PRECOMPILE_ADDRESS,
            bytecode_address: SLH_DSA_PRECOMPILE_ADDRESS,
            internals: EvmInternals::from_context(ctx),
        })
        .unwrap()
}

fn env() -> EvmEnv<OpSpecId, BlockEnv> {
    let mut cfg = CfgEnv::new_with_spec(OpSpecId::JOVIAN);
    cfg.chain_id = XLAYER_DEVNET_CHAIN_ID;
    EvmEnv::new(
        cfg,
        BlockEnv {
            number: U256::from(CONFIG_TEST_BLOCK),
            gas_limit: 5_000_000,
            ..Default::default()
        },
    )
}

fn config_db() -> InMemoryDB {
    let mut db = InMemoryDB::default();
    seed_effective_config(
        &mut db,
        (U256::from(1u8) << FEATURE_CONFIG_ENABLED) | (U256::from(1u8) << FEATURE_SLH_DSA),
        Vec::new(),
    );
    db
}

// --- registration -------------------------------------------------------------------------------

#[test]
fn precompile_is_registered_for_every_spec() {
    let config = XLayerConfigSnapshot {
        feature_flags: (U256::from(1u8) << FEATURE_CONFIG_ENABLED) |
            (U256::from(1u8) << FEATURE_SLH_DSA),
        ..Default::default()
    };
    for spec in [OpSpecId::BEDROCK, OpSpecId::ECOTONE, OpSpecId::ISTHMUS, OpSpecId::JOVIAN] {
        let precompiles = XLayerPrecompiles::new(spec, Some(&config)).into_inner();
        assert!(
            precompiles.addresses().any(|address| *address == SLH_DSA_PRECOMPILE_ADDRESS),
            "{spec:?}"
        );
    }
}

#[test]
fn address_does_not_collide_with_op_precompiles() {
    for spec in [OpSpecId::BEDROCK, OpSpecId::ECOTONE, OpSpecId::ISTHMUS, OpSpecId::JOVIAN] {
        assert!(
            !op_revm::precompiles::OpPrecompiles::new_with_spec(spec)
                .precompiles()
                .contains(&SLH_DSA_PRECOMPILE_ADDRESS),
            "{spec:?}"
        );
    }
}

fn call_precompile(data: Vec<u8>) -> Bytes {
    let tx = OpTx(OpTransaction {
        base: TxEnv {
            caller: SENDER,
            chain_id: None,
            gas_limit: 1_000_000,
            kind: TxKind::Call(SLH_DSA_PRECOMPILE_ADDRESS),
            data: Bytes::from(data),
            ..Default::default()
        },
        ..Default::default()
    });
    let mut evm = OpEvmFactory::<OpTx>::default().create_evm(config_db(), env());
    match evm.transact_raw(tx).expect("tx must execute").result {
        ExecutionResult::Success { output: Output::Call(bytes), .. } => bytes,
        other => panic!("unexpected execution result: {other:?}"),
    }
}

#[test]
fn transaction_reaches_precompile() {
    let input = valid_vector().input();
    assert_eq!(call_precompile(input).as_ref(), VALID.as_slice());
    assert_eq!(call_precompile(Vec::new()).as_ref(), INVALID.as_slice());
}

/// Regenerates the end-to-end fixture `testdata/slh_dsa_sha2_128s_e2e_input.hex`:
/// `cargo test -p alloy-op-evm print_e2e_input -- --ignored --nocapture`
#[test]
#[ignore = "prints the end-to-end fixture instead of testing anything"]
fn print_e2e_input() {
    std::println!("E2E_INPUT={}", hex::encode(valid_vector().input()));
}

/// The committed fixture is what [`valid_vector`] produces, and verifies, so end-to-end tests
/// and these tests exercise the same bytes.
#[test]
fn e2e_input_fixture_is_current_and_valid() {
    let fixture = include_str!("../testdata/slh_dsa_sha2_128s_e2e_input.hex");
    let input = hex::decode(fixture.trim()).unwrap();
    assert_eq!(input, valid_vector().input());
    assert_eq!(run(&input), (VALID, SLH_DSA_SHA2_128S_GAS));
}
