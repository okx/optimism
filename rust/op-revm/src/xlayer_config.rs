//! Raw, block-scoped `XLayer` configuration words.

use alloy_sol_types::{SolValue, sol};
use revm::{
    database_interface::Database,
    primitives::{Address, B256, U256, address, keccak256},
};
use std::{collections::BTreeMap, vec::Vec};

/// `XLayer` L2 config precompile address. The `xlayer` prefix is encoded in the high 40 bits.
pub const XLAYER_CONFIG_ADDRESS: Address = address!("0x786c617965720000000000000000000000000000");
/// Backward-compatible alias for the config precompile address.
pub const XLAYER_CONFIG_STATE: Address = XLAYER_CONFIG_ADDRESS;
/// At most eight 255-bit feature words are read per sequence.
pub const MAX_FEATURE_WORDS: usize = 8;
/// Feature word bit 255 indicates that another word follows.
pub const CONTINUATION_BIT: U256 = U256::from_limbs([0, 0, 0, 1 << 63]);
/// Legacy effective bits: Gasless, Blacklist, ML-DSA, SLH-DSA.
pub const LEGACY_FEATURE_BITS: u64 = 0b11110;

/// Feature bit for the global config switch.
pub const FEATURE_CONFIG_ENABLED: usize = 0;
/// Feature bit tracked for Gasless.
pub const FEATURE_GASLESS: usize = 1;
/// Feature bit tracked for Force Tx Blacklist.
pub const FEATURE_FORCE_TX_BLACKLIST: usize = 2;
/// Feature bit for ML-DSA.
pub const FEATURE_ML_DSA: usize = 3;
/// Feature bit for SLH-DSA.
pub const FEATURE_SLH_DSA: usize = 4;
/// Feature bit for the EOA signing policy.
pub const FEATURE_EOA_SIGN_POLICY: usize = 5;
/// Feature bit for the EIP-7702 authority guard.
pub const FEATURE_EIP7702_AUTHORITY_GUARD: usize = 6;
/// Feature bit for the ecrecover policy.
pub const FEATURE_ECRECOVER_POLICY: usize = 7;

/// Storage label for feature words.
pub const FEATURE_WORDS_LABEL: &[u8] = b"xlayer.config.state.feature.words";
/// Storage label for the encoded `FeatureAddress[]` word count.
pub const FEATURE_CONFIG_WORD_COUNT_LABEL: &[u8] = b"xlayer.config.state.feature.data.count";
/// Storage label for the encoded `FeatureAddress[]` words.
pub const FEATURE_CONFIG_DATA_LABEL: &[u8] = b"xlayer.config.state.feature.data";
/// Storage label for per-feature value counts.
pub const FEATURE_VALUES_COUNT_LABEL: &[u8] = b"xlayer.config.state.feature.values.count";
/// Storage label for per-feature bytes32 values.
pub const FEATURE_VALUES_LABEL: &[u8] = b"xlayer.config.state.feature.values";
/// Storage label for the current owner.
pub const OWNER_LABEL: &[u8] = b"xlayer.config.state.owner";

sol! {
    struct SolFeatureAddress {
        uint256 bitIndex;
        bytes32[] values;
    }
}

/// The block-scoped configuration loaded at EVM creation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XLayerConfigSnapshot {
    /// Effective feature words after applying legacy defaults.
    pub feature_words: Vec<U256>,
    /// bytes32 values indexed by feature bit.
    pub feature_values: BTreeMap<usize, Vec<B256>>,
}

/// Failure while loading a block's `XLayer` config snapshot.
#[derive(Debug)]
pub enum XLayerConfigReadError<E> {
    /// A direct database read failed.
    Database(E),
    /// A sequence continued past the configured maximum.
    TooManyWords,
    /// Stored feature data was malformed.
    InvalidFeatureData,
}

impl XLayerConfigSnapshot {
    /// Returns whether a feature is enabled and its configured bytes32 values.
    pub fn feature_enabled(&self, bit: usize) -> (bool, &[B256]) {
        if !flag_enabled(&self.feature_words, bit) {
            return (false, &[]);
        }
        (true, self.feature_values.get(&bit).map(Vec::as_slice).unwrap_or(&[]))
    }
}

/// Checks a feature bit across 255-bit words.
pub fn flag_enabled(words: &[U256], bit: usize) -> bool {
    let word = bit / 255;
    let offset = bit % 255;
    word < words.len() && (words[word] & (U256::from(1) << offset)) != U256::ZERO
}

/// Returns the storage slot containing the number of bytes32 values for one feature bit.
pub fn feature_value_count_slot(bit_index: usize) -> U256 {
    indexed_mapping_slot(FEATURE_VALUES_COUNT_LABEL, bit_index)
}

/// Returns the storage slot for one bytes32 value of a feature bit.
pub fn feature_value_slot(bit_index: usize, value_index: usize) -> U256 {
    indexed_mapping_slot(FEATURE_VALUES_LABEL, bit_index) + U256::from(value_index)
}

fn indexed_mapping_slot(label: &[u8], index: usize) -> U256 {
    let mut encoded = [0u8; 64];
    encoded[..32].copy_from_slice(&U256::from(index).to_be_bytes::<32>());
    encoded[32..].copy_from_slice(&keccak256(label).0);
    U256::from_be_bytes(keccak256(encoded).0)
}

/// Reads the feature-word sequence directly from the database.
pub fn read_config_snapshot<DB: Database>(
    db: &mut DB,
) -> Result<XLayerConfigSnapshot, XLayerConfigReadError<DB::Error>> {
    let feature_words = read_words(db, FEATURE_WORDS_LABEL)?;
    let feature_values = read_feature_values(db)?;
    Ok(XLayerConfigSnapshot { feature_words, feature_values })
}

fn read_feature_values<DB: Database>(
    db: &mut DB,
) -> Result<BTreeMap<usize, Vec<B256>>, XLayerConfigReadError<DB::Error>> {
    let count_slot = U256::from_be_bytes(keccak256(FEATURE_CONFIG_WORD_COUNT_LABEL).0);
    let word_count: usize = db
        .storage(XLAYER_CONFIG_STATE, count_slot)
        .map_err(XLayerConfigReadError::Database)?
        .try_into()
        .map_err(|_| XLayerConfigReadError::InvalidFeatureData)?;

    if word_count == 0 {
        return Ok(BTreeMap::new());
    }

    let base = U256::from_be_bytes(keccak256(FEATURE_CONFIG_DATA_LABEL).0);
    let mut encoded = Vec::with_capacity(word_count * 32_usize);
    for index in 0..word_count {
        let word = db
            .storage(XLAYER_CONFIG_STATE, base + U256::from(index))
            .map_err(XLayerConfigReadError::Database)?;
        encoded.extend_from_slice(&word.to_be_bytes::<32>());
    }

    let entries = <Vec<SolFeatureAddress> as SolValue>::abi_decode(&encoded)
        .map_err(|_| XLayerConfigReadError::InvalidFeatureData)?;
    let mut values = BTreeMap::new();
    for entry in entries {
        let bit_index =
            entry.bitIndex.try_into().map_err(|_| XLayerConfigReadError::InvalidFeatureData)?;
        values.insert(bit_index, entry.values);
    }
    Ok(values)
}

fn read_words<DB: Database>(
    db: &mut DB,
    label: &[u8],
) -> Result<Vec<U256>, XLayerConfigReadError<DB::Error>> {
    let base = U256::from_be_bytes(keccak256(label).0);
    let mut words = Vec::new();
    for index in 0..MAX_FEATURE_WORDS {
        let word = db
            .storage(XLAYER_CONFIG_STATE, base + U256::from(index))
            .map_err(XLayerConfigReadError::Database)?;
        words.push(word);
        if word & CONTINUATION_BIT == U256::ZERO {
            return Ok(words);
        }
    }
    Err(XLayerConfigReadError::TooManyWords)
}

#[cfg(test)]
mod tests {
    use super::*;
    use revm::database::InMemoryDB;

    fn storage_key(label: &[u8], index: usize) -> U256 {
        U256::from_be_bytes(keccak256(label).0) + U256::from(index)
    }

    fn insert_word(db: &mut InMemoryDB, index: usize, value: U256) {
        db.insert_account_storage(
            XLAYER_CONFIG_STATE,
            storage_key(FEATURE_WORDS_LABEL, index),
            value,
        )
        .unwrap();
    }

    fn insert_feature_addresses(db: &mut InMemoryDB, entries: Vec<SolFeatureAddress>) {
        let encoded = entries.abi_encode();
        let words: Vec<U256> = encoded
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

    #[test]
    fn feature_bits_use_255_bit_stride() {
        let words = [U256::from(1) << 254, U256::from(1) << 254];
        assert!(flag_enabled(&words, 254));
        assert!(flag_enabled(&words, 255 + 254));
        assert!(!flag_enabled(&words, 255));
    }

    #[test]
    fn zero_state_has_no_features() {
        let snapshot = read_config_snapshot(&mut InMemoryDB::default()).unwrap();
        assert_eq!(snapshot.feature_words, vec![U256::ZERO]);
    }

    #[test]
    fn disabled_feature_does_not_return_values() {
        let policy = Address::repeat_byte(0x42);
        let snapshot = XLayerConfigSnapshot {
            feature_words: vec![U256::ZERO],
            feature_values: BTreeMap::from([(FEATURE_EOA_SIGN_POLICY, vec![policy.into_word()])]),
        };

        assert_eq!(snapshot.feature_enabled(FEATURE_EOA_SIGN_POLICY), (false, &[][..]));
    }

    #[test]
    fn reads_continuation_words_and_feature_addresses() {
        let mut db = InMemoryDB::default();
        insert_word(&mut db, 0, CONTINUATION_BIT | U256::from(1 << FEATURE_GASLESS));
        insert_word(&mut db, 1, U256::from(1 << FEATURE_EOA_SIGN_POLICY));

        let policy = Address::repeat_byte(0x42);
        insert_feature_addresses(
            &mut db,
            vec![SolFeatureAddress {
                bitIndex: U256::from(255 + FEATURE_EOA_SIGN_POLICY),
                values: vec![policy.into_word()],
            }],
        );

        let snapshot = read_config_snapshot(&mut db).unwrap();
        assert!(snapshot.feature_enabled(FEATURE_GASLESS).0);
        assert_eq!(
            snapshot.feature_enabled(255 + FEATURE_EOA_SIGN_POLICY),
            (true, &[policy.into_word()][..])
        );
    }

    #[test]
    fn rejects_overlong_sequences() {
        let mut db = InMemoryDB::default();
        for index in 0..MAX_FEATURE_WORDS {
            insert_word(&mut db, index, CONTINUATION_BIT);
        }
        assert!(matches!(read_config_snapshot(&mut db), Err(XLayerConfigReadError::TooManyWords)));
    }
}
