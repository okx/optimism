//! X Layer ML-DSA-65 precompile tests.
//!
//! Positive and negative verification cases use the public ML-DSA-65 verification test vectors in
//! `testdata/ml_dsa_65_verify_vectors.json`, checked directly, through the precompile ABI and
//! through an `XLayer` EVM. Registration is checked on every spec; gas and boundary cases call the
//! precompile directly.

use crate::{
    OpEvmFactory, OpTx, XLayerPrecompiles,
    xlayer_config_tests::{CONFIG_TEST_BLOCK, seed_effective_config},
    xlayer_precompiles::{ML_DSA_PRECOMPILE_ADDRESS, ML_DSA_PRECOMPILE_ID},
};
use alloy_evm::{
    EvmEnv, EvmFactory,
    precompiles::{Precompile, PrecompileInput},
};
use alloy_primitives::{Address, U256};
use op_revm::{
    OpSpecId,
    precompiles::OpPrecompiles,
    xlayer_config::{FEATURE_CONFIG_ENABLED, FEATURE_ML_DSA, XLayerConfigSnapshot},
    xlayer_eoa_policy::XLAYER_DEVNET_CHAIN_ID,
};
use revm::{
    context::{BlockEnv, CfgEnv},
    database::InMemoryDB,
    precompile::{PrecompileId, PrecompileResult},
};

/// Calls the precompile at [`ML_DSA_PRECOMPILE_ADDRESS`] through an `XLayer` EVM on `spec`.
fn call_ml_dsa(spec: OpSpecId, data: &[u8], gas: u64) -> PrecompileResult {
    let mut cfg = CfgEnv::new_with_spec(spec);
    cfg.chain_id = XLAYER_DEVNET_CHAIN_ID;
    let env = EvmEnv::new(
        cfg,
        BlockEnv {
            number: U256::from(CONFIG_TEST_BLOCK),
            gas_limit: 1_000_000,
            ..Default::default()
        },
    );
    let mut db = InMemoryDB::default();
    seed_effective_config(
        &mut db,
        (U256::from(1u8) << FEATURE_CONFIG_ENABLED) | (U256::from(1u8) << FEATURE_ML_DSA),
        Vec::new(),
    );
    let mut evm = OpEvmFactory::<OpTx>::default().create_evm(db, env);
    let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
    let precompile = precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).unwrap();
    precompile.call(PrecompileInput {
        data,
        gas,
        reservoir: 0,
        caller: Address::repeat_byte(0x11),
        value: U256::ZERO,
        is_static: true,
        target_address: ML_DSA_PRECOMPILE_ADDRESS,
        bytecode_address: ML_DSA_PRECOMPILE_ADDRESS,
        internals: alloy_evm::EvmInternals::from_context(ctx),
    })
}

/// Like the SLH-DSA precompile, the verifier is registered on every spec, not gated by a fork.
#[test]
fn ml_dsa_is_registered_for_every_spec() {
    let config = XLayerConfigSnapshot {
        feature_flags: (U256::from(1u8) << FEATURE_CONFIG_ENABLED) |
            (U256::from(1u8) << FEATURE_ML_DSA),
        ..Default::default()
    };
    for spec in [
        OpSpecId::BEDROCK,
        OpSpecId::ECOTONE,
        OpSpecId::ISTHMUS,
        OpSpecId::JOVIAN,
        OpSpecId::KARST,
        OpSpecId::INTEROP,
    ] {
        // op-revm itself never registers anything at this address.
        assert!(
            OpPrecompiles::new_with_spec(spec)
                .precompiles()
                .get(&ML_DSA_PRECOMPILE_ADDRESS)
                .is_none(),
            "{spec:?}"
        );
        let precompiles = XLayerPrecompiles::new(spec, Some(&config)).into_inner();
        let precompile = precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).unwrap();
        assert_eq!(
            precompile.precompile_id(),
            &PrecompileId::custom(ML_DSA_PRECOMPILE_ID),
            "{spec:?}"
        );
    }
}

mod ml_dsa {
    use super::*;
    use crate::xlayer_ml_dsa::{
        BASE_GAS, MIN_INPUT_LEN, PUBLIC_KEY_LEN, required_gas, run, verify,
    };
    use alloc::vec::Vec;
    use alloy_primitives::hex;
    use libcrux_ml_dsa::ml_dsa_65::portable;
    use revm::precompile::{PrecompileHalt, PrecompileOutput};

    /// Public ML-DSA-65 verification test vectors; source and counts in
    /// `testdata/ml_dsa_65_verify_vectors.md`.
    const VERIFY_VECTORS: &str = include_str!("../testdata/ml_dsa_65_verify_vectors.json");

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

    fn verify_vectors() -> Vec<Case> {
        let suite: serde_json::Value = serde_json::from_str(VERIFY_VECTORS).unwrap();
        let hex_field = |value: &serde_json::Value, key: &str| {
            hex::decode(value.get(key).and_then(|v| v.as_str()).unwrap_or("")).unwrap()
        };
        let mut cases = Vec::new();
        for group in suite["testGroups"].as_array().unwrap() {
            let public_key = hex_field(group, "publicKey");
            for test in group["tests"].as_array().unwrap() {
                let tc_id = test["tcId"].as_u64().unwrap();
                cases.push(Case {
                    tc_id,
                    public_key: public_key.clone(),
                    signature: hex_field(test, "sig"),
                    message: hex_field(test, "msg"),
                    context: hex_field(test, "ctx"),
                    valid: match test["result"].as_str().unwrap() {
                        "valid" => true,
                        "invalid" => false,
                        other => panic!("tcId {tc_id}: unexpected result {other}"),
                    },
                });
            }
        }
        assert_eq!(cases.len() as u64, suite["numberOfTests"].as_u64().unwrap());
        cases
    }

    fn valid_case() -> Case {
        verify_vectors().into_iter().find(|case| case.valid && case.context.is_empty()).unwrap()
    }

    fn word(valid: bool) -> [u8; 32] {
        let mut word = [0u8; 32];
        word[31] = u8::from(valid);
        word
    }

    #[test]
    fn verify_vectors_match_expected_results() {
        let cases = verify_vectors();
        for case in &cases {
            assert_eq!(
                verify(&case.public_key, &case.signature, &case.message, &case.context),
                case.valid,
                "tcId {}",
                case.tc_id,
            );
        }
        // Guards against the vector file silently shrinking; update when it is refreshed.
        assert_eq!(cases.len(), 210);
        assert_eq!(cases.iter().filter(|case| case.valid).count(), 79);
    }

    #[test]
    fn verify_vectors_through_precompile_abi() {
        let mut empty_context = 0;
        for case in verify_vectors() {
            let input = case.precompile_input();
            let gas = required_gas(input.len());
            let output = run(&input, gas).unwrap();
            assert_eq!(output.gas_used, gas, "tcId {}", case.tc_id);
            // The ABI fixes the context to empty, so a vector signed with a non-empty context
            // must be rejected even if the vector labels it valid for that context.
            let expected = word(case.valid && case.context.is_empty());
            assert_eq!(output.bytes.as_ref(), &expected, "tcId {}", case.tc_id);
            empty_context += usize::from(case.context.is_empty());
        }
        assert_eq!(empty_context, 203);
    }

    #[test]
    fn verify_vectors_through_xlayer_evm() {
        // Not tied to a fork: Jovian serves the verifier too.
        let mut accepted = 0;
        for case in verify_vectors() {
            let input = case.precompile_input();
            let gas = required_gas(input.len());
            let output = call_ml_dsa(OpSpecId::JOVIAN, &input, gas).unwrap();
            let expected = PrecompileOutput::from_eth_result(run(&input, gas), 0);
            assert_eq!(output.status, expected.status, "tcId {}", case.tc_id);
            assert_eq!(output.gas_used, expected.gas_used, "tcId {}", case.tc_id);
            assert_eq!(output.bytes, expected.bytes, "tcId {}", case.tc_id);
            accepted += usize::from(output.bytes.last() == Some(&1));
        }
        // 79 valid vectors, of which 2 use a non-empty context.
        assert_eq!(accepted, 77);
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
        let output = call_ml_dsa(OpSpecId::KARST, &input, 9_006).unwrap();
        assert!(output.is_success());
        assert_eq!(output.gas_used, 9_006);
        assert_eq!(output.bytes.as_ref(), &word(true));
    }

    #[test]
    fn tampered_message_returns_zero_and_charges_gas() {
        let mut input = valid_case().precompile_input();
        let gas = required_gas(input.len());
        *input.last_mut().unwrap() ^= 1;

        let output = run(&input, gas).unwrap();
        assert_eq!(output.gas_used, gas);
        assert_eq!(output.bytes.as_ref(), &word(false));
    }

    #[test]
    fn short_input_returns_zero_and_charges_base_gas() {
        let input = valid_case().precompile_input();
        for len in [0, 1, PUBLIC_KEY_LEN, MIN_INPUT_LEN - 1] {
            let output = run(&input[..len], u64::MAX).unwrap();
            assert_eq!(output.gas_used, BASE_GAS, "len {len}");
            assert_eq!(output.bytes.as_ref(), &word(false), "len {len}");
        }
        // Through the EVM a short input is a normal result, not a fatal error.
        let output = call_ml_dsa(OpSpecId::KARST, &[0x01], 100_000).unwrap();
        assert!(output.is_success());
        assert_eq!(output.gas_used, BASE_GAS);
    }

    #[test]
    fn insufficient_gas_halts_out_of_gas() {
        let input = valid_case().precompile_input();
        let gas = required_gas(input.len());
        assert!(matches!(run(&input, gas - 1), Err(PrecompileHalt::OutOfGas)));
        assert!(matches!(run(&input[..1], BASE_GAS - 1), Err(PrecompileHalt::OutOfGas)));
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
