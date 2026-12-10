//! XLayer-specific precompile set.

use alloc::string::ToString;
use alloy_evm::precompiles::{DynPrecompile, PrecompileInput, PrecompilesMap};
use alloy_primitives::{Address, Bytes, U256, address};
use op_revm::{
    OpSpecId,
    precompiles::OpPrecompiles,
    xlayer_eoa_policy::{
        ENABLED_SLOT, ecrecover_tx_key, eoa_sign_disabled_key, xlayer_eoa_policy_contract,
    },
};
use revm::precompile::{PrecompileError, PrecompileId, PrecompileOutput, PrecompileResult};

pub(crate) const ECRECOVER_ADDRESS: Address =
    address!("0x0000000000000000000000000000000000000001");
/// Address of the `XLayer` ML-DSA-65 verification precompile (`"xlayer"` ASCII prefix + `0x0100`).
pub const ML_DSA_PRECOMPILE_ADDRESS: Address =
    address!("0x786c617965720000000000000000000000000100");
const SLH_DSA_PRECOMPILE_ADDRESS: Address = address!("0x786c617965720000000000000000000000000101");

/// `XLayer` precompile set built on top of the OP precompile baseline.
#[derive(Debug)]
pub struct XLayerPrecompiles {
    inner: PrecompilesMap,
}

impl XLayerPrecompiles {
    /// Builds the `XLayer` precompile set for one OP spec.
    pub fn new(spec_id: OpSpecId) -> Self {
        let mut inner =
            PrecompilesMap::from_static(OpPrecompiles::new_with_spec(spec_id).precompiles());
        if should_xlayer_precompile(&ECRECOVER_ADDRESS) {
            inner.map_precompile(&ECRECOVER_ADDRESS, |_| {
                DynPrecompile::new_stateful(PrecompileId::EcRec, policy_ecrecover)
            });
        }
        if should_xlayer_precompile(&ML_DSA_PRECOMPILE_ADDRESS) {
            inner.apply_precompile(&ML_DSA_PRECOMPILE_ADDRESS, |_| Some(ml_dsa_for_spec(spec_id)));
        }
        if should_xlayer_precompile(&SLH_DSA_PRECOMPILE_ADDRESS) {
            inner.apply_precompile(&SLH_DSA_PRECOMPILE_ADDRESS, |_| {
                Some(DynPrecompile::new(PrecompileId::custom("xlayer-slh-dsa"), slh_dsa_precompile))
            });
        }
        Self { inner }
    }

    /// Replaces an existing precompile for this `XLayer` EVM.
    pub fn map_precompile(
        &mut self,
        address: &Address,
        f: impl FnOnce(DynPrecompile) -> DynPrecompile + Send + Sync + 'static,
    ) {
        self.inner.map_precompile(address, f);
    }

    /// Adds, replaces, or removes a precompile at `address`.
    ///
    /// Use this for future `XLayer` precompiles that do not exist in `OpPrecompiles`.
    pub fn apply_precompile(
        &mut self,
        address: &Address,
        f: impl FnOnce(Option<DynPrecompile>) -> Option<DynPrecompile>,
    ) {
        self.inner.apply_precompile(address, f);
    }

    /// Returns the underlying precompile map expected by the OP EVM.
    pub fn into_inner(self) -> PrecompilesMap {
        self.inner
    }
}

fn policy_ecrecover(mut input: PrecompileInput<'_>) -> PrecompileResult {
    let mut output = PrecompileOutput::from_eth_result(
        revm::precompile::secp256k1::ec_recover_run(input.data, input.gas),
        input.reservoir,
    );
    if !output.status.is_success() || output.bytes.len() < 32 {
        return Ok(output);
    }

    let Some(policy) = xlayer_eoa_policy_contract(input.internals.chain_id()) else {
        return Ok(output);
    };
    let enabled = input
        .internals
        .sload(policy, ENABLED_SLOT.into())
        .map_err(|err| PrecompileError::Fatal(err.to_string()))?
        .data;
    if enabled == U256::ZERO {
        return Ok(output);
    }

    let recovered = Address::from_slice(&output.bytes[12..32]);
    let disabled = input
        .internals
        .sload(policy, eoa_sign_disabled_key(recovered).into())
        .map_err(|err| PrecompileError::Fatal(err.to_string()))?
        .data;
    if disabled == U256::ZERO ||
        input.internals.tload(policy, ecrecover_tx_key(input.caller).into()) != U256::ZERO
    {
        return Ok(output);
    }

    output.bytes = Bytes::new();
    Ok(output)
}

const fn should_xlayer_precompile(_address: &Address) -> bool {
    // TODO: replace with the XLayer precompile configuration contract check.
    true
}

/// [`PrecompileId`] of the ML-DSA-65 verification precompile.
pub const ML_DSA_PRECOMPILE_ID: &str = "xlayer-mldsa65-verify";
/// [`PrecompileId`] of the not-activated ML-DSA scaffold stub.
const ML_DSA_STUB_ID: &str = "xlayer-ml-dsa";

/// Selects the precompile served at [`ML_DSA_PRECOMPILE_ADDRESS`] for `spec_id`.
///
/// The ML-DSA-65 verifier is active only with the `xlayer-mldsa65` feature on Karst and later.
/// Otherwise the scaffold stub is kept.
#[cfg(feature = "xlayer-mldsa65")]
fn ml_dsa_for_spec(spec_id: OpSpecId) -> DynPrecompile {
    if spec_id.is_enabled_in(OpSpecId::KARST) {
        DynPrecompile::new(PrecompileId::custom(ML_DSA_PRECOMPILE_ID), ml_dsa_precompile)
    } else {
        ml_dsa_stub()
    }
}

/// Without the `xlayer-mldsa65` feature the verifier is not compiled in; the stub is kept.
#[cfg(not(feature = "xlayer-mldsa65"))]
fn ml_dsa_for_spec(_spec_id: OpSpecId) -> DynPrecompile {
    ml_dsa_stub()
}

fn ml_dsa_stub() -> DynPrecompile {
    DynPrecompile::new(PrecompileId::custom(ML_DSA_STUB_ID), ml_dsa_not_activated)
}

/// ML-DSA-65 (FIPS 204) verification precompile. See [`mldsa65`] for the ABI and gas rules.
#[cfg(feature = "xlayer-mldsa65")]
fn ml_dsa_precompile(input: PrecompileInput<'_>) -> PrecompileResult {
    Ok(PrecompileOutput::from_eth_result(mldsa65::run(input.data, input.gas), input.reservoir))
}

fn ml_dsa_not_activated(_input: PrecompileInput<'_>) -> PrecompileResult {
    // TODO: replace with the XLayer precompile activation check.
    Err(PrecompileError::Fatal("ML-DSA precompile not activated".into()))
}

/// Experimental `XLayer` ML-DSA-65 (FIPS 204) verification.
///
/// The input/output ABI follows the EIP-8355 draft; the address is `XLayer` specific:
///
/// - Address: [`ML_DSA_PRECOMPILE_ADDRESS`].
/// - Input: `public_key (1952 bytes) || signature (3309 bytes) || message`. The FIPS 204 context
///   string is fixed to the empty string.
/// - Output: one 32-byte word, `1` if the signature is valid and `0` otherwise.
/// - Gas: `9000 + 6 * ceil(len(message) / 32)`. Inputs shorter than `public_key || signature` are
///   charged the base cost and return `0`. Invalid signatures are charged by the same rule and also
///   return `0`; the call never reverts. A gas limit below the required gas halts with `OutOfGas`.
///
/// Verification always uses the libcrux portable implementation, never a platform-specific SIMD
/// backend, so that every node runs the same deterministic code path.
#[cfg(feature = "xlayer-mldsa65")]
pub mod mldsa65 {
    use alloy_primitives::Bytes;
    use libcrux_ml_dsa::ml_dsa_65::{MLDSA65Signature, MLDSA65VerificationKey, portable};
    use revm::precompile::{EthPrecompileOutput, EthPrecompileResult, PrecompileHalt};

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
    /// Returns `false` for a key or signature of the wrong length, a context longer than 255
    /// bytes, a malformed encoding, or an invalid signature. The precompile always passes an empty
    /// `context`.
    pub fn verify(public_key: &[u8], signature: &[u8], message: &[u8], context: &[u8]) -> bool {
        let (Ok(public_key), Ok(signature)) = (
            <[u8; PUBLIC_KEY_LEN]>::try_from(public_key),
            <[u8; SIGNATURE_LEN]>::try_from(signature),
        ) else {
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
}

fn slh_dsa_precompile(_input: PrecompileInput<'_>) -> PrecompileResult {
    // TODO: implement the SLH-DSA precompile.
    Err(PrecompileError::Fatal("SLH-DSA precompile not implemented".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OpEvmFactory, OpTx};
    use alloy_evm::{EvmEnv, EvmFactory, precompiles::Precompile};
    use alloy_primitives::hex;
    use op_revm::xlayer_eoa_policy::{
        ENABLED_SLOT, XLAYER_DEVNET_CHAIN_ID, XLAYER_DEVNET_EOA_POLICY_CONTRACT, ecrecover_tx_key,
        eoa_sign_disabled_key,
    };
    use revm::{
        context::{BlockEnv, CfgEnv},
        context_interface::{ContextTr, JournalTr},
        database::InMemoryDB,
    };

    const RECOVERED: Address = address!("0x70997970C51812dc3A010C7d01b50e0d17dc79C8");

    fn test_env() -> EvmEnv<OpSpecId, BlockEnv> {
        let mut cfg = CfgEnv::new_with_spec(OpSpecId::JOVIAN);
        cfg.chain_id = XLAYER_DEVNET_CHAIN_ID;
        EvmEnv::new(cfg, BlockEnv { gas_limit: 1_000_000, ..Default::default() })
    }

    fn enabled_policy_db_with_disabled(account: Address) -> InMemoryDB {
        let mut db = InMemoryDB::default();
        db.insert_account_storage(
            XLAYER_DEVNET_EOA_POLICY_CONTRACT,
            ENABLED_SLOT.into(),
            U256::from(1),
        )
        .unwrap();
        db.insert_account_storage(
            XLAYER_DEVNET_EOA_POLICY_CONTRACT,
            eoa_sign_disabled_key(account).into(),
            U256::from(1),
        )
        .unwrap();
        db
    }

    fn disabled_policy_db() -> InMemoryDB {
        enabled_policy_db_with_disabled(RECOVERED)
    }

    fn ecrecover_input() -> [u8; 128] {
        hex!(
            "0000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000001ba3eb8a3051b84c92c81278bac5dc78fd5e2ac6a81052422e66857cce4f8db5ed1fb707adf6fffd4da49a83cd6b99708ef135fda19abb51a38afc6c8aa7d03216"
        )
    }

    #[test]
    fn xlayer_precompiles_can_add_future_precompile() {
        let future_precompile = address!("0x0000000000000000000000000000000000000100");
        let mut precompiles = XLayerPrecompiles::new(OpSpecId::JOVIAN);
        precompiles.apply_precompile(&future_precompile, |_| {
            Some(DynPrecompile::new(PrecompileId::Identity, |_| {
                Ok(PrecompileOutput::new(0, Bytes::new(), 0))
            }))
        });

        let precompiles = precompiles.into_inner();
        assert!(precompiles.addresses().any(|address| *address == future_precompile));
    }

    #[test]
    fn xlayer_registers_pq_precompiles() {
        let precompiles = XLayerPrecompiles::new(OpSpecId::JOVIAN).into_inner();
        assert!(precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).is_some());
        assert!(precompiles.get(&SLH_DSA_PRECOMPILE_ADDRESS).is_some());
    }

    /// Calls the precompile at [`ML_DSA_PRECOMPILE_ADDRESS`] through an `XLayer` EVM on `spec`.
    fn call_ml_dsa(spec: OpSpecId, data: &[u8], gas: u64) -> PrecompileResult {
        let mut cfg = CfgEnv::new_with_spec(spec);
        cfg.chain_id = XLAYER_DEVNET_CHAIN_ID;
        let env = EvmEnv::new(cfg, BlockEnv { gas_limit: 1_000_000, ..Default::default() });
        let mut evm = OpEvmFactory::<OpTx>::default().create_evm(InMemoryDB::default(), env);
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

    #[test]
    fn ml_dsa_registration_per_spec() {
        let active = cfg!(feature = "xlayer-mldsa65");
        for (spec, from_karst) in [
            (OpSpecId::ISTHMUS, false),
            (OpSpecId::JOVIAN, false),
            (OpSpecId::KARST, true),
            (OpSpecId::INTEROP, true),
        ] {
            // op-revm itself never registers anything at this address.
            assert!(
                OpPrecompiles::new_with_spec(spec)
                    .precompiles()
                    .get(&ML_DSA_PRECOMPILE_ADDRESS)
                    .is_none(),
                "{spec:?}"
            );
            let precompiles = XLayerPrecompiles::new(spec).into_inner();
            let precompile = precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).unwrap();
            let expected = if active && from_karst { ML_DSA_PRECOMPILE_ID } else { ML_DSA_STUB_ID };
            assert_eq!(precompile.precompile_id(), &PrecompileId::custom(expected), "{spec:?}");
        }
    }

    #[test]
    fn ml_dsa_stub_is_fatal_before_karst() {
        let result = call_ml_dsa(OpSpecId::JOVIAN, &[0x01], 100_000);
        assert!(matches!(result, Err(PrecompileError::Fatal(_))));
    }

    #[cfg(feature = "xlayer-mldsa65")]
    mod ml_dsa {
        use super::*;
        use crate::xlayer_precompiles::mldsa65::{
            BASE_GAS, MIN_INPUT_LEN, PUBLIC_KEY_LEN, required_gas, run, verify,
        };
        use alloc::vec::Vec;
        use libcrux_ml_dsa::ml_dsa_65::portable;
        use revm::precompile::PrecompileHalt;

        /// Wycheproof `mldsa_65_verify_test.json`, see `testdata/wycheproof/README.md`.
        const WYCHEPROOF: &str = include_str!("../testdata/wycheproof/mldsa_65_verify_test.json");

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
            let suite: serde_json::Value = serde_json::from_str(WYCHEPROOF).unwrap();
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
            wycheproof().into_iter().find(|case| case.valid && case.context.is_empty()).unwrap()
        }

        fn word(valid: bool) -> [u8; 32] {
            let mut word = [0u8; 32];
            word[31] = u8::from(valid);
            word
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
            // Guards against the vector file silently shrinking; update when it is refreshed.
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
                let expected = word(case.valid && case.context.is_empty());
                assert_eq!(output.bytes.as_ref(), &expected, "tcId {}", case.tc_id);
                empty_context += usize::from(case.context.is_empty());
            }
            assert_eq!(empty_context, 203);
        }

        #[test]
        fn wycheproof_vectors_through_xlayer_evm_on_karst() {
            let mut accepted = 0;
            for case in wycheproof() {
                let input = case.precompile_input();
                let gas = required_gas(input.len());
                let output = call_ml_dsa(OpSpecId::KARST, &input, gas).unwrap();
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

    #[test]
    fn policy_blocks_disabled_ecrecover() {
        let mut evm = OpEvmFactory::<OpTx>::default().create_evm(disabled_policy_db(), test_env());
        let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
        let precompile = precompiles.get(&ECRECOVER_ADDRESS).unwrap();
        let result = precompile
            .call(PrecompileInput {
                data: &ecrecover_input(),
                gas: 100_000,
                reservoir: 0,
                caller: Address::repeat_byte(0x11),
                value: U256::ZERO,
                is_static: false,
                target_address: ECRECOVER_ADDRESS,
                bytecode_address: ECRECOVER_ADDRESS,
                internals: alloy_evm::EvmInternals::from_context(ctx),
            })
            .unwrap();

        assert!(result.is_success());
        assert!(result.bytes.is_empty());
    }

    #[test]
    fn tx_scope_allows_disabled_ecrecover() {
        let caller = Address::repeat_byte(0x22);
        let mut evm = OpEvmFactory::<OpTx>::default().create_evm(disabled_policy_db(), test_env());
        evm.inner.0.ctx.journal_mut().tstore(
            XLAYER_DEVNET_EOA_POLICY_CONTRACT,
            ecrecover_tx_key(caller).into(),
            U256::from(1),
        );
        let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
        let precompile = precompiles.get(&ECRECOVER_ADDRESS).unwrap();
        let result = precompile
            .call(PrecompileInput {
                data: &ecrecover_input(),
                gas: 100_000,
                reservoir: 0,
                caller,
                value: U256::ZERO,
                is_static: false,
                target_address: ECRECOVER_ADDRESS,
                bytecode_address: ECRECOVER_ADDRESS,
                internals: alloy_evm::EvmInternals::from_context(ctx),
            })
            .unwrap();

        assert!(result.is_success());
        assert_eq!(Address::from_slice(&result.bytes[12..32]), RECOVERED);
    }

    #[test]
    fn non_xlayer_chain_keeps_ecrecover_unchanged() {
        let mut cfg = CfgEnv::new_with_spec(OpSpecId::JOVIAN);
        cfg.chain_id = 1;
        let env = EvmEnv::new(cfg, BlockEnv { gas_limit: 1_000_000, ..Default::default() });
        let mut evm = OpEvmFactory::<OpTx>::default().create_evm(disabled_policy_db(), env);
        let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
        let precompile = precompiles.get(&ECRECOVER_ADDRESS).unwrap();
        let result = precompile
            .call(PrecompileInput {
                data: &ecrecover_input(),
                gas: 100_000,
                reservoir: 0,
                caller: Address::repeat_byte(0x33),
                value: U256::ZERO,
                is_static: false,
                target_address: ECRECOVER_ADDRESS,
                bytecode_address: ECRECOVER_ADDRESS,
                internals: alloy_evm::EvmInternals::from_context(ctx),
            })
            .unwrap();

        assert!(result.is_success());
        assert_eq!(Address::from_slice(&result.bytes[12..32]), RECOVERED);
    }

    fn policy_ecrecover_output(
        db: InMemoryDB,
        data: &[u8],
        gas: u64,
        reservoir: u64,
        caller: Address,
    ) -> PrecompileOutput {
        let mut evm = OpEvmFactory::<OpTx>::default().create_evm(db, test_env());
        let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
        let precompile = precompiles.get(&ECRECOVER_ADDRESS).unwrap();
        precompile
            .call(PrecompileInput {
                data,
                gas,
                reservoir,
                caller,
                value: U256::ZERO,
                is_static: false,
                target_address: ECRECOVER_ADDRESS,
                bytecode_address: ECRECOVER_ADDRESS,
                internals: alloy_evm::EvmInternals::from_context(ctx),
            })
            .unwrap()
    }

    #[test]
    fn policy_ecrecover_matches_regular_ecrecover_when_not_blocked() {
        let valid_input = ecrecover_input();
        let invalid_input = [0u8; 128];
        let reservoir = 7;
        let caller = Address::repeat_byte(0x44);
        let op_precompiles = OpPrecompiles::new_with_spec(OpSpecId::JOVIAN);
        let regular = op_precompiles.precompiles().get(&ECRECOVER_ADDRESS).unwrap();

        let cases = [
            ("valid signature", &valid_input[..], 100_000),
            ("invalid signature", &invalid_input[..], 100_000),
            ("out of gas", &valid_input[..], 2_999),
        ];

        for (name, data, gas) in cases {
            let expected = regular.execute(data, gas, reservoir).unwrap();
            let actual = policy_ecrecover_output(
                enabled_policy_db_with_disabled(Address::repeat_byte(0x55)),
                data,
                gas,
                reservoir,
                caller,
            );

            assert_eq!(actual, expected, "ecrecover output differs for {name}");
        }
    }
}
