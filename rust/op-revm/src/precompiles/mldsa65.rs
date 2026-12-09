//! Experimental X Layer ML-DSA-65 (FIPS 204) verification precompile.
//!
//! The input/output ABI follows the EIP-8355 draft; the address is X Layer specific:
//!
//! - Address: `0x786c617965720000000000000000000000000100` ([`super::XLAYER_MLDSA65_ADDRESS`]),
//!   shared with the `XLayer` PQ precompile scaffold in `alloy-op-evm`.
//! - Input: `public_key (1952 bytes) || signature (3309 bytes) || message`. The FIPS 204 context
//!   string is fixed to the empty string.
//! - Output: one 32-byte word, `1` if the signature is valid and `0` otherwise.
//! - Gas: `9000 + 6 * ceil(len(message) / 32)`. Inputs shorter than `public_key || signature` are
//!   charged the base cost and return `0`. Invalid signatures are charged by the same rule and also
//!   return `0`; the call never reverts. A gas limit below the required gas halts with `OutOfGas`.
//!
//! Verification always uses the libcrux portable implementation, never a platform-specific SIMD
//! backend, so that every node and the SP1 guest run the same deterministic code path. The SP1
//! guest only swaps the Keccak-f[1600] permutation for the zkVM syscall (see
//! `rust/kona/sp1/vendor`).
//!
//! The precompile is compiled only with the `xlayer-mldsa65` feature and registered only in the
//! Karst (and later) precompile set.

use libcrux_ml_dsa::ml_dsa_65::{MLDSA65Signature, MLDSA65VerificationKey, portable};
use revm::{
    precompile::{
        EthPrecompileOutput, EthPrecompileResult, Precompile, PrecompileHalt, PrecompileId,
        eth_precompile_fn,
    },
    primitives::{Address, Bytes},
};
use std::borrow::Cow;

/// Address of the ML-DSA-65 verification precompile.
pub const ADDRESS: Address = super::XLAYER_MLDSA65_ADDRESS;
/// Length of an encoded ML-DSA-65 public (verification) key.
pub const PUBLIC_KEY_LEN: usize = 1952;
/// Length of an encoded ML-DSA-65 signature.
pub const SIGNATURE_LEN: usize = 3309;
/// Minimum input length: `public_key || signature` with an empty message.
pub const MIN_INPUT_LEN: usize = PUBLIC_KEY_LEN + SIGNATURE_LEN;
/// Base gas charged for every call.
pub const BASE_GAS: u64 = 9_000;
/// Gas charged per (rounded up) 32-byte word of message.
pub const GAS_PER_MESSAGE_WORD: u64 = 6;

/// ML-DSA-65 verification precompile.
pub const MLDSA65_VERIFY: Precompile =
    Precompile::new(PrecompileId::Custom(Cow::Borrowed("MLDSA65VERIFY")), ADDRESS, mldsa65_verify);

eth_precompile_fn!(mldsa65_verify, run);

/// Returns the gas required for an input of `input_len` bytes.
///
/// Only the bytes after `public_key || signature` are charged per word, so a short input costs
/// exactly [`BASE_GAS`].
pub const fn required_gas(input_len: usize) -> u64 {
    let message_words = input_len.saturating_sub(MIN_INPUT_LEN).div_ceil(32) as u64;
    BASE_GAS.saturating_add(GAS_PER_MESSAGE_WORD.saturating_mul(message_words))
}

/// Runs the ML-DSA-65 verification precompile.
pub fn run(input: &[u8], gas_limit: u64) -> EthPrecompileResult {
    let gas = required_gas(input.len());
    if gas_limit < gas {
        return Err(PrecompileHalt::OutOfGas);
    }

    let valid = input.len() >= MIN_INPUT_LEN && {
        let (encoded, message) = input.split_at(MIN_INPUT_LEN);
        let (public_key, signature) = encoded.split_at(PUBLIC_KEY_LEN);
        verify(public_key, signature, message, &[])
    };

    let mut output = [0u8; 32];
    output[31] = u8::from(valid);
    Ok(EthPrecompileOutput::new(gas, Bytes::copy_from_slice(&output)))
}

/// Verifies an ML-DSA-65 `signature` over `message` and `context` with the portable backend.
///
/// Returns `false` for a key or signature of the wrong length, a context longer than 255 bytes,
/// a malformed encoding, or an invalid signature. The precompile always passes an empty
/// `context`.
pub fn verify(public_key: &[u8], signature: &[u8], message: &[u8], context: &[u8]) -> bool {
    let (Ok(public_key), Ok(signature)) =
        (<[u8; PUBLIC_KEY_LEN]>::try_from(public_key), <[u8; SIGNATURE_LEN]>::try_from(signature))
    else {
        return false;
    };
    portable::verify(
        &MLDSA65VerificationKey::new(public_key),
        message,
        context,
        &MLDSA65Signature::new(signature),
    )
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OpSpecId, precompiles::OpPrecompiles};
    use alloy_primitives::hex;
    use revm::precompile::PrecompileStatus;
    use serde::Deserialize;

    /// Wycheproof `mldsa_65_verify_test.json`, see `testdata/wycheproof/README.md`.
    const WYCHEPROOF: &str = include_str!("../../testdata/wycheproof/mldsa_65_verify_test.json");

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Suite {
        number_of_tests: usize,
        test_groups: Vec<Group>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Group {
        public_key: String,
        tests: Vec<Vector>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Vector {
        tc_id: u64,
        msg: String,
        sig: String,
        #[serde(default)]
        ctx: String,
        result: String,
    }

    struct Case {
        tc_id: u64,
        public_key: Vec<u8>,
        signature: Vec<u8>,
        message: Vec<u8>,
        context: Vec<u8>,
        valid: bool,
    }

    impl Case {
        fn precompile_input(&self) -> Vec<u8> {
            [self.public_key.as_slice(), &self.signature, &self.message].concat()
        }
    }

    fn wycheproof() -> Vec<Case> {
        let suite: Suite = serde_json::from_str(WYCHEPROOF).unwrap();
        let cases: Vec<Case> = suite
            .test_groups
            .iter()
            .flat_map(|group| {
                group.tests.iter().map(|test| Case {
                    tc_id: test.tc_id,
                    public_key: hex::decode(&group.public_key).unwrap(),
                    signature: hex::decode(&test.sig).unwrap(),
                    message: hex::decode(&test.msg).unwrap(),
                    context: hex::decode(&test.ctx).unwrap(),
                    valid: match test.result.as_str() {
                        "valid" => true,
                        "invalid" => false,
                        other => panic!("tcId {}: unexpected result {other}", test.tc_id),
                    },
                })
            })
            .collect();
        assert_eq!(cases.len(), suite.number_of_tests);
        cases
    }

    fn valid_case() -> Case {
        wycheproof().into_iter().find(|case| case.valid && case.context.is_empty()).unwrap()
    }

    #[test]
    fn wycheproof_vectors_match_expected_results() {
        let cases = wycheproof();
        for case in &cases {
            assert_eq!(
                verify(&case.public_key, &case.signature, &case.message, &case.context),
                case.valid,
                "tcId {}",
                case.tc_id,
            );
        }
        // Guards against the vector file silently shrinking; update when the vendored set is
        // refreshed.
        assert_eq!(cases.len(), 210);
        assert_eq!(cases.iter().filter(|case| case.valid).count(), 79);
    }

    #[test]
    fn wycheproof_vectors_through_precompile_abi() {
        let mut empty_context = 0;
        for case in wycheproof() {
            let input = case.precompile_input();
            let gas = required_gas(input.len());
            let output = run(&input, gas).unwrap();
            assert_eq!(output.gas_used, gas, "tcId {}", case.tc_id);

            // The ABI fixes the context to empty, so a vector signed with a non-empty context
            // must be rejected even if Wycheproof labels it valid for that context.
            let expected = case.valid && case.context.is_empty();
            let mut word = [0u8; 32];
            word[31] = u8::from(expected);
            assert_eq!(output.bytes.as_ref(), &word, "tcId {}", case.tc_id);
            empty_context += usize::from(case.context.is_empty());
        }
        assert_eq!(empty_context, 203);
    }

    #[test]
    fn karst_registration_only() {
        for spec in [OpSpecId::ISTHMUS, OpSpecId::JOVIAN] {
            assert!(OpPrecompiles::new_with_spec(spec).precompiles().get(&ADDRESS).is_none());
        }
        for spec in [OpSpecId::KARST, OpSpecId::INTEROP] {
            let precompile = OpPrecompiles::new_with_spec(spec).precompiles().get(&ADDRESS);
            assert_eq!(precompile.unwrap().id(), MLDSA65_VERIFY.id());
        }
    }

    #[test]
    fn valid_signature_over_32_byte_message() {
        let key_pair = portable::generate_key_pair([42; 32]);
        let message = [7; 32];
        let signature = portable::sign(&key_pair.signing_key, &message, &[], [0; 32]).unwrap();
        let input: Vec<u8> = [
            key_pair.verification_key.as_ref().as_slice(),
            signature.as_ref().as_slice(),
            message.as_slice(),
        ]
        .concat();

        assert_eq!(required_gas(input.len()), 9_006);
        let output = MLDSA65_VERIFY.execute(&input, 9_006, 0).unwrap();
        assert_eq!(output.status, PrecompileStatus::Success);
        assert_eq!(output.gas_used, 9_006);
        assert_eq!(output.bytes.len(), 32);
        assert_eq!(output.bytes[31], 1);
        assert!(output.bytes[..31].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn tampered_message_returns_zero_and_charges_gas() {
        let case = valid_case();
        let mut input = case.precompile_input();
        let gas = required_gas(input.len());
        *input.last_mut().unwrap() ^= 1;

        let output = MLDSA65_VERIFY.execute(&input, gas, 0).unwrap();
        assert_eq!(output.status, PrecompileStatus::Success);
        assert_eq!(output.gas_used, gas);
        assert_eq!(output.bytes.as_ref(), &[0; 32]);
    }

    #[test]
    fn short_input_returns_zero_and_charges_base_gas() {
        let input = valid_case().precompile_input();
        for len in [0, 1, PUBLIC_KEY_LEN, MIN_INPUT_LEN - 1] {
            let output = MLDSA65_VERIFY.execute(&input[..len], u64::MAX, 0).unwrap();
            assert_eq!(output.status, PrecompileStatus::Success, "len {len}");
            assert_eq!(output.gas_used, BASE_GAS, "len {len}");
            assert_eq!(output.bytes.as_ref(), &[0; 32], "len {len}");
        }
    }

    #[test]
    fn insufficient_gas_halts_out_of_gas() {
        let input = valid_case().precompile_input();
        let gas = required_gas(input.len());
        let output = MLDSA65_VERIFY.execute(&input, gas - 1, 0).unwrap();
        assert_eq!(output.status, PrecompileStatus::Halt(PrecompileHalt::OutOfGas));

        let output = MLDSA65_VERIFY.execute(&input[..1], BASE_GAS - 1, 0).unwrap();
        assert_eq!(output.status, PrecompileStatus::Halt(PrecompileHalt::OutOfGas));
    }

    #[test]
    fn gas_rounds_message_up_to_words() {
        assert_eq!(required_gas(0), BASE_GAS);
        assert_eq!(required_gas(MIN_INPUT_LEN), BASE_GAS);
        assert_eq!(required_gas(MIN_INPUT_LEN + 1), BASE_GAS + 6);
        assert_eq!(required_gas(MIN_INPUT_LEN + 32), BASE_GAS + 6);
        assert_eq!(required_gas(MIN_INPUT_LEN + 33), BASE_GAS + 12);
        assert_eq!(
            required_gas(usize::MAX),
            BASE_GAS + 6 * (usize::MAX - MIN_INPUT_LEN).div_ceil(32) as u64
        );
    }
}
