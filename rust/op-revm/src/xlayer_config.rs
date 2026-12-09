//! Raw, block-scoped `XLayer` configuration words.

use revm::{
    database_interface::Database,
    primitives::{Address, B256, U256, address, keccak256},
};
use std::vec::Vec;

/// `XLayer` L2 config predeploy. The `xlayer` prefix is encoded in the high 40 bits.
pub const XLAYER_CONFIG_STATE: Address = address!("0x786c617965720000000000000000000000000102");
/// At most eight 255-bit flag words are read per sequence.
pub const MAX_FLAG_WORDS: usize = 8;
/// Word bit 255 indicates that another word follows.
pub const CONTINUATION_BIT: U256 = U256::from_limbs([0, 0, 0, 1 << 63]);

/// Feature bit for `CONFIG_ENABLED`.
pub const FEATURE_CONFIG_ENABLED: usize = 0;
/// Feature bit for gasless transactions.
pub const FEATURE_GASLESS: usize = 1;
/// Feature bit for force transaction blacklist checks.
pub const FEATURE_FORCE_TX_BLACKLIST: usize = 2;
/// Feature bit for the EOA signing policy.
pub const FEATURE_EOA_SIGN_POLICY: usize = 3;
/// Feature bit for the EIP-7702 authority guard.
pub const FEATURE_EIP7702_AUTHORITY_GUARD: usize = 4;
/// Precompile bit for the ecrecover policy override.
pub const PRECOMPILE_ECRECOVER_POLICY: usize = 0;
/// Precompile bit for ML-DSA.
pub const PRECOMPILE_ML_DSA: usize = 1;
/// Precompile bit for SLH-DSA.
pub const PRECOMPILE_SLH_DSA: usize = 2;
/// Feature-address slot for the gasless policy contract.
pub const FEATURE_ADDRESS_GASLESS_SLOT: usize = 0;
/// Feature-address slot for the force-transaction blacklist contract.
pub const FEATURE_ADDRESS_FORCE_TX_BLACKLIST_SLOT: usize = 1;
/// Feature-address slot for the EOA policy contract.
pub const FEATURE_ADDRESS_EOA_POLICY_SLOT: usize = 2;

const FEATURE_WORDS_LABEL: &[u8] = b"xlayer.config.state.feature.words";
const PRECOMPILE_WORDS_LABEL: &[u8] = b"xlayer.config.state.precompile.words";
const FEATURE_ADDRESSES_LABEL: &[u8] = b"xlayer.config.state.feature.addresses";

/// The two independent raw-word sequences loaded at EVM creation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XLayerConfigSnapshot {
    /// Feature flag words as read from L2 storage.
    pub feature_words: Vec<U256>,
    /// Precompile flag words as read from L2 storage.
    pub precompile_words: Vec<U256>,
}

/// Failure while loading a block's `XLayer` config snapshot.
#[derive(Debug)]
pub enum XLayerConfigReadError<E> {
    /// A direct database read failed.
    Database(E),
    /// A sequence continued past the configured maximum.
    TooManyWords,
}

impl XLayerConfigSnapshot {
    /// Bit lookup over the low 255 bits of each word. Continuation bits are metadata.
    pub fn feature_enabled(&self, bit: usize) -> bool {
        flag_enabled(&self.feature_words, bit)
    }

    /// Returns whether a precompile bit is set.
    pub fn precompile_enabled(&self, bit: usize) -> bool {
        flag_enabled(&self.precompile_words, bit)
    }

    /// Returns whether runtime config management is active.
    pub fn config_enabled(&self) -> bool {
        self.feature_enabled(FEATURE_CONFIG_ENABLED)
    }
}

/// Checks a raw flag bit, excluding each word's continuation bit.
pub fn flag_enabled(words: &[U256], bit: usize) -> bool {
    let word = bit / 255;
    let offset = bit % 255;
    word < words.len() && (words[word] & (U256::from(1) << offset)) != U256::ZERO
}

/// Reads one feature address only when its associated feature flag has already been checked.
pub fn read_feature_address<DB: Database>(db: &mut DB, slot: usize) -> Result<Address, DB::Error> {
    let base = U256::from_be_bytes(keccak256(FEATURE_ADDRESSES_LABEL).0);
    let raw = db.storage(XLAYER_CONFIG_STATE, base + U256::from(slot))?;
    Ok(Address::from_word(B256::from(raw.to_be_bytes())))
}

/// Reads both bounded word sequences directly from the database, without EVM calls or journal
/// access. A malformed overlong sequence is rejected by the caller as a fatal config error.
pub fn read_config_snapshot<DB: Database>(
    db: &mut DB,
) -> Result<XLayerConfigSnapshot, XLayerConfigReadError<DB::Error>> {
    let feature_words = read_words(db, FEATURE_WORDS_LABEL)?;
    let precompile_words = read_words(db, PRECOMPILE_WORDS_LABEL)?;
    Ok(XLayerConfigSnapshot { feature_words, precompile_words })
}

fn read_words<DB: Database>(
    db: &mut DB,
    label: &[u8],
) -> Result<Vec<U256>, XLayerConfigReadError<DB::Error>> {
    let base = U256::from_be_bytes(keccak256(label).0);
    let mut words = Vec::new();
    for index in 0..MAX_FLAG_WORDS {
        let word = db
            .storage(XLAYER_CONFIG_STATE, base + U256::from(index))
            .map_err(XLayerConfigReadError::Database)?;
        words.push(word);
        if word & CONTINUATION_BIT == U256::ZERO {
            return Ok(words);
        }
    }
    // Distinguish a correctly terminated eight-word sequence from an overlong one by checking
    // the continuation marker on its last word.
    if words.last().is_some_and(|word| word & CONTINUATION_BIT != U256::ZERO) {
        return Err(XLayerConfigReadError::TooManyWords);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use revm::{
        database::InMemoryDB,
        primitives::{Address, U256},
    };

    fn storage_key(label: &[u8], index: usize) -> U256 {
        U256::from_be_bytes(keccak256(label).0) + U256::from(index)
    }

    fn insert_word(db: &mut InMemoryDB, label: &[u8], index: usize, value: U256) {
        db.insert_account_storage(XLAYER_CONFIG_STATE, storage_key(label, index), value).unwrap();
    }

    #[test]
    fn flag_enabled_uses_255_bit_stride() {
        let words = [U256::from(1) << 254, U256::from(1) << 254];
        assert!(flag_enabled(&words, 254));
        assert!(flag_enabled(&words, 255 + 254));
        assert!(!flag_enabled(&words, 255));
        assert!(!flag_enabled(&words, 510));
    }

    #[test]
    fn zero_state_is_legacy_config() {
        let snapshot = read_config_snapshot(&mut InMemoryDB::default()).unwrap();
        assert_eq!(snapshot.feature_words, vec![U256::ZERO]);
        assert_eq!(snapshot.precompile_words, vec![U256::ZERO]);
        assert!(!snapshot.config_enabled());
    }

    #[test]
    fn reads_continuation_words_and_feature_addresses() {
        let mut db = InMemoryDB::default();
        insert_word(
            &mut db,
            FEATURE_WORDS_LABEL,
            0,
            CONTINUATION_BIT | U256::from(1 << FEATURE_GASLESS),
        );
        insert_word(&mut db, FEATURE_WORDS_LABEL, 1, U256::from(1 << FEATURE_EOA_SIGN_POLICY));
        insert_word(
            &mut db,
            PRECOMPILE_WORDS_LABEL,
            0,
            U256::from(1 << PRECOMPILE_ECRECOVER_POLICY),
        );

        let policy = Address::repeat_byte(0x42);
        db.insert_account_storage(
            XLAYER_CONFIG_STATE,
            storage_key(FEATURE_ADDRESSES_LABEL, FEATURE_ADDRESS_EOA_POLICY_SLOT),
            U256::from_be_bytes(policy.into_word().0),
        )
        .unwrap();

        let snapshot = read_config_snapshot(&mut db).unwrap();
        assert!(snapshot.feature_enabled(FEATURE_GASLESS));
        assert!(snapshot.feature_enabled(255 + FEATURE_EOA_SIGN_POLICY));
        assert!(snapshot.precompile_enabled(PRECOMPILE_ECRECOVER_POLICY));
        assert_eq!(read_feature_address(&mut db, FEATURE_ADDRESS_EOA_POLICY_SLOT).unwrap(), policy);
    }

    #[test]
    fn rejects_overlong_sequences() {
        let mut db = InMemoryDB::default();
        for index in 0..MAX_FLAG_WORDS {
            insert_word(&mut db, FEATURE_WORDS_LABEL, index, CONTINUATION_BIT);
        }
        assert!(matches!(read_config_snapshot(&mut db), Err(XLayerConfigReadError::TooManyWords)));
    }
}
