//! Stateful `XLayerConfig` precompile.
//!
//! `setConfig` is accepted only from the L1 alias of the chain's `XLayerSystemConfig`, i.e. as a
//! force tx sent through `OptimismPortal2`. `getConfig` and `getFeatureEnabled` answer from the
//! block snapshot selected when the EVM was created, so they never read config storage during a
//! transaction; `getPendingConfig` reads the stored `newConfig`.

use alloc::{string::ToString, vec::Vec};
use alloy_evm::precompiles::PrecompileInput;
use alloy_primitives::{Address, Bytes, U256};
use alloy_sol_types::{SolCall, SolInterface, SolValue, sol};
use op_revm::xlayer_config::{
    self as config, ConfigRecord, RecordSlots, XLAYER_CONFIG_STATE, XLayerConfigReadError,
    XLayerConfigSnapshot, XLayerConfigState, authorized_config_caller, encode_feature_configs,
};
use revm::precompile::{PrecompileError, PrecompileHalt, PrecompileOutput, PrecompileResult};

sol! {
    #[derive(Debug, PartialEq, Eq)]
    struct FeatureConfig {
        uint256 id;
        bytes32[] configValues;
    }

    interface IXLayerConfig {
        function setConfig(
            uint256 featureFlags,
            FeatureConfig[] calldata featureConfigs,
            uint256 l2EffectiveBlock
        ) external;
        function getConfig()
            external
            view
            returns (uint256 featureFlags, FeatureConfig[] memory featureConfigs, uint256 effectiveBlock);
        function getPendingConfig()
            external
            view
            returns (uint256 featureFlags, FeatureConfig[] memory featureConfigs, uint256 effectiveBlock);
        function getFeatureEnabled(uint256 bit)
            external
            view
            returns (bool enabled, bytes32[] memory configValues);
        function authorizedCaller() external view returns (address);
    }
}

const BASE_CALL_GAS: u64 = 100;
const AUTHORIZED_CALLER_GAS: u64 = BASE_CALL_GAS;
const GET_FEATURE_ENABLED_GAS: u64 = 1_000;
const GET_CONFIG_GAS: u64 = 10_000;
const GET_PENDING_CONFIG_GAS: u64 = 50_000;
const SET_CONFIG_GAS: u64 = 500_000;

#[derive(Debug)]
enum CallError {
    Fatal(alloc::string::String),
    OutOfGas,
    Revert(&'static str),
}

impl From<alloy_evm::EvmInternalsError> for CallError {
    fn from(error: alloy_evm::EvmInternalsError) -> Self {
        Self::Fatal(error.to_string())
    }
}

/// Executes the stateful `XLayerConfig` precompile against the block's config snapshot.
pub fn xlayer_config_precompile(
    mut input: PrecompileInput<'_>,
    snapshot: &XLayerConfigSnapshot,
) -> PrecompileResult {
    let mut gas_used = 0;
    match execute(&mut input, snapshot, &mut gas_used) {
        Ok(bytes) => Ok(PrecompileOutput::new(gas_used, bytes, input.reservoir)),
        Err(CallError::OutOfGas) => {
            Ok(PrecompileOutput::halt(PrecompileHalt::OutOfGas, input.reservoir))
        }
        Err(CallError::Revert(reason)) => Ok(PrecompileOutput::revert(
            gas_used,
            Bytes::copy_from_slice(reason.as_bytes()),
            input.reservoir,
        )),
        Err(CallError::Fatal(reason)) => Err(PrecompileError::Fatal(reason)),
    }
}

fn execute(
    input: &mut PrecompileInput<'_>,
    snapshot: &XLayerConfigSnapshot,
    gas_used: &mut u64,
) -> Result<Bytes, CallError> {
    charge_fixed_gas(input.gas, BASE_CALL_GAS, gas_used)?;
    if input.target_address != XLAYER_CONFIG_STATE || input.bytecode_address != XLAYER_CONFIG_STATE
    {
        return Err(CallError::Revert("delegatecall/callcode not allowed"));
    }

    let selector = input
        .data
        .get(..4)
        .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
        .ok_or(CallError::Revert("invalid calldata"))?;
    let required_gas = match selector {
        IXLayerConfig::setConfigCall::SELECTOR => SET_CONFIG_GAS,
        IXLayerConfig::getConfigCall::SELECTOR => GET_CONFIG_GAS,
        IXLayerConfig::getPendingConfigCall::SELECTOR => GET_PENDING_CONFIG_GAS,
        IXLayerConfig::getFeatureEnabledCall::SELECTOR => GET_FEATURE_ENABLED_GAS,
        IXLayerConfig::authorizedCallerCall::SELECTOR => AUTHORIZED_CALLER_GAS,
        _ => return Err(CallError::Revert("invalid calldata")),
    };
    charge_fixed_gas(input.gas, required_gas, gas_used)?;

    let call = IXLayerConfig::IXLayerConfigCalls::abi_decode(input.data)
        .map_err(|_| CallError::Revert("invalid calldata"))?;

    match call {
        IXLayerConfig::IXLayerConfigCalls::setConfig(call) => {
            if input.is_static {
                return Err(CallError::Revert("state-changing call in static context"));
            }
            authorize(input)?;
            set_config(input, call)?;
            Ok(Bytes::new())
        }
        IXLayerConfig::IXLayerConfigCalls::getConfig(_) => Ok(encode_record(
            snapshot.feature_flags,
            &snapshot.feature_configs,
            snapshot.effective_block,
        )),
        IXLayerConfig::IXLayerConfigCalls::getPendingConfig(_) => {
            let block = input.internals.block_number();
            let state = read_state(input)?;
            // An absent pending record encodes as zero flags, no configs and effective block 0.
            let pending = state.pending_record(block).cloned().unwrap_or_default();
            Ok(encode_record(
                pending.feature_flags,
                &pending.feature_configs,
                pending.effective_block,
            ))
        }
        IXLayerConfig::IXLayerConfigCalls::getFeatureEnabled(call) => {
            let (enabled, values) = usize::try_from(call.bit)
                .map_or((false, &[][..]), |bit| snapshot.feature_enabled(bit));
            Ok((enabled, values.to_vec()).abi_encode_sequence().into())
        }
        IXLayerConfig::IXLayerConfigCalls::authorizedCaller(_) => {
            Ok(authorized_config_caller(input.internals.chain_id()).into_word().to_vec().into())
        }
    }
}

fn authorize(input: &PrecompileInput<'_>) -> Result<(), CallError> {
    let authorized = authorized_config_caller(input.internals.chain_id());
    if authorized == Address::ZERO {
        return Err(CallError::Revert("system config not configured"));
    }
    if input.caller != authorized {
        return Err(CallError::Revert("caller is not XLayerSystemConfig alias"));
    }
    Ok(())
}

/// Validates the whole update before writing, so a rejected call leaves state untouched.
fn set_config(
    input: &mut PrecompileInput<'_>,
    call: IXLayerConfig::setConfigCall,
) -> Result<(), CallError> {
    let mut feature_configs = Vec::with_capacity(call.featureConfigs.len());
    for feature in call.featureConfigs {
        let id = usize::try_from(feature.id)
            .map_err(|_| CallError::Revert(config::SetConfigError::FeatureIdOutOfRange.reason()))?;
        feature_configs.push(config::FeatureConfig { id, config_values: feature.configValues });
    }
    let incoming = ConfigRecord {
        feature_flags: call.featureFlags,
        feature_configs,
        effective_block: call.l2EffectiveBlock,
    };

    let block = input.internals.block_number();
    let chain_id = input.internals.chain_id();
    let state = read_state(input)?;
    let next = state
        .apply_update(chain_id, block, incoming)
        .map_err(|error| CallError::Revert(error.reason()))?;

    if next.old_config != state.old_config {
        write_record(input, RecordSlots::old_config(), &next.old_config)?;
    }
    write_record(input, RecordSlots::new_config(), &next.new_config)
}

fn encode_record(
    feature_flags: U256,
    feature_configs: &[config::FeatureConfig],
    effective_block: U256,
) -> Bytes {
    let feature_configs: Vec<FeatureConfig> = feature_configs
        .iter()
        .map(|feature| FeatureConfig {
            id: U256::from(feature.id),
            configValues: feature.config_values.clone(),
        })
        .collect();
    (feature_flags, feature_configs, effective_block).abi_encode_sequence().into()
}

fn read_state(input: &mut PrecompileInput<'_>) -> Result<XLayerConfigState, CallError> {
    config::read_config_state_with(|slot| read_u256(input, slot)).map_err(|error| match error {
        XLayerConfigReadError::Database(error) => error,
        XLayerConfigReadError::InvalidFeatureData => CallError::Revert("invalid stored config"),
    })
}

const fn charge_fixed_gas(
    gas_limit: u64,
    required: u64,
    gas_used: &mut u64,
) -> Result<(), CallError> {
    if gas_limit < required {
        return Err(CallError::OutOfGas);
    }
    *gas_used = required;
    Ok(())
}

fn write_record(
    input: &mut PrecompileInput<'_>,
    slots: RecordSlots,
    record: &ConfigRecord,
) -> Result<(), CallError> {
    let words = encode_feature_configs(&record.feature_configs);
    let previous_word_count: usize = read_u256(input, slots.config_word_count)?
        .try_into()
        .map_err(|_| CallError::Revert("invalid stored config"))?;
    for index in 0..previous_word_count.max(words.len()) {
        write_u256(
            input,
            slots.config_data + U256::from(index),
            words.get(index).copied().unwrap_or(U256::ZERO),
        )?;
    }
    write_u256(input, slots.config_word_count, U256::from(words.len()))?;
    write_u256(input, slots.feature_flags, record.feature_flags)?;
    write_u256(input, slots.effective_block, record.effective_block)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        OpTx,
        xlayer_precompiles::{
            XLAYER_MAINNET_PRECOMPILE_ACTIVATION_BLOCK, XLAYER_TESTNET_PRECOMPILE_ACTIVATION_BLOCK,
        },
    };
    use alloy_evm::{
        Evm, EvmEnv, EvmFactory,
        precompiles::{Precompile, PrecompilesMap},
    };
    use alloy_primitives::{B256, TxKind};
    use alloy_sol_types::SolCall;
    use op_revm::{
        OpSpecId, OpTransaction,
        xlayer_config::{
            FEATURE_CONFIG_ENABLED, FEATURE_EOA_SIGN_POLICY, FEATURE_ML_DSA,
            XLAYER_DEVNET_CHAIN_ID, XLAYER_MAINNET_CHAIN_ID, XLAYER_MAINNET_SYSTEM_CONFIG,
            XLAYER_TESTNET_BASELINE_FLAGS, XLAYER_TESTNET_CHAIN_ID, XLAYER_TESTNET_SYSTEM_CONFIG,
            legacy_feature_flags, read_config_state,
        },
    };
    use revm::{
        context::{BlockEnv, CfgEnv, TxEnv},
        database::InMemoryDB,
        inspector::NoOpInspector,
    };

    type TestEvm = crate::OpEvm<InMemoryDB, NoOpInspector, PrecompilesMap, OpTx>;

    fn system_config_alias() -> Address {
        authorized_config_caller(XLAYER_DEVNET_CHAIN_ID)
    }

    fn flags(bits: &[usize]) -> U256 {
        bits.iter().fold(U256::ZERO, |acc, bit| acc | (U256::from(1) << *bit))
    }

    fn config_evm_at(db: InMemoryDB, chain_id: u64, block: u64) -> TestEvm {
        config_evm_at_block(db, chain_id, U256::from(block))
    }

    fn config_evm_at_block(db: InMemoryDB, chain_id: u64, block: U256) -> TestEvm {
        let mut cfg = CfgEnv::new_with_spec(OpSpecId::JOVIAN);
        cfg.chain_id = chain_id;
        crate::OpEvmFactory::<OpTx>::default().create_evm(
            db,
            EvmEnv::new(
                cfg,
                BlockEnv { number: block, gas_limit: 5_000_000, ..Default::default() },
            ),
        )
    }

    fn call_config_at(
        evm: &mut TestEvm,
        caller: Address,
        data: &[u8],
        is_static: bool,
        target_address: Address,
        bytecode_address: Address,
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
                target_address,
                bytecode_address,
                internals: alloy_evm::EvmInternals::from_context(ctx),
            })
            .expect("config precompile must not fail fatally")
    }

    fn call_config(
        evm: &mut TestEvm,
        caller: Address,
        data: &[u8],
        is_static: bool,
    ) -> PrecompileOutput {
        call_config_at(evm, caller, data, is_static, XLAYER_CONFIG_STATE, XLAYER_CONFIG_STATE)
    }

    fn set_config(
        evm: &mut TestEvm,
        caller: Address,
        feature_flags: U256,
        feature_configs: Vec<FeatureConfig>,
        l2_effective_block: u64,
    ) -> PrecompileOutput {
        set_config_at(evm, caller, feature_flags, feature_configs, U256::from(l2_effective_block))
    }

    fn set_config_at(
        evm: &mut TestEvm,
        caller: Address,
        feature_flags: U256,
        feature_configs: Vec<FeatureConfig>,
        l2_effective_block: U256,
    ) -> PrecompileOutput {
        let data = IXLayerConfig::setConfigCall {
            featureFlags: feature_flags,
            featureConfigs: feature_configs,
            l2EffectiveBlock: l2_effective_block,
        }
        .abi_encode();
        call_config(evm, caller, &data, false)
    }

    fn decode_record(output: &PrecompileOutput) -> (U256, Vec<FeatureConfig>, U256) {
        assert!(output.is_success(), "call reverted: {:?}", output.bytes);
        <(U256, Vec<FeatureConfig>, U256) as SolValue>::abi_decode_sequence(&output.bytes).unwrap()
    }

    fn get(evm: &mut TestEvm, data: &[u8]) -> (U256, Vec<FeatureConfig>, U256) {
        decode_record(&call_config(evm, Address::ZERO, data, true))
    }

    fn get_config(evm: &mut TestEvm) -> (U256, Vec<FeatureConfig>, U256) {
        get(evm, &IXLayerConfig::getConfigCall {}.abi_encode())
    }

    fn get_pending_config(evm: &mut TestEvm) -> (U256, Vec<FeatureConfig>, U256) {
        get(evm, &IXLayerConfig::getPendingConfigCall {}.abi_encode())
    }

    /// Commits a `setConfig` force tx from the aliased system config in `block` and returns the
    /// resulting database.
    fn commit_set_config(
        db: InMemoryDB,
        block: u64,
        feature_flags: U256,
        feature_configs: Vec<FeatureConfig>,
        l2_effective_block: u64,
    ) -> InMemoryDB {
        let mut db = db;
        let nonce = revm::Database::basic(&mut db, system_config_alias())
            .unwrap()
            .map_or(0, |account| account.nonce);
        let mut evm = config_evm_at(db, XLAYER_DEVNET_CHAIN_ID, block);
        let data = IXLayerConfig::setConfigCall {
            featureFlags: feature_flags,
            featureConfigs: feature_configs,
            l2EffectiveBlock: U256::from(l2_effective_block),
        }
        .abi_encode();
        let tx = OpTx(OpTransaction {
            base: TxEnv {
                caller: system_config_alias(),
                nonce,
                chain_id: Some(XLAYER_DEVNET_CHAIN_ID),
                gas_limit: 2_000_000,
                kind: TxKind::Call(XLAYER_CONFIG_STATE),
                data: data.into(),
                ..Default::default()
            },
            ..Default::default()
        });
        let result = evm.transact_commit(tx).expect("config update must execute");
        assert!(result.is_success(), "config update reverted: {result:?}");
        evm.finish().0
    }

    #[test]
    fn empty_state_returns_chain_defaults() {
        let mut evm = config_evm_at(InMemoryDB::default(), XLAYER_DEVNET_CHAIN_ID, 100);
        assert_eq!(
            get_config(&mut evm),
            (legacy_feature_flags(XLAYER_DEVNET_CHAIN_ID), Vec::new(), U256::ZERO)
        );
        assert_eq!(get_pending_config(&mut evm), (U256::ZERO, Vec::new(), U256::ZERO));
        let enabled = call_config(
            &mut evm,
            Address::ZERO,
            &IXLayerConfig::getFeatureEnabledCall { bit: U256::from(FEATURE_CONFIG_ENABLED) }
                .abi_encode(),
            true,
        );
        assert_eq!(
            <(bool, Vec<B256>) as SolValue>::abi_decode_sequence(&enabled.bytes).unwrap(),
            (false, Vec::new())
        );
    }

    #[test]
    fn only_the_aliased_system_config_can_set_config() {
        let mut evm = config_evm_at(InMemoryDB::default(), XLAYER_DEVNET_CHAIN_ID, 100);
        // The unaliased L1 address is not trusted on L2.
        for caller in [op_revm::xlayer_config::XLAYER_DEVNET_SYSTEM_CONFIG, Address::repeat_byte(1)]
        {
            let output = set_config(&mut evm, caller, U256::from(1), Vec::new(), 110);
            assert!(output.is_revert());
            assert_eq!(output.bytes.as_ref(), b"caller is not XLayerSystemConfig alias");
        }
        assert!(
            set_config(&mut evm, system_config_alias(), U256::from(1), Vec::new(), 110)
                .is_success()
        );

        let authorized = call_config(
            &mut evm,
            Address::ZERO,
            &IXLayerConfig::authorizedCallerCall {}.abi_encode(),
            true,
        );
        assert_eq!(Address::abi_decode(&authorized.bytes).unwrap(), system_config_alias());
    }

    #[test]
    fn unconfigured_networks_do_not_install_config_precompile() {
        for chain_id in [1, 10] {
            let evm = config_evm_at(InMemoryDB::default(), chain_id, 100);
            assert!(evm.inner.0.precompiles.get(&XLAYER_CONFIG_STATE).is_none());
        }
    }

    #[test]
    fn configured_testnet_and_mainnet_accept_their_l1_alias() {
        for (chain_id, l1_system_config, activation_block) in [
            (
                XLAYER_TESTNET_CHAIN_ID,
                XLAYER_TESTNET_SYSTEM_CONFIG,
                XLAYER_TESTNET_PRECOMPILE_ACTIVATION_BLOCK,
            ),
            (
                XLAYER_MAINNET_CHAIN_ID,
                XLAYER_MAINNET_SYSTEM_CONFIG,
                XLAYER_MAINNET_PRECOMPILE_ACTIVATION_BLOCK,
            ),
        ] {
            let block = U256::from(activation_block);
            let mut evm = config_evm_at_block(InMemoryDB::default(), chain_id, block);
            let output = set_config_at(
                &mut evm,
                config::apply_l1_to_l2_alias(l1_system_config),
                U256::from(1),
                Vec::new(),
                block + U256::from(1),
            );
            assert!(output.is_success(), "configured L1 alias must be accepted");
        }
    }

    #[test]
    fn invalid_updates_revert_without_writing_state() {
        let mut evm = config_evm_at(InMemoryDB::default(), XLAYER_DEVNET_CHAIN_ID, 100);
        let duplicate = vec![
            FeatureConfig { id: U256::from(5), configValues: Vec::new() },
            FeatureConfig { id: U256::from(5), configValues: Vec::new() },
        ];
        for (configs, effective_block, reason) in [
            (Vec::new(), 0, &b"effective block is zero"[..]),
            (Vec::new(), 100, b"effective block must be after current block"),
            (Vec::new(), 99, b"effective block must be after current block"),
            (
                vec![FeatureConfig {
                    id: U256::from(config::MAX_FEATURE_ID + 1),
                    configValues: Vec::new(),
                }],
                110,
                b"feature id is out of range",
            ),
            (
                vec![FeatureConfig { id: U256::MAX, configValues: Vec::new() }],
                110,
                b"feature id is out of range",
            ),
            (duplicate, 110, b"duplicate feature id"),
        ] {
            let output = set_config(
                &mut evm,
                system_config_alias(),
                U256::from(1),
                configs,
                effective_block,
            );
            assert!(output.is_revert());
            assert_eq!(output.bytes.as_ref(), reason);
        }
        let unsupported_flags = U256::from(1) << (config::MAX_FEATURE_ID + 1);
        let unsupported =
            set_config(&mut evm, system_config_alias(), unsupported_flags, Vec::new(), 110);
        assert!(unsupported.is_revert());
        assert_eq!(unsupported.bytes.as_ref(), b"feature id is out of range");
        let (mut db, _) = evm.finish();
        assert_eq!(read_config_state(&mut db).unwrap(), XLayerConfigState::default());
    }

    #[test]
    fn supports_all_current_feature_ids() {
        let feature_flags = (U256::from(1) << (config::MAX_FEATURE_ID + 1)) - U256::from(1);
        let configs = (0..=config::MAX_FEATURE_ID)
            .map(|id| FeatureConfig {
                id: U256::from(id),
                configValues: vec![B256::repeat_byte(id as u8)],
            })
            .collect::<Vec<_>>();
        assert_eq!(configs.len(), config::MAX_FEATURE_ID + 1);

        let db = commit_set_config(InMemoryDB::default(), 100, feature_flags, configs.clone(), 110);
        let mut evm = config_evm_at(db, XLAYER_DEVNET_CHAIN_ID, 110);
        assert_eq!(get_config(&mut evm), (feature_flags, configs, U256::from(110)));
    }

    #[test]
    fn static_and_delegated_mutations_revert() {
        let mut evm = config_evm_at(InMemoryDB::default(), XLAYER_DEVNET_CHAIN_ID, 100);
        let data = IXLayerConfig::setConfigCall {
            featureFlags: U256::from(1),
            featureConfigs: Vec::new(),
            l2EffectiveBlock: U256::from(110),
        }
        .abi_encode();
        let output = call_config(&mut evm, system_config_alias(), &data, true);
        assert_eq!(output.bytes.as_ref(), b"state-changing call in static context");

        let delegated = Address::repeat_byte(0xaa);
        for (target, bytecode) in
            [(delegated, XLAYER_CONFIG_STATE), (XLAYER_CONFIG_STATE, delegated)]
        {
            let output =
                call_config_at(&mut evm, system_config_alias(), &data, false, target, bytecode);
            assert!(output.is_revert());
            assert_eq!(output.bytes.as_ref(), b"delegatecall/callcode not allowed");
        }
    }

    #[test]
    fn invalid_calldata_reverts_without_aborting_the_transaction() {
        let mut evm = config_evm_at(InMemoryDB::default(), XLAYER_DEVNET_CHAIN_ID, 100);
        let output = call_config(&mut evm, Address::ZERO, &[0xde, 0xad, 0xbe, 0xef], false);
        assert!(output.is_revert());
        assert_eq!(output.bytes.as_ref(), b"invalid calldata");
        assert_eq!(output.gas_used, BASE_CALL_GAS);

        let recognized = IXLayerConfig::setConfigCall::SELECTOR;
        let output = call_config(&mut evm, system_config_alias(), &recognized, false);
        assert!(output.is_revert());
        assert_eq!(output.bytes.as_ref(), b"invalid calldata");
        assert_eq!(output.gas_used, SET_CONFIG_GAS);
    }

    #[test]
    fn timeline_follows_effective_blocks() {
        let policy = Address::repeat_byte(0x55).into_word();
        let c1_flags = flags(&[FEATURE_CONFIG_ENABLED, FEATURE_EOA_SIGN_POLICY]);
        let c1_configs = vec![FeatureConfig {
            id: U256::from(FEATURE_EOA_SIGN_POLICY),
            configValues: vec![policy],
        }];
        let db = commit_set_config(InMemoryDB::default(), 100, c1_flags, c1_configs.clone(), 110);

        // The block that carries the first update uses chain defaults; getPendingConfig sees C1.
        let mut evm = config_evm_at(db.clone(), XLAYER_DEVNET_CHAIN_ID, 100);
        assert_eq!(
            get_config(&mut evm),
            (legacy_feature_flags(XLAYER_DEVNET_CHAIN_ID), Vec::new(), U256::ZERO)
        );
        assert_eq!(get_pending_config(&mut evm), (c1_flags, c1_configs.clone(), U256::from(110)));

        for block in [101, 109] {
            let mut evm = config_evm_at(db.clone(), XLAYER_DEVNET_CHAIN_ID, block);
            assert_eq!(
                get_config(&mut evm),
                (XLAYER_TESTNET_BASELINE_FLAGS, Vec::new(), U256::from(101))
            );
        }

        let mut evm = config_evm_at(db.clone(), XLAYER_DEVNET_CHAIN_ID, 110);
        assert_eq!(get_config(&mut evm), (c1_flags, c1_configs.clone(), U256::from(110)));
        assert_eq!(get_pending_config(&mut evm), (U256::ZERO, Vec::new(), U256::ZERO));
        let enabled = call_config(
            &mut evm,
            Address::ZERO,
            &IXLayerConfig::getFeatureEnabledCall { bit: U256::from(FEATURE_EOA_SIGN_POLICY) }
                .abi_encode(),
            true,
        );
        assert_eq!(
            <(bool, Vec<B256>) as SolValue>::abi_decode_sequence(&enabled.bytes).unwrap(),
            (true, vec![policy])
        );

        // C1 is effective at 115, so the next update promotes it to oldConfig.
        let c2_flags = flags(&[FEATURE_CONFIG_ENABLED, FEATURE_ML_DSA]);
        let db = commit_set_config(db, 115, c2_flags, Vec::new(), 120);
        let mut db_for_state = db.clone();
        let state = read_config_state(&mut db_for_state).unwrap();
        assert_eq!(state.old_config.effective_block, U256::from(110));
        assert_eq!(state.new_config.effective_block, U256::from(120));

        for block in [115, 119] {
            let mut evm = config_evm_at(db.clone(), XLAYER_DEVNET_CHAIN_ID, block);
            assert_eq!(get_config(&mut evm), (c1_flags, c1_configs.clone(), U256::from(110)));
        }
        let mut evm = config_evm_at(db, XLAYER_DEVNET_CHAIN_ID, 120);
        assert_eq!(get_config(&mut evm), (c2_flags, Vec::new(), U256::from(120)));
    }

    #[test]
    fn interface_calls_charge_fixed_gas() {
        let mut evm = config_evm_at(InMemoryDB::default(), XLAYER_DEVNET_CHAIN_ID, 100);
        let authorized = call_config(
            &mut evm,
            Address::ZERO,
            &IXLayerConfig::authorizedCallerCall {}.abi_encode(),
            true,
        );
        assert_eq!(authorized.gas_used, AUTHORIZED_CALLER_GAS);

        let config = call_config(
            &mut evm,
            Address::ZERO,
            &IXLayerConfig::getConfigCall {}.abi_encode(),
            true,
        );
        assert_eq!(config.gas_used, GET_CONFIG_GAS);

        let feature = call_config(
            &mut evm,
            Address::ZERO,
            &IXLayerConfig::getFeatureEnabledCall { bit: U256::from(3) }.abi_encode(),
            true,
        );
        assert_eq!(feature.gas_used, GET_FEATURE_ENABLED_GAS);

        let pending = call_config(
            &mut evm,
            Address::ZERO,
            &IXLayerConfig::getPendingConfigCall {}.abi_encode(),
            true,
        );
        assert_eq!(pending.gas_used, GET_PENDING_CONFIG_GAS);

        let unauthorized =
            set_config(&mut evm, Address::repeat_byte(1), U256::from(1), Vec::new(), 110);
        assert!(unauthorized.is_revert());
        assert_eq!(unauthorized.gas_used, SET_CONFIG_GAS);
    }

    #[test]
    fn fixed_interface_gas_honors_gas_limit() {
        let mut evm = config_evm_at(InMemoryDB::default(), XLAYER_DEVNET_CHAIN_ID, 100);
        let data = IXLayerConfig::getPendingConfigCall {}.abi_encode();

        let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
        let result = precompiles.get(&XLAYER_CONFIG_STATE).unwrap().call(PrecompileInput {
            data: &data,
            gas: GET_PENDING_CONFIG_GAS - 1,
            reservoir: 0,
            caller: Address::ZERO,
            value: U256::ZERO,
            is_static: true,
            target_address: XLAYER_CONFIG_STATE,
            bytecode_address: XLAYER_CONFIG_STATE,
            internals: alloy_evm::EvmInternals::from_context(ctx),
        });
        assert_eq!(result.unwrap().halt_reason(), Some(&PrecompileHalt::OutOfGas));
    }

    #[test]
    fn pending_update_overwrites_new_config() {
        let db = commit_set_config(InMemoryDB::default(), 100, U256::from(1), Vec::new(), 110);
        let mut db = commit_set_config(db, 105, U256::from(0b11), Vec::new(), 108);
        let state = read_config_state(&mut db).unwrap();
        assert_eq!(state.old_config.feature_flags, XLAYER_TESTNET_BASELINE_FLAGS);
        assert_eq!(state.old_config.effective_block, U256::from(101));
        assert_eq!(state.new_config.feature_flags, U256::from(0b11));
        assert_eq!(state.new_config.effective_block, U256::from(108));
    }

    #[test]
    fn shorter_update_clears_stale_config_words() {
        let values = vec![B256::repeat_byte(1); 4];
        let db = commit_set_config(
            InMemoryDB::default(),
            100,
            U256::from(1),
            vec![FeatureConfig { id: U256::from(5), configValues: values }],
            110,
        );
        let mut db = commit_set_config(db, 105, U256::from(1), Vec::new(), 108);
        let slots = RecordSlots::new_config();
        assert_eq!(
            revm::Database::storage(&mut db, XLAYER_CONFIG_STATE, slots.config_word_count).unwrap(),
            U256::ZERO
        );
        for index in 0..12 {
            assert_eq!(
                revm::Database::storage(
                    &mut db,
                    XLAYER_CONFIG_STATE,
                    slots.config_data + U256::from(index)
                )
                .unwrap(),
                U256::ZERO
            );
        }
    }

    #[test]
    fn same_block_evms_share_one_snapshot() {
        // Flashblocks create several EVMs for one block on top of partially executed state. An
        // update inside the block must not change the config any of them observe.
        let db = commit_set_config(InMemoryDB::default(), 100, U256::from(1), Vec::new(), 110);
        let db = commit_set_config(db, 105, U256::from(0b11), Vec::new(), 108);
        let before = config_evm_at(db.clone(), XLAYER_DEVNET_CHAIN_ID, 106)
            .ctx()
            .chain
            .xlayer_config
            .clone();
        let db = commit_set_config(db, 106, U256::from(0b111), Vec::new(), 107);
        let after =
            config_evm_at(db, XLAYER_DEVNET_CHAIN_ID, 106).ctx().chain.xlayer_config.clone();
        assert_eq!(before, after);
        assert_eq!(before.unwrap().feature_flags, XLAYER_TESTNET_BASELINE_FLAGS);
    }
}
