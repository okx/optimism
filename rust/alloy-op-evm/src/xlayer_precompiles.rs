//! XLayer-specific precompile set.

use crate::{
    xlayer_config_precompile::xlayer_config_precompile, xlayer_ml_dsa::ml_dsa_precompile,
    xlayer_slh_dsa::slh_dsa_precompile,
};
use alloc::string::ToString;
use alloy_evm::{
    EvmInternals,
    precompiles::{DynPrecompile, PrecompileInput, PrecompilesMap},
};
use alloy_primitives::{Address, B256, Bytes, U256, address};
use op_revm::{
    OpSpecId,
    precompiles::OpPrecompiles,
    xlayer_config::{
        FEATURE_ECRECOVER_POLICY, FEATURE_ML_DSA, FEATURE_SLH_DSA, XLAYER_CONFIG_ADDRESS,
        XLAYER_DEVNET_CHAIN_ID, XLAYER_MAINNET_CHAIN_ID, XLAYER_TESTNET_CHAIN_ID,
        XLayerConfigSnapshot,
    },
    xlayer_eoa_policy::{ENABLED_SLOT, ecrecover_tx_key, eoa_sign_disabled_key},
};
use revm::precompile::{
    PrecompileError, PrecompileId, PrecompileOutput, PrecompileResult, PrecompileStatus,
    secp256k1::ECRECOVER,
};

/// [`PrecompileId`] of the ML-DSA-65 verification precompile.
pub const ML_DSA_PRECOMPILE_ID: &str = "xlayer-ml-dsa";
/// [`PrecompileId`] of the SLH-DSA-SHA2-128s verification precompile.
pub const SLH_DSA_PRECOMPILE_ID: &str = "xlayer-slh-dsa";

/// Address of the stock `ecrecover` precompile, read from revm rather than duplicated.
///
/// A function, not a `const`: `ECRECOVER` owns a destructor, so it cannot be evaluated in a const
/// context (E0493).
pub(crate) fn ecrecover_address() -> Address {
    *ECRECOVER.address()
}
/// Address of the `XLayer` ML-DSA-65 verification precompile (`"xlayer"` ASCII prefix + `0x0100`).
pub const ML_DSA_PRECOMPILE_ADDRESS: Address =
    address!("0x786c617965720000000000000000000000000100");
/// Address of the `XLayer` SLH-DSA-SHA2-128s verification precompile (`"xlayer"` ASCII prefix +
/// `0x0101`).
pub const SLH_DSA_PRECOMPILE_ADDRESS: Address =
    address!("0x786c617965720000000000000000000000000101");

/// Activation block for the `XLayer` precompile hardfork on testnet.
///
/// TODO: replace the placeholder with the agreed rollout block before release.
pub const XLAYER_TESTNET_PRECOMPILE_ACTIVATION_BLOCK: u64 = u64::MAX;
/// Activation block for the `XLayer` precompile hardfork on mainnet.
///
/// TODO: replace the placeholder with the agreed rollout block before release.
pub const XLAYER_MAINNET_PRECOMPILE_ACTIVATION_BLOCK: u64 = u64::MAX;

/// Returns whether the `XLayer` precompile hardfork is active for `chain_id` at `block_number`.
pub fn xlayer_precompiles_active(chain_id: u64, block_number: U256) -> bool {
    match chain_id {
        XLAYER_DEVNET_CHAIN_ID => true,
        XLAYER_TESTNET_CHAIN_ID => {
            block_number >= U256::from(XLAYER_TESTNET_PRECOMPILE_ACTIVATION_BLOCK)
        }
        XLAYER_MAINNET_CHAIN_ID => {
            block_number >= U256::from(XLAYER_MAINNET_PRECOMPILE_ACTIVATION_BLOCK)
        }
        _ => false,
    }
}

/// `XLayer` precompile set built on top of the OP precompile baseline.
#[derive(Debug)]
pub struct XLayerPrecompiles {
    inner: PrecompilesMap,
}

impl XLayerPrecompiles {
    /// Builds the `XLayer` precompile set for one OP spec.
    pub fn new(spec_id: OpSpecId, config: Option<&XLayerConfigSnapshot>) -> Self {
        let mut inner =
            PrecompilesMap::from_static(OpPrecompiles::new_with_spec(spec_id).precompiles());
        let ecrecover = ecrecover_address();
        // The config getters answer from the snapshot selected for this block. A missing snapshot
        // already aborts every transaction, so the disabled default is never observed then.
        let snapshot = config.cloned().unwrap_or_default();
        inner.apply_precompile(&XLAYER_CONFIG_ADDRESS, |_| {
            Some(DynPrecompile::new_stateful(PrecompileId::custom("xlayer-config"), move |input| {
                xlayer_config_precompile(input, &snapshot)
            }))
        });

        if let Some(config) = config {
            let (ecrecover_enabled, ecrecover_values) =
                config.feature_enabled(FEATURE_ECRECOVER_POLICY);

            if ecrecover_enabled {
                if let Some(policy) = first_value_address(ecrecover_values) {
                    inner.map_precompile(&ecrecover, move |_| {
                        DynPrecompile::new_stateful(PrecompileId::EcRec, move |input| {
                            policy_ecrecover(input, policy)
                        })
                    });
                }
            }

            let (ml_dsa_enabled, _) = config.feature_enabled(FEATURE_ML_DSA);
            if ml_dsa_enabled {
                inner.apply_precompile(&ML_DSA_PRECOMPILE_ADDRESS, |_| {
                    Some(DynPrecompile::new(
                        PrecompileId::custom(ML_DSA_PRECOMPILE_ID),
                        ml_dsa_precompile,
                    ))
                });
            }

            let (slh_dsa_enabled, _) = config.feature_enabled(FEATURE_SLH_DSA);
            if slh_dsa_enabled {
                inner.apply_precompile(&SLH_DSA_PRECOMPILE_ADDRESS, |_| {
                    Some(DynPrecompile::new(
                        PrecompileId::custom(SLH_DSA_PRECOMPILE_ID),
                        slh_dsa_precompile,
                    ))
                });
            }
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

fn policy_ecrecover(mut input: PrecompileInput<'_>, policy: Address) -> PrecompileResult {
    let mut output = PrecompileOutput::from_eth_result(
        revm::precompile::secp256k1::ec_recover_run(input.data, input.gas),
        input.reservoir,
    );
    if !output.status.is_success() || output.bytes.len() < 32 {
        return Ok(output);
    }

    let recovered = Address::from_slice(&output.bytes[12..32]);
    let caller = input.caller;
    if policy_ecrecover_allows(input.internals_mut(), policy, caller, recovered)
        .map_err(|err| PrecompileError::Fatal(err.to_string()))?
    {
        return Ok(output);
    }

    output.status = PrecompileStatus::Revert;
    output.bytes = Bytes::new();
    Ok(output)
}

/// Checks whether an ecrecover result is allowed by the account's signing policy.
///
/// Returns `true` for a recovered account whose EOA signing is not disabled, or when the current
/// transaction has enabled ecrecover for the caller.
pub fn policy_ecrecover_allows(
    internals: &mut EvmInternals<'_>,
    policy: Address,
    caller: Address,
    recovered: Address,
) -> Result<bool, alloy_evm::EvmInternalsError> {
    let enabled = internals.sload(policy, ENABLED_SLOT.into())?.data;
    if enabled == U256::ZERO {
        return Ok(true);
    }

    let disabled = internals.sload(policy, eoa_sign_disabled_key(recovered).into())?.data;
    Ok(disabled == U256::ZERO ||
        internals.tload(policy, ecrecover_tx_key(caller).into()) != U256::ZERO)
}

fn first_value_address(values: &[B256]) -> Option<Address> {
    values.first().map(|value| Address::from_word(*value)).filter(|value| !value.is_zero())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        OpEvmFactory, OpTx,
        xlayer_config_tests::{CONFIG_TEST_BLOCK, seed_effective_config},
    };
    use alloy_evm::{EvmEnv, EvmFactory, precompiles::Precompile};
    use alloy_primitives::hex;
    use op_revm::{
        xlayer_config::{
            FEATURE_CONFIG_ENABLED, FEATURE_ECRECOVER_POLICY, FEATURE_ML_DSA, FEATURE_SLH_DSA,
            FeatureConfig, XLAYER_DEVNET_CHAIN_ID, XLAYER_MAINNET_CHAIN_ID,
            XLAYER_TESTNET_CHAIN_ID, XLayerConfigSnapshot,
        },
        xlayer_eoa_policy::{
            ENABLED_SLOT, XLAYER_DEVNET_EOA_POLICY_CONTRACT, ecrecover_tx_key,
            eoa_sign_disabled_key,
        },
    };
    use revm::{
        context::{BlockEnv, CfgEnv},
        context_interface::{ContextTr, JournalTr},
        database::InMemoryDB,
    };

    const RECOVERED: Address = address!("0x70997970C51812dc3A010C7d01b50e0d17dc79C8");

    fn test_env() -> EvmEnv<OpSpecId, BlockEnv> {
        test_env_for_chain(XLAYER_DEVNET_CHAIN_ID)
    }

    fn test_env_for_chain(chain_id: u64) -> EvmEnv<OpSpecId, BlockEnv> {
        test_env_for_chain_at_block(chain_id, U256::from(CONFIG_TEST_BLOCK))
    }

    fn test_env_for_chain_at_block(
        chain_id: u64,
        block_number: U256,
    ) -> EvmEnv<OpSpecId, BlockEnv> {
        let mut cfg = CfgEnv::new_with_spec(OpSpecId::JOVIAN);
        cfg.chain_id = chain_id;
        EvmEnv::new(
            cfg,
            BlockEnv { number: block_number, gas_limit: 1_000_000, ..Default::default() },
        )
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

    fn config_db(ecrecover_policy_enabled: bool) -> InMemoryDB {
        config_db_with_disabled(ecrecover_policy_enabled, RECOVERED)
    }

    fn config_db_with_disabled(
        ecrecover_policy_enabled: bool,
        disabled_account: Address,
    ) -> InMemoryDB {
        let mut db = enabled_policy_db_with_disabled(disabled_account);
        let mut feature_flags = U256::from(1u8) << FEATURE_CONFIG_ENABLED;
        if ecrecover_policy_enabled {
            feature_flags |= U256::from(1u8) << FEATURE_ECRECOVER_POLICY;
        }
        seed_effective_config(
            &mut db,
            feature_flags,
            vec![FeatureConfig {
                id: FEATURE_ECRECOVER_POLICY,
                config_values: vec![XLAYER_DEVNET_EOA_POLICY_CONTRACT.into_word()],
            }],
        );
        db
    }

    fn ecrecover_input() -> [u8; 128] {
        hex!(
            "0000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000001ba3eb8a3051b84c92c81278bac5dc78fd5e2ac6a81052422e66857cce4f8db5ed1fb707adf6fffd4da49a83cd6b99708ef135fda19abb51a38afc6c8aa7d03216"
        )
    }

    #[test]
    fn xlayer_precompiles_can_add_future_precompile() {
        let future_precompile = address!("0x0000000000000000000000000000000000000100");
        let mut precompiles = XLayerPrecompiles::new(OpSpecId::JOVIAN, None);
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
        let pq_flags = (U256::from(1u8) << FEATURE_ML_DSA) | (U256::from(1u8) << FEATURE_SLH_DSA);
        let config = XLayerConfigSnapshot {
            feature_flags: pq_flags | (U256::from(1u8) << FEATURE_CONFIG_ENABLED),
            ..Default::default()
        };
        let precompiles = XLayerPrecompiles::new(OpSpecId::JOVIAN, Some(&config)).into_inner();
        assert!(precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).is_some());
        assert!(precompiles.get(&SLH_DSA_PRECOMPILE_ADDRESS).is_some());

        // An empty config state installs no PQ precompile.
        let precompiles =
            XLayerPrecompiles::new(OpSpecId::JOVIAN, Some(&XLayerConfigSnapshot::default()))
                .into_inner();
        assert!(precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).is_none());
        assert!(precompiles.get(&SLH_DSA_PRECOMPILE_ADDRESS).is_none());
    }

    #[test]
    fn empty_state_uses_chain_legacy_pq_precompiles() {
        for (chain_id, activation_block) in [
            (XLAYER_DEVNET_CHAIN_ID, 0),
            (XLAYER_TESTNET_CHAIN_ID, XLAYER_TESTNET_PRECOMPILE_ACTIVATION_BLOCK),
        ] {
            let evm = OpEvmFactory::<OpTx>::default().create_evm(
                InMemoryDB::default(),
                test_env_for_chain_at_block(chain_id, U256::from(activation_block)),
            );
            let precompiles = &evm.inner.0.precompiles;
            assert!(precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).is_some());
            assert!(precompiles.get(&SLH_DSA_PRECOMPILE_ADDRESS).is_some());
        }

        let evm = OpEvmFactory::<OpTx>::default().create_evm(
            InMemoryDB::default(),
            test_env_for_chain_at_block(
                XLAYER_MAINNET_CHAIN_ID,
                U256::from(XLAYER_MAINNET_PRECOMPILE_ACTIVATION_BLOCK),
            ),
        );
        let precompiles = &evm.inner.0.precompiles;
        assert!(precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).is_none());
        assert!(precompiles.get(&SLH_DSA_PRECOMPILE_ADDRESS).is_none());
    }

    #[test]
    fn xlayer_precompile_activation_is_chain_and_block_scoped() {
        assert!(xlayer_precompiles_active(XLAYER_DEVNET_CHAIN_ID, U256::ZERO));

        for (chain_id, activation_block) in [
            (XLAYER_TESTNET_CHAIN_ID, XLAYER_TESTNET_PRECOMPILE_ACTIVATION_BLOCK),
            (XLAYER_MAINNET_CHAIN_ID, XLAYER_MAINNET_PRECOMPILE_ACTIVATION_BLOCK),
        ] {
            if activation_block > 0 {
                assert!(!xlayer_precompiles_active(chain_id, U256::from(activation_block - 1)));
            }
            assert!(xlayer_precompiles_active(chain_id, U256::from(activation_block)));
        }
        assert!(!xlayer_precompiles_active(1, U256::MAX));

        if XLAYER_TESTNET_PRECOMPILE_ACTIVATION_BLOCK > 0 {
            let before = XLAYER_TESTNET_PRECOMPILE_ACTIVATION_BLOCK - 1;
            let env = test_env_for_chain_at_block(XLAYER_TESTNET_CHAIN_ID, U256::from(before));
            let evm = OpEvmFactory::<OpTx>::default().create_evm(InMemoryDB::default(), env);
            let precompiles = &evm.inner.0.precompiles;
            assert!(precompiles.get(&XLAYER_CONFIG_ADDRESS).is_none());
            assert!(precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).is_none());
            assert!(precompiles.get(&SLH_DSA_PRECOMPILE_ADDRESS).is_none());

            let env = test_env_for_chain_at_block(XLAYER_TESTNET_CHAIN_ID, U256::from(before));
            let evm = OpEvmFactory::<OpTx>::default().create_evm_with_inspector(
                InMemoryDB::default(),
                env,
                revm::inspector::NoOpInspector {},
            );
            let precompiles = &evm.inner.0.precompiles;
            assert!(precompiles.get(&XLAYER_CONFIG_ADDRESS).is_none());
            assert!(precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).is_none());
            assert!(precompiles.get(&SLH_DSA_PRECOMPILE_ADDRESS).is_none());
        }

        let env = test_env_for_chain_at_block(
            XLAYER_TESTNET_CHAIN_ID,
            U256::from(XLAYER_TESTNET_PRECOMPILE_ACTIVATION_BLOCK),
        );
        let evm = OpEvmFactory::<OpTx>::default().create_evm(InMemoryDB::default(), env);
        assert!(evm.inner.0.precompiles.get(&XLAYER_CONFIG_ADDRESS).is_some());
    }

    #[test]
    fn policy_blocks_disabled_ecrecover() {
        let mut evm = OpEvmFactory::<OpTx>::default().create_evm(config_db(true), test_env());
        let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
        let precompile = precompiles.get(&ecrecover_address()).unwrap();
        let result = precompile
            .call(PrecompileInput {
                data: &ecrecover_input(),
                gas: 100_000,
                reservoir: 0,
                caller: Address::repeat_byte(0x11),
                value: U256::ZERO,
                is_static: false,
                target_address: ecrecover_address(),
                bytecode_address: ecrecover_address(),
                internals: alloy_evm::EvmInternals::from_context(ctx),
            })
            .unwrap();

        assert!(result.is_revert());
        assert!(result.bytes.is_empty());
    }

    #[test]
    fn tx_scope_allows_disabled_ecrecover() {
        let caller = Address::repeat_byte(0x22);
        let mut evm = OpEvmFactory::<OpTx>::default().create_evm(config_db(true), test_env());
        evm.inner.0.ctx.journal_mut().tstore(
            XLAYER_DEVNET_EOA_POLICY_CONTRACT,
            ecrecover_tx_key(caller).into(),
            U256::from(1),
        );
        let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
        let precompile = precompiles.get(&ecrecover_address()).unwrap();
        let result = precompile
            .call(PrecompileInput {
                data: &ecrecover_input(),
                gas: 100_000,
                reservoir: 0,
                caller,
                value: U256::ZERO,
                is_static: false,
                target_address: ecrecover_address(),
                bytecode_address: ecrecover_address(),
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
        let precompile = precompiles.get(&ecrecover_address()).unwrap();
        let result = precompile
            .call(PrecompileInput {
                data: &ecrecover_input(),
                gas: 100_000,
                reservoir: 0,
                caller: Address::repeat_byte(0x33),
                value: U256::ZERO,
                is_static: false,
                target_address: ecrecover_address(),
                bytecode_address: ecrecover_address(),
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
        let precompile = precompiles.get(&ecrecover_address()).unwrap();
        precompile
            .call(PrecompileInput {
                data,
                gas,
                reservoir,
                caller,
                value: U256::ZERO,
                is_static: false,
                target_address: ecrecover_address(),
                bytecode_address: ecrecover_address(),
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
        let regular = op_precompiles.precompiles().get(&ecrecover_address()).unwrap();

        let cases = [
            ("valid signature", &valid_input[..], 100_000),
            ("invalid signature", &invalid_input[..], 100_000),
            ("out of gas", &valid_input[..], 2_999),
        ];

        for (name, data, gas) in cases {
            let expected = regular.execute(data, gas, reservoir).unwrap();
            let actual = policy_ecrecover_output(
                config_db_with_disabled(true, Address::repeat_byte(0x55)),
                data,
                gas,
                reservoir,
                caller,
            );

            assert_eq!(actual, expected, "ecrecover output differs for {name}");
        }
    }

    #[test]
    fn config_precompile_flag_controls_policy_wrapper() {
        let data = ecrecover_input();
        let caller = Address::repeat_byte(0x66);

        let off = policy_ecrecover_output(config_db(false), &data, 100_000, 0, caller);
        assert_eq!(Address::from_slice(&off.bytes[12..32]), RECOVERED);

        let on = policy_ecrecover_output(config_db(true), &data, 100_000, 0, caller);
        assert!(on.is_revert());
        assert!(on.bytes.is_empty());
    }
}
