//! `XLayerConfig` block-config integration tests.

use super::*;
use alloy_primitives::{B256, U256};
use op_revm::xlayer_config::{
    ConfigRecord, FEATURE_CONFIG_ENABLED, FEATURE_ECRECOVER_POLICY,
    FEATURE_EIP7702_AUTHORITY_GUARD, FEATURE_EOA_SIGN_POLICY, FEATURE_FORCE_TX_BLACKLIST,
    FEATURE_GASLESS, FEATURE_ML_DSA, FEATURE_SLH_DSA, FeatureConfig, RecordSlots,
    XLAYER_CONFIG_STATE, XLAYER_MAINNET_BASELINE_FLAGS, XLAYER_TESTNET_BASELINE_FLAGS,
    XLayerConfigSnapshot, legacy_feature_flags, record_storage,
};
use revm::{
    Database,
    database::{DBErrorMarker, InMemoryDB},
    state::{AccountInfo, Bytecode},
};

/// Block number at which [`seed_effective_config`] records are effective.
pub(crate) const CONFIG_TEST_BLOCK: u64 = 1;

/// Seeds `newConfig` with `feature_flags` and `feature_configs`, effective from
/// [`CONFIG_TEST_BLOCK`]. `feature_flags` is stored as given, including the global bit.
pub(crate) fn seed_effective_config(
    db: &mut InMemoryDB,
    feature_flags: U256,
    feature_configs: Vec<FeatureConfig>,
) {
    let record = ConfigRecord {
        feature_flags,
        feature_configs,
        effective_block: U256::from(CONFIG_TEST_BLOCK),
    };
    seed_record(db, RecordSlots::new_config(), &record);
}

fn seed_record(db: &mut InMemoryDB, slots: RecordSlots, record: &ConfigRecord) {
    for (slot, value) in record_storage(slots, record) {
        db.insert_account_storage(XLAYER_CONFIG_STATE, slot, value).unwrap();
    }
}

fn flags(bits: &[usize]) -> U256 {
    bits.iter().fold(U256::ZERO, |acc, bit| acc | (U256::from(1) << *bit))
}

fn policy_configs(policy: Address) -> Vec<FeatureConfig> {
    [FEATURE_EOA_SIGN_POLICY, FEATURE_EIP7702_AUTHORITY_GUARD, FEATURE_ECRECOVER_POLICY]
        .into_iter()
        .map(|id| FeatureConfig { id, config_values: vec![policy.into_word()] })
        .collect()
}

#[test]
fn empty_state_uses_chain_legacy_defaults() {
    for (chain_id, expect_pq) in [
        (XLAYER_DEVNET_CHAIN_ID, true),
        (XLAYER_TESTNET_CHAIN_ID, true),
        (XLAYER_MAINNET_CHAIN_ID, false),
    ] {
        let chain = load_xlayer_evm_config(&mut InMemoryDB::default(), chain_id, U256::from(100));
        let config = chain.xlayer_config.expect("XLayer chain has a config snapshot");
        assert_eq!(config.feature_flags, legacy_feature_flags(chain_id));
        assert!(!config.feature_enabled(FEATURE_CONFIG_ENABLED).0);
        assert!(config.feature_enabled(FEATURE_GASLESS).0);
        assert!(config.feature_enabled(FEATURE_FORCE_TX_BLACKLIST).0);
        assert_eq!(config.feature_enabled(FEATURE_ML_DSA).0, expect_pq);
        assert_eq!(config.feature_enabled(FEATURE_SLH_DSA).0, expect_pq);
        assert!(!config.feature_enabled(FEATURE_EOA_SIGN_POLICY).0);
        assert!(!config.feature_enabled(FEATURE_EIP7702_AUTHORITY_GUARD).0);
        assert!(!config.feature_enabled(FEATURE_ECRECOVER_POLICY).0);
    }
}

#[test]
fn stored_config_is_selected_by_block_number() {
    let mut db = InMemoryDB::default();
    let policy = Address::repeat_byte(0x42);
    seed_record(
        &mut db,
        RecordSlots::old_config(),
        &ConfigRecord {
            feature_flags: XLAYER_TESTNET_BASELINE_FLAGS,
            feature_configs: Vec::new(),
            effective_block: U256::from(101),
        },
    );
    seed_record(
        &mut db,
        RecordSlots::new_config(),
        &ConfigRecord {
            feature_flags: flags(&[FEATURE_CONFIG_ENABLED, FEATURE_ECRECOVER_POLICY]),
            feature_configs: policy_configs(policy),
            effective_block: U256::from(110),
        },
    );

    let at = |db: &mut InMemoryDB, block: u64| {
        load_xlayer_evm_config(db, XLAYER_TESTNET_CHAIN_ID, U256::from(block))
            .xlayer_config
            .expect("XLayer chain has a config snapshot")
    };

    assert_eq!(
        at(&mut db, 100),
        XLayerConfigSnapshot {
            feature_flags: legacy_feature_flags(XLAYER_TESTNET_CHAIN_ID),
            ..Default::default()
        }
    );

    let baseline = at(&mut db, 109);
    assert!(baseline.feature_enabled(FEATURE_ML_DSA).0);
    assert!(baseline.feature_enabled(FEATURE_SLH_DSA).0);
    assert!(baseline.feature_enabled(FEATURE_GASLESS).0);
    assert!(baseline.feature_enabled(FEATURE_FORCE_TX_BLACKLIST).0);
    assert_eq!(baseline.feature_enabled(FEATURE_ECRECOVER_POLICY), (false, &[][..]));

    let current = at(&mut db, 110);
    assert!(!current.feature_enabled(FEATURE_ML_DSA).0);
    assert_eq!(
        current.feature_enabled(FEATURE_ECRECOVER_POLICY),
        (true, &[policy.into_word()][..])
    );
    // Values of a feature whose bit is clear are never exposed.
    assert_eq!(current.feature_enabled(FEATURE_EOA_SIGN_POLICY), (false, &[][..]));
}

#[test]
fn global_switch_off_uses_chain_legacy_defaults() {
    for (chain_id, expected_pq) in [
        (XLAYER_DEVNET_CHAIN_ID, true),
        (XLAYER_TESTNET_CHAIN_ID, true),
        (XLAYER_MAINNET_CHAIN_ID, false),
    ] {
        let mut db = InMemoryDB::default();
        seed_effective_config(
            &mut db,
            flags(&[FEATURE_ML_DSA, FEATURE_ECRECOVER_POLICY]),
            Vec::new(),
        );
        let config = load_xlayer_evm_config(&mut db, chain_id, U256::from(CONFIG_TEST_BLOCK))
            .xlayer_config
            .expect("XLayer chain has a config snapshot");
        assert_eq!(config.feature_flags, legacy_feature_flags(chain_id));
        assert!(config.feature_enabled(FEATURE_GASLESS).0);
        assert!(config.feature_enabled(FEATURE_FORCE_TX_BLACKLIST).0);
        assert_eq!(config.feature_enabled(FEATURE_ML_DSA).0, expected_pq);
        assert_eq!(config.feature_enabled(FEATURE_SLH_DSA).0, expected_pq);
        assert!(!config.feature_enabled(FEATURE_ECRECOVER_POLICY).0);
    }
}

#[test]
fn mainnet_baseline_enables_gasless_and_blacklist() {
    let mut db = InMemoryDB::default();
    seed_record(
        &mut db,
        RecordSlots::old_config(),
        &ConfigRecord {
            feature_flags: XLAYER_MAINNET_BASELINE_FLAGS,
            feature_configs: Vec::new(),
            effective_block: U256::from(101),
        },
    );
    let config = load_xlayer_evm_config(&mut db, XLAYER_MAINNET_CHAIN_ID, U256::from(101))
        .xlayer_config
        .expect("XLayer chain has a config snapshot");
    assert_eq!(config.feature_flags, U256::from(0x07));
    assert!(config.feature_enabled(FEATURE_GASLESS).0);
    assert!(config.feature_enabled(FEATURE_FORCE_TX_BLACKLIST).0);
    assert!(!config.feature_enabled(FEATURE_ML_DSA).0);
    assert!(!config.feature_enabled(FEATURE_SLH_DSA).0);
}

#[test]
fn non_xlayer_chain_ignores_config_storage() {
    let mut db = InMemoryDB::default();
    seed_effective_config(&mut db, flags(&[FEATURE_CONFIG_ENABLED, FEATURE_ML_DSA]), Vec::new());
    let chain = load_xlayer_evm_config(&mut db, 10, U256::from(CONFIG_TEST_BLOCK));
    assert_eq!(chain.xlayer_config, Some(XLayerConfigSnapshot::default()));
}

#[test]
fn malformed_config_storage_is_fatal() {
    let mut db = InMemoryDB::default();
    let slots = RecordSlots::new_config();
    db.insert_account_storage(XLAYER_CONFIG_STATE, slots.config_word_count, U256::from(1)).unwrap();
    db.insert_account_storage(XLAYER_CONFIG_STATE, slots.config_data, U256::from(7)).unwrap();
    let chain = load_xlayer_evm_config(&mut db, XLAYER_DEVNET_CHAIN_ID, U256::from(1));
    assert!(chain.xlayer_config.is_none());
}

#[test]
fn config_storage_failure_is_fatal() {
    #[derive(Debug)]
    struct FailingDb;
    #[derive(Debug)]
    struct TestDbError;
    impl core::fmt::Display for TestDbError {
        fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("injected config database failure")
        }
    }
    impl core::error::Error for TestDbError {}
    impl DBErrorMarker for TestDbError {}

    impl Database for FailingDb {
        type Error = TestDbError;

        fn basic(&mut self, _address: Address) -> Result<Option<AccountInfo>, Self::Error> {
            Err(TestDbError)
        }

        fn code_by_hash(&mut self, _code_hash: B256) -> Result<Bytecode, Self::Error> {
            Err(TestDbError)
        }

        fn storage(&mut self, _address: Address, _index: U256) -> Result<U256, Self::Error> {
            Err(TestDbError)
        }

        fn block_hash(&mut self, _number: u64) -> Result<B256, Self::Error> {
            Err(TestDbError)
        }
    }

    let chain = load_xlayer_evm_config(&mut FailingDb, 195, U256::from(CONFIG_TEST_BLOCK));
    assert!(chain.xlayer_config.is_none());
}
