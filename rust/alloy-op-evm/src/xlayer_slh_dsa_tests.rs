//! X Layer SLH-DSA-SHA2-128s precompile tests.
//!
//! Positive cases use the NIST ACVP known-answer vector in `testdata/` and signatures generated
//! by the `slh-dsa` crate. Negative, boundary and gas cases call the precompile directly; chain
//! gating is checked both on the precompile map and through whole transactions.

use super::*;
use crate::xlayer_slh_dsa::{
    SLH_DSA_BASE_GAS, SLH_DSA_SHA2_128S_ADDRESS, SLH_DSA_SHA2_128S_MIN_INPUT_LEN,
    SLH_DSA_SHA2_128S_PK_LEN, SLH_DSA_SHA2_128S_SIG_LEN, SLH_DSA_WORD_GAS, slh_dsa_gas,
    slh_dsa_sha2_128s_run, xlayer_slh_dsa_enabled,
};
use alloy_evm::{
    Evm, EvmEnv, EvmFactory, EvmInternals,
    precompiles::{Precompile, PrecompileInput},
};
use alloy_primitives::{B256, TxKind, U256, hex};
use op_revm::xlayer_eoa_policy::{
    XLAYER_DEVNET_CHAIN_ID, XLAYER_MAINNET_CHAIN_ID, XLAYER_TESTNET_CHAIN_ID,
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
/// signature (hex).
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
    fn input(&self) -> Vec<u8> {
        encode(&self.pk, &self.sig, &self.msg)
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

/// Signs `msg` with the crate's pure FIPS 205 `slh-sign` (empty context, deterministic).
fn crate_vector(seed: u8, msg: &[u8]) -> Vector {
    let sk = signing_key(seed);
    let sig = sk.try_sign_with_context(msg, &[], None).unwrap();
    Vector { pk: sk.verifying_key().to_vec(), msg: msg.to_vec(), sig: sig.to_vec() }
}

fn encode(pk: &[u8], sig: &[u8], msg: &[u8]) -> Vec<u8> {
    [pk, sig, msg].concat()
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
fn acvp_known_answer_vector_verifies() {
    let vector = acvp_vector();
    assert_eq!(run(&vector.input()), (VALID, SLH_DSA_BASE_GAS + SLH_DSA_WORD_GAS * 36));
}

#[test]
fn crate_generated_signatures_verify_for_empty_and_long_messages() {
    let long_msg: Vec<u8> = (0..4097u32).map(|i| i as u8).collect();
    for msg in [&[][..], b"xlayer", &long_msg] {
        let vector = crate_vector(1, msg);
        assert_eq!(run(&vector.input()), (VALID, slh_dsa_gas(msg.len())), "msg len {}", msg.len());
    }
}

// --- invalid signatures -------------------------------------------------------------------------

#[test]
fn flipped_signature_bit_is_rejected() {
    let vector = acvp_vector();
    for index in [0, 16, SLH_DSA_SHA2_128S_SIG_LEN / 2, SLH_DSA_SHA2_128S_SIG_LEN - 1] {
        let mut sig = vector.sig.clone();
        flip_bit(&mut sig, index);
        assert_eq!(run(&encode(&vector.pk, &sig, &vector.msg)).0, INVALID, "sig byte {index}");
    }
}

#[test]
fn flipped_message_bit_is_rejected() {
    let vector = acvp_vector();
    for index in [0, vector.msg.len() - 1] {
        let mut msg = vector.msg.clone();
        flip_bit(&mut msg, index);
        assert_eq!(run(&encode(&vector.pk, &vector.sig, &msg)).0, INVALID, "msg byte {index}");
    }

    let mut extended = vector.msg.clone();
    extended.push(0);
    assert_eq!(run(&encode(&vector.pk, &vector.sig, &extended)).0, INVALID);
}

#[test]
fn wrong_public_key_is_rejected() {
    let vector = acvp_vector();
    for index in [0, SLH_DSA_SHA2_128S_PK_LEN - 1] {
        let mut pk = vector.pk.clone();
        flip_bit(&mut pk, index);
        assert_eq!(run(&encode(&pk, &vector.sig, &vector.msg)).0, INVALID, "pk byte {index}");
    }

    let other_pk = signing_key(2).verifying_key().to_vec();
    assert_eq!(run(&encode(&other_pk, &vector.sig, &vector.msg)).0, INVALID);
}

#[test]
fn malformed_input_of_full_length_returns_zero_without_panicking() {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    for len in [SLH_DSA_SHA2_128S_MIN_INPUT_LEN, SLH_DSA_SHA2_128S_MIN_INPUT_LEN + 33] {
        let input: Vec<u8> = (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        assert_eq!(run(&input).0, INVALID, "random input of {len} bytes");
        assert_eq!(run(&vec![0u8; len]).0, INVALID, "zero input of {len} bytes");
        assert_eq!(run(&vec![0xffu8; len]).0, INVALID, "0xff input of {len} bytes");
    }
}

// --- short input --------------------------------------------------------------------------------

#[test]
fn short_input_returns_zero_and_charges_only_base_gas() {
    assert_eq!(SLH_DSA_SHA2_128S_MIN_INPUT_LEN, 7888);
    let vector = acvp_vector();
    let full = vector.input();
    for len in [
        0,
        1,
        SLH_DSA_SHA2_128S_PK_LEN - 1,
        SLH_DSA_SHA2_128S_PK_LEN,
        SLH_DSA_SHA2_128S_PK_LEN + 1,
        SLH_DSA_SHA2_128S_MIN_INPUT_LEN - 1,
    ] {
        assert_eq!(run(&full[..len]), (INVALID, SLH_DSA_BASE_GAS), "input len {len}");
    }
}

// --- gas ----------------------------------------------------------------------------------------

#[test]
fn gas_follows_word_formula_at_word_boundaries() {
    let pk = [0u8; SLH_DSA_SHA2_128S_PK_LEN];
    let sig = [0u8; SLH_DSA_SHA2_128S_SIG_LEN];
    for (msg_len, words) in [(0, 0), (1, 1), (31, 1), (32, 1), (33, 2), (64, 2), (65, 3)] {
        let expected = SLH_DSA_BASE_GAS + SLH_DSA_WORD_GAS * words;
        assert_eq!(slh_dsa_gas(msg_len), expected, "msg len {msg_len}");
        assert_eq!(run(&encode(&pk, &sig, &vec![0u8; msg_len])), (INVALID, expected));
    }
    assert_eq!(slh_dsa_gas(usize::MAX), SLH_DSA_BASE_GAS + SLH_DSA_WORD_GAS * (1u64 << 59));
}

#[test]
fn insufficient_gas_is_out_of_gas() {
    let vector = acvp_vector();
    let input = vector.input();
    let required = slh_dsa_gas(vector.msg.len());
    assert_eq!(slh_dsa_sha2_128s_run(&input, required - 1).unwrap_err(), PrecompileHalt::OutOfGas);
    assert_eq!(slh_dsa_sha2_128s_run(&input, required).unwrap().gas_used, required);

    assert_eq!(
        slh_dsa_sha2_128s_run(&[], SLH_DSA_BASE_GAS - 1).unwrap_err(),
        PrecompileHalt::OutOfGas
    );

    let output = execute_registered(&input, required - 1);
    assert_eq!(output.status, PrecompileStatus::Halt(PrecompileHalt::OutOfGas));
    let output = execute_registered(&input, required);
    assert!(output.is_success());
    assert_eq!(output.gas_used, required);
    assert_eq!(output.bytes.as_ref(), VALID.as_slice());
}

/// Calls the precompile registered by the devnet EVM, as the interpreter would.
fn execute_registered(data: &[u8], gas: u64) -> PrecompileOutput {
    let mut evm = OpEvmFactory::<OpTx>::default()
        .create_evm(InMemoryDB::default(), env(XLAYER_DEVNET_CHAIN_ID));
    let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
    let precompile = precompiles.get(&SLH_DSA_SHA2_128S_ADDRESS).unwrap();
    precompile
        .call(PrecompileInput {
            data,
            gas,
            reservoir: 0,
            caller: SENDER,
            value: U256::ZERO,
            is_static: false,
            target_address: SLH_DSA_SHA2_128S_ADDRESS,
            bytecode_address: SLH_DSA_SHA2_128S_ADDRESS,
            internals: EvmInternals::from_context(ctx),
        })
        .unwrap()
}

fn env(chain_id: u64) -> EvmEnv<OpSpecId, BlockEnv> {
    let mut cfg = CfgEnv::new_with_spec(OpSpecId::JOVIAN);
    cfg.chain_id = chain_id;
    EvmEnv::new(cfg, BlockEnv { gas_limit: 5_000_000, ..Default::default() })
}

// --- chain gating -------------------------------------------------------------------------------

#[test]
fn precompile_is_registered_only_on_devnet() {
    for (chain_id, expected) in [
        (XLAYER_DEVNET_CHAIN_ID, true),
        (XLAYER_TESTNET_CHAIN_ID, false),
        (XLAYER_MAINNET_CHAIN_ID, false),
        (1, false),
        (10, false),
    ] {
        assert_eq!(xlayer_slh_dsa_enabled(chain_id), expected, "chain {chain_id}");
        let precompiles = XLayerPrecompiles::new(OpSpecId::JOVIAN, chain_id).into_inner();
        assert_eq!(
            precompiles.addresses().any(|address| *address == SLH_DSA_SHA2_128S_ADDRESS),
            expected,
            "chain {chain_id}"
        );
    }
}

fn call_precompile(chain_id: u64, data: Vec<u8>) -> Bytes {
    let tx = OpTx(OpTransaction {
        base: TxEnv {
            caller: SENDER,
            chain_id: None,
            gas_limit: 1_000_000,
            kind: TxKind::Call(SLH_DSA_SHA2_128S_ADDRESS),
            data: Bytes::from(data),
            ..Default::default()
        },
        ..Default::default()
    });
    let mut evm = OpEvmFactory::<OpTx>::default().create_evm(InMemoryDB::default(), env(chain_id));
    match evm.transact_raw(tx).expect("tx must execute").result {
        ExecutionResult::Success { output: Output::Call(bytes), .. } => bytes,
        other => panic!("unexpected execution result: {other:?}"),
    }
}

#[test]
fn transaction_reaches_precompile_only_on_devnet() {
    let input = acvp_vector().input();
    assert_eq!(call_precompile(XLAYER_DEVNET_CHAIN_ID, input.clone()).as_ref(), VALID.as_slice());
    assert_eq!(call_precompile(XLAYER_DEVNET_CHAIN_ID, Vec::new()).as_ref(), INVALID.as_slice());
    // Without the precompile the address is an empty account: the call succeeds with no output.
    assert!(call_precompile(XLAYER_MAINNET_CHAIN_ID, input).is_empty());
}
