//! `XLayer` block-config integration tests.

use super::*;
use alloy_primitives::{B256, U256, keccak256};
use op_revm::{
    xlayer_config::{
        FEATURE_ADDRESS_EOA_POLICY_SLOT, FEATURE_CONFIG_ENABLED, PRECOMPILE_ECRECOVER_POLICY,
        XLAYER_CONFIG_STATE,
    },
    xlayer_eoa_policy::XLAYER_DEVNET_EOA_POLICY_CONTRACT,
};
use revm::{
    Database,
    database::{DBErrorMarker, InMemoryDB},
    state::{AccountInfo, Bytecode},
};

const FEATURE_WORD_LABEL: &[u8] = b"xlayer.config.state.feature.words";
const PRECOMPILE_WORD_LABEL: &[u8] = b"xlayer.config.state.precompile.words";
const FEATURE_ADDRESS_LABEL: &[u8] = b"xlayer.config.state.feature.addresses";

fn word_slot(label: &[u8], index: usize) -> U256 {
    U256::from_be_bytes(keccak256(label).0) + U256::from(index)
}

fn seed_words(
    db: &mut InMemoryDB,
    feature_words: &[U256],
    precompile_words: &[U256],
    policy: Option<Address>,
) {
    for (index, value) in feature_words.iter().enumerate() {
        db.insert_account_storage(
            XLAYER_CONFIG_STATE,
            word_slot(FEATURE_WORD_LABEL, index),
            *value,
        )
        .unwrap();
    }
    for (index, value) in precompile_words.iter().enumerate() {
        db.insert_account_storage(
            XLAYER_CONFIG_STATE,
            word_slot(PRECOMPILE_WORD_LABEL, index),
            *value,
        )
        .unwrap();
    }
    if let Some(policy) = policy {
        db.insert_account_storage(
            XLAYER_CONFIG_STATE,
            word_slot(FEATURE_ADDRESS_LABEL, FEATURE_ADDRESS_EOA_POLICY_SLOT),
            U256::from_be_bytes(policy.into_word().0),
        )
        .unwrap();
    }
}

#[test]
fn zero_state_keeps_legacy_policy_resolution() {
    let mut db = InMemoryDB::default();
    let (chain, policy) = load_xlayer_evm_config(&mut db, 195);
    let config = chain.xlayer_config.as_ref().expect("zero state still produces a snapshot");

    assert!(!config.config_enabled());
    assert_eq!(policy, Some(XLAYER_DEVNET_EOA_POLICY_CONTRACT));
    assert!(chain.xlayer_config.is_some());
}

#[test]
fn default_l1_block_info_has_successful_legacy_snapshot() {
    let chain = L1BlockInfo::default();
    assert_eq!(chain.xlayer_config, Some(Default::default()));
}

#[test]
fn enabled_config_reads_policy_only_when_ecrecover_flag_is_on() {
    let feature_on = U256::from(1u8) << FEATURE_CONFIG_ENABLED;
    let ecrecover_on = U256::from(1u8) << PRECOMPILE_ECRECOVER_POLICY;
    let mut db = InMemoryDB::default();
    seed_words(&mut db, &[feature_on], &[ecrecover_on], Some(Address::repeat_byte(0x42)));

    let (chain, policy) = load_xlayer_evm_config(&mut db, 195);
    assert!(chain.xlayer_config.as_ref().expect("snapshot").config_enabled());
    assert_eq!(policy, Some(Address::repeat_byte(0x42)));
    assert!(chain.xlayer_config.is_some());

    let mut db = InMemoryDB::default();
    seed_words(&mut db, &[feature_on], &[U256::ZERO], Some(Address::repeat_byte(0x43)));
    let (chain, policy) = load_xlayer_evm_config(&mut db, 195);
    assert_eq!(policy, None);
    assert!(chain.xlayer_config.is_some());

    let mut db = InMemoryDB::default();
    seed_words(&mut db, &[feature_on], &[ecrecover_on], Some(Address::ZERO));
    let (chain, policy) = load_xlayer_evm_config(&mut db, 195);
    assert_eq!(policy, None);
    assert!(chain.xlayer_config.is_some());
}

#[test]
fn feature_policy_flag_does_not_require_feature_address_read() {
    #[derive(Debug)]
    struct NoAddressReadDb {
        inner: InMemoryDB,
    }

    #[derive(Debug)]
    struct TestDbError;
    impl core::fmt::Display for TestDbError {
        fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("injected config storage read")
        }
    }
    impl core::error::Error for TestDbError {}
    impl DBErrorMarker for TestDbError {}

    impl Database for NoAddressReadDb {
        type Error = TestDbError;

        fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>, Self::Error> {
            Ok(self.inner.basic(address).expect("infallible in-memory database"))
        }

        fn code_by_hash(&mut self, code_hash: B256) -> Result<Bytecode, Self::Error> {
            Ok(self.inner.code_by_hash(code_hash).expect("infallible in-memory database"))
        }

        fn storage(&mut self, address: Address, index: U256) -> Result<U256, Self::Error> {
            if address == XLAYER_CONFIG_STATE &&
                index >= word_slot(FEATURE_ADDRESS_LABEL, FEATURE_ADDRESS_EOA_POLICY_SLOT)
            {
                return Err(TestDbError);
            }
            Ok(self.inner.storage(address, index).expect("infallible in-memory database"))
        }

        fn block_hash(&mut self, number: u64) -> Result<B256, Self::Error> {
            Ok(self.inner.block_hash(number).expect("infallible in-memory database"))
        }
    }

    let mut inner = InMemoryDB::default();
    seed_words(
        &mut inner,
        &[U256::from(1u8) << FEATURE_CONFIG_ENABLED],
        &[U256::ZERO],
        Some(Address::repeat_byte(0x44)),
    );
    let mut db = NoAddressReadDb { inner };
    let (chain, policy) = load_xlayer_evm_config(&mut db, 195);

    assert_eq!(policy, None);
    assert!(chain.xlayer_config.is_some());
}

#[test]
fn config_storage_failure_is_marked_fatal() {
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

    let mut db = FailingDb;
    let (chain, policy) = load_xlayer_evm_config(&mut db, 195);
    assert!(chain.xlayer_config.is_none());
    assert_eq!(policy, None);
}
