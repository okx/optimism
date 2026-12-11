//! Stateful `XLayerConfig` precompile.

use alloc::{string::ToString, vec, vec::Vec};
use alloy_evm::precompiles::PrecompileInput;
use alloy_primitives::{Address, B256, Bytes, U256, address, keccak256};
use alloy_sol_types::{SolInterface, SolValue, sol};
use op_revm::xlayer_config::{
    CONTINUATION_BIT, FEATURE_CONFIG_DATA_LABEL, FEATURE_CONFIG_WORD_COUNT_LABEL,
    FEATURE_WORDS_LABEL, MAX_FEATURE_WORDS, OWNER_LABEL, XLAYER_CONFIG_STATE,
    feature_value_count_slot, feature_value_slot, flag_enabled,
};
use revm::precompile::{PrecompileError, PrecompileOutput, PrecompileResult};

/// Initial owner written into state on the first owner mutation.
pub(crate) const INITIAL_OWNER: Address = address!("0xc62fD24848D1cf86917D9c5158cd3fCbB3A56e3b");
const MAX_FEATURE_VALUES: usize = 32;

sol! {
    struct FeatureAddress {
        uint256 bitIndex;
        bytes32[] values;
    }

    interface IXLayerConfig {
        function owner() external view returns (address);
        function transferOwnership(address newOwner) external;

        function setConfig(
            uint256[] calldata featureWords,
            FeatureAddress[] calldata featureAddresses
        ) external;
        function getConfig()
            external
            view
            returns (uint256[] memory featureWords, FeatureAddress[] memory featureAddresses);
        function getFeatureEnabled(uint256 featureBit)
            external
            view
            returns (bool enabled, address featureAddress);
    }
}

#[derive(Debug)]
enum CallError {
    Fatal(alloc::string::String),
    Revert(&'static str),
}

impl From<alloy_evm::EvmInternalsError> for CallError {
    fn from(error: alloy_evm::EvmInternalsError) -> Self {
        Self::Fatal(error.to_string())
    }
}

/// Executes the stateful `XLayerConfig` precompile.
pub(crate) fn xlayer_config_precompile(mut input: PrecompileInput<'_>) -> PrecompileResult {
    match execute(&mut input) {
        Ok(bytes) => Ok(PrecompileOutput::new(0, bytes, input.reservoir)),
        Err(CallError::Revert(reason)) => Ok(PrecompileOutput::revert(
            0,
            Bytes::copy_from_slice(reason.as_bytes()),
            input.reservoir,
        )),
        Err(CallError::Fatal(reason)) => Err(PrecompileError::Fatal(reason)),
    }
}

fn execute(input: &mut PrecompileInput<'_>) -> Result<Bytes, CallError> {
    let call = IXLayerConfig::IXLayerConfigCalls::abi_decode(input.data)
        .map_err(|_| CallError::Revert("invalid calldata"))?;

    match call {
        IXLayerConfig::IXLayerConfigCalls::owner(_) => {
            Ok(effective_owner(input)?.into_word().to_vec().into())
        }
        IXLayerConfig::IXLayerConfigCalls::transferOwnership(call) => {
            reject_static(input)?;
            initialize_and_authorize_owner(input)?;
            if call.newOwner == Address::ZERO {
                return Err(CallError::Revert("new owner is zero"));
            }
            write_address(input, slot(OWNER_LABEL, 0), call.newOwner)?;
            Ok(Bytes::new())
        }
        IXLayerConfig::IXLayerConfigCalls::setConfig(call) => {
            reject_static(input)?;
            initialize_and_authorize_owner(input)?;
            write_config(input, &call.featureWords, &call.featureAddresses)?;
            Ok(Bytes::new())
        }
        IXLayerConfig::IXLayerConfigCalls::getConfig(_) => {
            let feature_words = read_words(input, FEATURE_WORDS_LABEL)?;
            let feature_addresses = read_feature_addresses(input)?;
            Ok((feature_words, feature_addresses).abi_encode().into())
        }
        IXLayerConfig::IXLayerConfigCalls::getFeatureEnabled(call) => {
            let bit = as_usize(call.featureBit)?;
            let feature_words = read_words(input, FEATURE_WORDS_LABEL)?;
            let enabled = flag_enabled(&feature_words, bit);
            let feature_address = if bit < MAX_FEATURE_WORDS * 255 {
                read_feature_address(input, bit)?
            } else {
                Address::ZERO
            };
            Ok((enabled, feature_address).abi_encode().into())
        }
    }
}

const fn reject_static(input: &PrecompileInput<'_>) -> Result<(), CallError> {
    if input.is_static {
        return Err(CallError::Revert("state-changing call in static context"));
    }
    Ok(())
}

fn effective_owner(input: &mut PrecompileInput<'_>) -> Result<Address, CallError> {
    let owner = read_address(input, slot(OWNER_LABEL, 0))?;
    Ok(if owner == Address::ZERO { INITIAL_OWNER } else { owner })
}

fn initialize_and_authorize_owner(input: &mut PrecompileInput<'_>) -> Result<Address, CallError> {
    let owner = read_address(input, slot(OWNER_LABEL, 0))?;
    if owner == Address::ZERO {
        if input.caller != INITIAL_OWNER {
            return Err(CallError::Revert("initial owner required"));
        }
        write_address(input, slot(OWNER_LABEL, 0), INITIAL_OWNER)?;
        return Ok(INITIAL_OWNER);
    }
    if input.caller != owner {
        return Err(CallError::Revert("caller is not owner"));
    }
    Ok(owner)
}

fn write_config(
    input: &mut PrecompileInput<'_>,
    feature_words: &[U256],
    feature_addresses: &[FeatureAddress],
) -> Result<(), CallError> {
    validate_words(feature_words)?;
    write_words(input, FEATURE_WORDS_LABEL, feature_words)?;
    write_feature_addresses(input, feature_addresses)
}

fn validate_words(words: &[U256]) -> Result<(), CallError> {
    if words.is_empty() || words.len() > MAX_FEATURE_WORDS {
        return Err(CallError::Revert("invalid feature word count"));
    }
    for (index, word) in words.iter().enumerate() {
        let has_next = *word & CONTINUATION_BIT != U256::ZERO;
        if has_next != (index + 1 < words.len()) {
            return Err(CallError::Revert("invalid continuation bit"));
        }
    }
    Ok(())
}

fn write_feature_addresses(
    input: &mut PrecompileInput<'_>,
    feature_addresses: &[FeatureAddress],
) -> Result<(), CallError> {
    let mut seen = vec![false; MAX_FEATURE_WORDS * 255];
    for feature in feature_addresses {
        let bit_index = as_usize(feature.bitIndex)?;
        if bit_index >= MAX_FEATURE_WORDS * 255 {
            return Err(CallError::Revert("feature bit index is out of range"));
        }
        if seen[bit_index] {
            return Err(CallError::Revert("duplicate feature bit index"));
        }
        if feature.values.len() > MAX_FEATURE_VALUES {
            return Err(CallError::Revert("too many feature values"));
        }
        seen[bit_index] = true;
    }

    let previous_addresses = read_feature_addresses(input)?;
    for feature in previous_addresses {
        let bit_index = as_usize(feature.bitIndex)?;
        write_u256(input, feature_value_count_slot(bit_index), U256::ZERO)?;
        for index in 0..feature.values.len() {
            write_u256(input, feature_value_slot(bit_index, index), U256::ZERO)?;
        }
    }

    let encoded = feature_addresses.to_vec().abi_encode();
    let words: Vec<U256> = encoded
        .chunks(32)
        .map(|chunk| {
            let mut word = [0u8; 32];
            word[..chunk.len()].copy_from_slice(chunk);
            U256::from_be_bytes(word)
        })
        .collect();
    let previous_word_count =
        as_usize(read_u256(input, slot(FEATURE_CONFIG_WORD_COUNT_LABEL, 0))?)?;
    for index in 0..previous_word_count.max(words.len()) {
        write_u256(
            input,
            slot(FEATURE_CONFIG_DATA_LABEL, index),
            words.get(index).copied().unwrap_or(U256::ZERO),
        )?;
    }
    write_u256(input, slot(FEATURE_CONFIG_WORD_COUNT_LABEL, 0), U256::from(words.len()))?;

    for feature in feature_addresses {
        let bit_index = as_usize(feature.bitIndex)?;
        write_u256(input, feature_value_count_slot(bit_index), U256::from(feature.values.len()))?;
        for (index, value) in feature.values.iter().enumerate() {
            write_u256(input, feature_value_slot(bit_index, index), U256::from_be_bytes(value.0))?;
        }
    }
    Ok(())
}

fn read_feature_addresses(
    input: &mut PrecompileInput<'_>,
) -> Result<Vec<FeatureAddress>, CallError> {
    let word_count = as_usize(read_u256(input, slot(FEATURE_CONFIG_WORD_COUNT_LABEL, 0))?)?;
    if word_count == 0 {
        return Ok(Vec::new());
    }
    let mut encoded = Vec::with_capacity(word_count * 32);
    for index in 0..word_count {
        encoded.extend_from_slice(
            &read_u256(input, slot(FEATURE_CONFIG_DATA_LABEL, index))?.to_be_bytes::<32>(),
        );
    }
    <Vec<FeatureAddress> as SolValue>::abi_decode(&encoded)
        .map_err(|_| CallError::Revert("invalid stored feature addresses"))
}

fn read_words(input: &mut PrecompileInput<'_>, label: &[u8]) -> Result<Vec<U256>, CallError> {
    let mut words = Vec::new();
    for index in 0..MAX_FEATURE_WORDS {
        let word = read_u256(input, slot(label, index))?;
        words.push(word);
        if word & CONTINUATION_BIT == U256::ZERO {
            return Ok(words);
        }
    }
    Err(CallError::Revert("too many feature words"))
}

fn write_words(
    input: &mut PrecompileInput<'_>,
    label: &[u8],
    words: &[U256],
) -> Result<(), CallError> {
    for index in 0..MAX_FEATURE_WORDS {
        write_u256(input, slot(label, index), words.get(index).copied().unwrap_or(U256::ZERO))?;
    }
    Ok(())
}

fn read_feature_address(
    input: &mut PrecompileInput<'_>,
    bit_index: usize,
) -> Result<Address, CallError> {
    let count = read_u256(input, feature_value_count_slot(bit_index))?;
    if count == U256::ZERO {
        return Ok(Address::ZERO);
    }
    Ok(Address::from_word(B256::from(
        read_u256(input, feature_value_slot(bit_index, 0))?.to_be_bytes(),
    )))
}

fn read_u256(input: &mut PrecompileInput<'_>, slot: U256) -> Result<U256, CallError> {
    Ok(input.internals.sload(XLAYER_CONFIG_STATE, slot).map_err(CallError::from)?.data)
}

fn write_u256(input: &mut PrecompileInput<'_>, slot: U256, value: U256) -> Result<(), CallError> {
    // Storage-only accounts are empty under EIP-161 and are removed after the transaction. Give
    // the precompile account a non-zero nonce once so its storage survives state clearing.
    let nonce =
        input.internals.load_account(XLAYER_CONFIG_STATE).map_err(CallError::from)?.data.info.nonce;
    if nonce == 0 {
        input.internals.bump_nonce(XLAYER_CONFIG_STATE).map_err(CallError::from)?;
    }

    input.internals.sstore(XLAYER_CONFIG_STATE, slot, value).map_err(CallError::from)?;
    Ok(())
}

fn read_address(input: &mut PrecompileInput<'_>, slot: U256) -> Result<Address, CallError> {
    Ok(Address::from_word(B256::from(read_u256(input, slot)?.to_be_bytes())))
}

fn write_address(
    input: &mut PrecompileInput<'_>,
    slot: U256,
    value: Address,
) -> Result<(), CallError> {
    write_u256(input, slot, U256::from_be_bytes(value.into_word().0))
}

fn slot(label: &[u8], index: usize) -> U256 {
    U256::from_be_bytes(keccak256(label).0) + U256::from(index)
}

fn as_usize(value: U256) -> Result<usize, CallError> {
    value.try_into().map_err(|_| CallError::Revert("value does not fit in usize"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OpTx;
    use alloy_evm::{
        Evm, EvmEnv, EvmFactory,
        precompiles::{Precompile, PrecompilesMap},
    };
    use alloy_primitives::TxKind;
    use alloy_sol_types::SolCall;
    use op_revm::{OpSpecId, OpTransaction, xlayer_eoa_policy::XLAYER_DEVNET_CHAIN_ID};
    use revm::{
        Database,
        context::{BlockEnv, CfgEnv, TxEnv},
        database::InMemoryDB,
        inspector::NoOpInspector,
    };

    type TestEvm = crate::OpEvm<InMemoryDB, NoOpInspector, PrecompilesMap, OpTx>;

    fn config_evm() -> TestEvm {
        let mut cfg = CfgEnv::new_with_spec(OpSpecId::JOVIAN);
        cfg.chain_id = XLAYER_DEVNET_CHAIN_ID;
        crate::OpEvmFactory::<OpTx>::default().create_evm(
            InMemoryDB::default(),
            EvmEnv::new(cfg, BlockEnv { gas_limit: 5_000_000, ..Default::default() }),
        )
    }

    fn call_config(
        evm: &mut TestEvm,
        caller: Address,
        data: &[u8],
        is_static: bool,
    ) -> PrecompileOutput {
        let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
        let precompile =
            precompiles.get(&XLAYER_CONFIG_STATE).expect("config precompile registered");
        precompile
            .call(PrecompileInput {
                data,
                gas: 5_000_000,
                reservoir: 0,
                caller,
                value: U256::ZERO,
                is_static,
                target_address: XLAYER_CONFIG_STATE,
                bytecode_address: XLAYER_CONFIG_STATE,
                internals: alloy_evm::EvmInternals::from_context(ctx),
            })
            .expect("config precompile must not fail fatally")
    }

    fn set_config(
        evm: &mut TestEvm,
        caller: Address,
        feature_words: Vec<U256>,
        addresses: Vec<FeatureAddress>,
    ) -> PrecompileOutput {
        let data = IXLayerConfig::setConfigCall {
            featureWords: feature_words,
            featureAddresses: addresses,
        }
        .abi_encode();
        call_config(evm, caller, &data, false)
    }

    #[test]
    fn non_initial_owner_cannot_initialize_config() {
        let mut evm = config_evm();
        let output =
            set_config(&mut evm, Address::repeat_byte(0x42), vec![U256::from(1)], Vec::new());
        assert!(output.is_revert());
        assert_eq!(output.bytes.as_ref(), b"initial owner required");
    }

    #[test]
    fn set_config_and_getters_round_trip() {
        let mut evm = config_evm();
        let policy = Address::repeat_byte(0x55);
        let addresses =
            vec![FeatureAddress { bitIndex: U256::from(0), values: vec![policy.into_word()] }];
        assert!(
            set_config(&mut evm, INITIAL_OWNER, vec![U256::from(0b101)], addresses).is_success()
        );

        let get_config = call_config(
            &mut evm,
            Address::ZERO,
            &IXLayerConfig::getConfigCall {}.abi_encode(),
            false,
        );
        assert!(get_config.is_success());
        let (words, addresses) =
            <(Vec<U256>, Vec<FeatureAddress>) as SolValue>::abi_decode(&get_config.bytes).unwrap();
        assert_eq!(words, vec![U256::from(0b101)]);
        assert_eq!(addresses.len(), 1);
        assert_eq!(addresses[0].values, vec![policy.into_word()]);

        let enabled_data =
            IXLayerConfig::getFeatureEnabledCall { featureBit: U256::from(0) }.abi_encode();
        let enabled = call_config(&mut evm, Address::ZERO, &enabled_data, false);
        let (is_enabled, address) =
            <(bool, Address) as SolValue>::abi_decode(&enabled.bytes).unwrap();
        assert!(is_enabled);
        assert_eq!(address, policy);
    }

    #[test]
    fn continuation_words_round_trip() {
        let mut evm = config_evm();
        let data = IXLayerConfig::setConfigCall {
            featureWords: vec![CONTINUATION_BIT, U256::from(1)],
            featureAddresses: Vec::new(),
        }
        .abi_encode();
        assert!(call_config(&mut evm, INITIAL_OWNER, &data, false).is_success());

        let get_config = call_config(
            &mut evm,
            Address::ZERO,
            &IXLayerConfig::getConfigCall {}.abi_encode(),
            false,
        );
        let (words, _) =
            <(Vec<U256>, Vec<FeatureAddress>) as SolValue>::abi_decode(&get_config.bytes).unwrap();
        assert_eq!(words, vec![CONTINUATION_BIT, U256::from(1)]);
    }

    #[test]
    fn transfer_ownership_changes_the_only_authorized_caller() {
        let mut evm = config_evm();
        let new_owner = Address::repeat_byte(0x55);
        let transfer = IXLayerConfig::transferOwnershipCall { newOwner: new_owner }.abi_encode();
        assert!(call_config(&mut evm, INITIAL_OWNER, &transfer, false).is_success());
        assert!(set_config(&mut evm, INITIAL_OWNER, vec![U256::from(1)], Vec::new()).is_revert());
        assert!(set_config(&mut evm, new_owner, vec![U256::from(1)], Vec::new()).is_success());
    }

    #[test]
    fn rejects_duplicate_feature_address_bits() {
        let mut evm = config_evm();
        let output = set_config(
            &mut evm,
            INITIAL_OWNER,
            vec![U256::from(1)],
            vec![
                FeatureAddress {
                    bitIndex: U256::from(0),
                    values: vec![Address::repeat_byte(1).into_word()],
                },
                FeatureAddress {
                    bitIndex: U256::from(0),
                    values: vec![Address::repeat_byte(2).into_word()],
                },
            ],
        );
        assert!(output.is_revert());
        assert_eq!(output.bytes.as_ref(), b"duplicate feature bit index");
    }

    #[test]
    fn static_mutation_reverts() {
        let mut evm = config_evm();
        let data = IXLayerConfig::setConfigCall {
            featureWords: vec![U256::from(1)],
            featureAddresses: Vec::new(),
        }
        .abi_encode();
        let output = call_config(&mut evm, INITIAL_OWNER, &data, true);
        assert!(output.is_revert());
        assert_eq!(output.bytes.as_ref(), b"state-changing call in static context");
    }

    #[test]
    fn invalid_calldata_reverts_without_aborting_the_transaction() {
        let mut evm = config_evm();
        let output = call_config(&mut evm, Address::ZERO, &[0xde, 0xad, 0xbe, 0xef], false);
        assert!(output.is_revert());
        assert_eq!(output.bytes.as_ref(), b"invalid calldata");
    }

    #[test]
    fn state_writes_persist_across_transactions() {
        let mut evm = config_evm();
        let policy = Address::repeat_byte(0x77);
        let data = IXLayerConfig::setConfigCall {
            featureWords: vec![U256::from(1)],
            featureAddresses: vec![FeatureAddress {
                bitIndex: U256::from(0),
                values: vec![policy.into_word()],
            }],
        }
        .abi_encode();
        let tx = OpTx(OpTransaction {
            base: TxEnv {
                caller: INITIAL_OWNER,
                chain_id: Some(XLAYER_DEVNET_CHAIN_ID),
                gas_limit: 1_000_000,
                kind: TxKind::Call(XLAYER_CONFIG_STATE),
                data: data.into(),
                ..Default::default()
            },
            ..Default::default()
        });
        evm.transact_commit(tx).expect("config initialization must execute");

        let (mut db, _) = evm.finish();
        assert_eq!(
            db.storage(XLAYER_CONFIG_STATE, slot(FEATURE_WORDS_LABEL, 0)).unwrap(),
            U256::from(1)
        );
        assert_eq!(
            db.storage(XLAYER_CONFIG_STATE, feature_value_count_slot(0)).unwrap(),
            U256::from(1)
        );
        assert_eq!(
            db.storage(XLAYER_CONFIG_STATE, feature_value_slot(0, 0)).unwrap(),
            U256::from_be_bytes(policy.into_word().0)
        );
    }
}
