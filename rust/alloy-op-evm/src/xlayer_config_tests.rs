//! `XLayerConfig` block-config integration tests.

use super::*;
use alloy_primitives::{B256, U256, keccak256};
use alloy_sol_types::{SolValue, sol};
use op_revm::xlayer_config::{
    FEATURE_CONFIG_DATA_LABEL, FEATURE_CONFIG_ENABLED, FEATURE_CONFIG_WORD_COUNT_LABEL,
    FEATURE_ECRECOVER_POLICY, FEATURE_EIP7702_AUTHORITY_GUARD, FEATURE_EOA_SIGN_POLICY,
    FEATURE_GASLESS, FEATURE_ML_DSA, FEATURE_SLH_DSA, FEATURE_WORDS_LABEL, XLAYER_CONFIG_STATE,
};
use revm::{
    Database,
    database::{DBErrorMarker, InMemoryDB},
    state::{AccountInfo, Bytecode},
};

sol! {
    struct TestFeatureAddress {
        uint256 bitIndex;
        bytes32[] values;
    }
}

fn storage_key(label: &[u8], index: usize) -> U256 {
    U256::from_be_bytes(keccak256(label).0) + U256::from(index)
}

fn seed_config(db: &mut InMemoryDB, feature_words: &[U256], policy: Option<Address>) {
    for (index, word) in feature_words.iter().enumerate() {
        db.insert_account_storage(
            XLAYER_CONFIG_STATE,
            storage_key(FEATURE_WORDS_LABEL, index),
            *word,
        )
        .unwrap();
    }
    if let Some(policy) = policy {
        let entries =
            [FEATURE_EOA_SIGN_POLICY, FEATURE_EIP7702_AUTHORITY_GUARD, FEATURE_ECRECOVER_POLICY]
                .into_iter()
                .map(|bit| TestFeatureAddress {
                    bitIndex: U256::from(bit),
                    values: vec![policy.into_word()],
                })
                .collect::<Vec<_>>()
                .abi_encode();
        let words: Vec<U256> = entries
            .chunks(32)
            .map(|chunk| {
                let mut word = [0u8; 32];
                word[..chunk.len()].copy_from_slice(chunk);
                U256::from_be_bytes(word)
            })
            .collect();
        db.insert_account_storage(
            XLAYER_CONFIG_STATE,
            storage_key(FEATURE_CONFIG_WORD_COUNT_LABEL, 0),
            U256::from(words.len()),
        )
        .unwrap();
        for (index, word) in words.into_iter().enumerate() {
            db.insert_account_storage(
                XLAYER_CONFIG_STATE,
                storage_key(FEATURE_CONFIG_DATA_LABEL, index),
                word,
            )
            .unwrap();
        }
    }
}

#[test]
fn zero_state_applies_legacy_defaults() {
    let chain = load_xlayer_evm_config(&mut InMemoryDB::default(), 195);
    let config = chain.xlayer_config.expect("XLayer chain has a config snapshot");

    assert!(!config.feature_enabled(FEATURE_CONFIG_ENABLED).0);
    assert!(config.feature_enabled(FEATURE_GASLESS).0);
    assert!(config.feature_enabled(2).0);
    assert!(config.feature_enabled(FEATURE_ML_DSA).0);
    assert!(config.feature_enabled(FEATURE_SLH_DSA).0);
    assert!(!config.feature_enabled(FEATURE_EOA_SIGN_POLICY).0);
    assert!(!config.feature_enabled(6).0);
    assert!(!config.feature_enabled(FEATURE_ECRECOVER_POLICY).0);
    assert!(config.feature_values.is_empty());
}

#[test]
fn global_enable_uses_stored_feature_words() {
    let mut db = InMemoryDB::default();
    let feature_bits =
        (U256::from(1) << FEATURE_CONFIG_ENABLED) | (U256::from(1) << FEATURE_ECRECOVER_POLICY);
    let policy = Address::repeat_byte(0x42);
    seed_config(&mut db, &[feature_bits], Some(policy));

    let chain = load_xlayer_evm_config(&mut db, 195);
    let config = chain.xlayer_config.expect("XLayer chain has a config snapshot");
    assert!(config.feature_enabled(FEATURE_CONFIG_ENABLED).0);
    assert!(!config.feature_enabled(FEATURE_ML_DSA).0);
    assert_eq!(config.feature_enabled(FEATURE_ECRECOVER_POLICY), (true, &[policy.into_word()][..]));
    assert_eq!(config.feature_enabled(FEATURE_EOA_SIGN_POLICY), (false, &[][..]));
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

    let chain = load_xlayer_evm_config(&mut FailingDb, 195);
    assert!(chain.xlayer_config.is_none());
}
