//! Block-scoped `XLayer` configuration.
//!
//! The L2 `XLayerConfig` precompile keeps at most two complete [`ConfigRecord`]s: `oldConfig`, the
//! record that was effective before the latest update (or the chain baseline written by the first
//! update), and `newConfig`, the latest submitted record. Each record has an `effectiveBlock`;
//! `effectiveBlock == 0` marks an empty record. For block `B` the effective record is the one with
//! the largest `effectiveBlock <= B`. When no record is effective, the EVM loader applies the
//! chain's legacy feature defaults.

use alloy_sol_types::{SolValue, sol};
use revm::{
    database_interface::Database,
    primitives::{Address, B256, U256, address, alloy_primitives::U160, keccak256},
};
use std::vec::Vec;

/// `XLayer` devnet chain ID.
pub const XLAYER_DEVNET_CHAIN_ID: u64 = 195;
/// `XLayer` testnet chain ID.
pub const XLAYER_TESTNET_CHAIN_ID: u64 = 1952;
/// `XLayer` mainnet chain ID.
pub const XLAYER_MAINNET_CHAIN_ID: u64 = 196;

/// `XLayer` L2 config precompile address. The `xlayer` prefix is encoded in the high 40 bits.
pub const XLAYER_CONFIG_ADDRESS: Address = address!("0x786c617965720000000000000000000000000000");
/// Backward-compatible alias for the config precompile address.
pub const XLAYER_CONFIG_STATE: Address = XLAYER_CONFIG_ADDRESS;
/// Number of feature flags representable by a single `uint256`.
pub const MAX_FEATURE_BITS: usize = 256;
/// Maximum number of `bytes32` values one feature may carry.
pub const MAX_FEATURE_VALUES: usize = 32;
/// Maximum ABI-encoded words in one complete `FeatureConfig[]` value.
///
/// 2,048 words can hold all 255 non-global feature IDs with one `bytes32`
/// value each (2 + 255 * (4 + 1) = 1,277 words) and leaves room for
/// additional values.
pub const MAX_CONFIG_WORDS: usize = 2048;

/// Feature bit selecting explicit config; when clear, chain legacy defaults apply.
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
/// Highest feature ID accepted by config validation.
///
/// Set well above the currently implemented features so a future feature can be configured
/// before nodes are upgraded. The behavior change then activates at the configured
/// `effectiveBlock`, rather than making the `setConfig` transaction itself a fork point.
/// The current capacity of 254 feature IDs is sufficient; IDs above this value are reserved.
pub const MAX_FEATURE_ID: usize = 254;

/// Testnet baseline on the first update: Config Enabled, Gasless, Force Tx Blacklist, ML-DSA,
/// and SLH-DSA.
pub const XLAYER_TESTNET_BASELINE_FLAGS: U256 = U256::from_limbs([0x1f, 0, 0, 0]);
/// Mainnet baseline on the first update: Config Enabled, Gasless, and Force Tx Blacklist.
pub const XLAYER_MAINNET_BASELINE_FLAGS: U256 = U256::from_limbs([0x07, 0, 0, 0]);

/// Testnet feature defaults used while explicit config is disabled (bit 0 clear).
pub const XLAYER_TESTNET_LEGACY_FEATURE_FLAGS: U256 = U256::from_limbs([0x1e, 0, 0, 0]);
/// Mainnet feature defaults used while explicit config is disabled (bit 0 clear).
pub const XLAYER_MAINNET_LEGACY_FEATURE_FLAGS: U256 = U256::from_limbs([0x06, 0, 0, 0]);

/// Storage label of the `oldConfig` record header.
pub const OLD_CONFIG_LABEL: &[u8] = b"xlayer.config.v2.old";
/// Storage label of the `oldConfig` encoded `FeatureConfig[]` words.
pub const OLD_CONFIG_DATA_LABEL: &[u8] = b"xlayer.config.v2.old.configs";
/// Storage label of the `newConfig` record header.
pub const NEW_CONFIG_LABEL: &[u8] = b"xlayer.config.v2.new";
/// Storage label of the `newConfig` encoded `FeatureConfig[]` words.
pub const NEW_CONFIG_DATA_LABEL: &[u8] = b"xlayer.config.v2.new.configs";

sol! {
    struct SolFeatureConfig {
        uint256 id;
        bytes32[] configValues;
    }
}

/// Returns the feature flags written as `oldConfig` by the first update on `chain_id`.
///
/// Devnet follows testnet so PQ precompiles stay available after the first update.
#[allow(clippy::match_same_arms)] // Keep every supported network explicit in the switch.
pub const fn baseline_feature_flags(chain_id: u64) -> U256 {
    match chain_id {
        XLAYER_TESTNET_CHAIN_ID | XLAYER_DEVNET_CHAIN_ID => XLAYER_TESTNET_BASELINE_FLAGS,
        XLAYER_MAINNET_CHAIN_ID => XLAYER_MAINNET_BASELINE_FLAGS,
        _ => U256::ZERO,
    }
}

/// Returns legacy feature flags used while explicit config is disabled (bit 0 clear).
pub const fn legacy_feature_flags(chain_id: u64) -> U256 {
    match chain_id {
        XLAYER_TESTNET_CHAIN_ID | XLAYER_DEVNET_CHAIN_ID => XLAYER_TESTNET_LEGACY_FEATURE_FLAGS,
        XLAYER_MAINNET_CHAIN_ID => XLAYER_MAINNET_LEGACY_FEATURE_FLAGS,
        _ => U256::ZERO,
    }
}

/// Devnet L1 `XLayerSystemConfig` proxy: the nonce-1 `CREATE` address of devkey `user-key-10100`
/// (`m/44'/60'/0'/0/10100` of the test mnemonic), which deploys the implementation at nonce 0.
pub const XLAYER_DEVNET_SYSTEM_CONFIG: Address =
    address!("0x093F5bdD0EaCd298a6775a85896928a07D6b2152");

/// `XLayer` testnet L1 `XLayerSystemConfig` proxy address.
///
/// L1 original address (Ethereum Sepolia): `0x3B84de1AA65538B797008B661e2bA7Fe5329B196`.
/// The L2 authorized caller is derived by applying OP's L1-to-L2 alias.
pub const XLAYER_TESTNET_SYSTEM_CONFIG: Address =
    address!("0x3B84de1AA65538B797008B661e2bA7Fe5329B196");

/// `XLayer` mainnet L1 `XLayerSystemConfig` proxy address.
///
/// L1 original address (Ethereum mainnet): `0x3B84de1AA65538B797008B661e2bA7Fe5329B196`.
/// The L2 authorized caller is derived by applying OP's L1-to-L2 alias.
pub const XLAYER_MAINNET_SYSTEM_CONFIG: Address =
    address!("0x3B84de1AA65538B797008B661e2bA7Fe5329B196");

/// Offset the L1 portal adds to a contract sender (`AddressAliasHelper.applyL1ToL2Alias`).
/// `0x1111000000000000000000000000000000001111` as little-endian 64-bit limbs.
const L1_TO_L2_ALIAS_OFFSET: U160 = U160::from_limbs([0x1111, 0, 0x1111_0000]);

/// Returns the L1 `XLayerSystemConfig` for `chain_id`, or zero for an unsupported chain.
#[allow(clippy::match_same_arms)] // Keep every supported network explicit in the switch.
pub const fn xlayer_system_config(chain_id: u64) -> Address {
    match chain_id {
        XLAYER_DEVNET_CHAIN_ID => XLAYER_DEVNET_SYSTEM_CONFIG,
        XLAYER_TESTNET_CHAIN_ID => XLAYER_TESTNET_SYSTEM_CONFIG,
        XLAYER_MAINNET_CHAIN_ID => XLAYER_MAINNET_SYSTEM_CONFIG,
        _ => Address::ZERO,
    }
}

/// Applies the L1-to-L2 alias the portal uses for deposits sent by an L1 contract.
pub fn apply_l1_to_l2_alias(l1_address: Address) -> Address {
    let aliased = U160::from_be_slice(l1_address.as_slice()).wrapping_add(L1_TO_L2_ALIAS_OFFSET);
    Address::from(aliased.to_be_bytes::<20>())
}

/// Returns the only L2 caller allowed to update the config, or zero when none is configured.
pub fn authorized_config_caller(chain_id: u64) -> Address {
    let system_config = xlayer_system_config(chain_id);
    if system_config.is_zero() { Address::ZERO } else { apply_l1_to_l2_alias(system_config) }
}

/// One feature's opaque `bytes32` configuration values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FeatureConfig {
    /// Feature bit, `0..256`.
    pub id: usize,
    /// Raw values; each feature defines its own meaning.
    pub config_values: Vec<B256>,
}

/// A complete config record. `effective_block == 0` marks an empty record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigRecord {
    /// One bit per feature; bit 0 selects explicit config instead of chain legacy defaults.
    pub feature_flags: U256,
    /// Per-feature values, in submission order.
    pub feature_configs: Vec<FeatureConfig>,
    /// First L2 block that uses this record.
    pub effective_block: U256,
}

impl ConfigRecord {
    /// Returns whether this record slot is empty.
    pub fn is_empty(&self) -> bool {
        self.effective_block.is_zero()
    }

    /// Returns whether this record is non-empty and effective at `block`.
    pub fn is_effective_at(&self, block: U256) -> bool {
        !self.is_empty() && block >= self.effective_block
    }
}

/// The stored `oldConfig` and `newConfig` records.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XLayerConfigState {
    /// Previously effective record, or the chain baseline written by the first update.
    pub old_config: ConfigRecord,
    /// Latest submitted record.
    pub new_config: ConfigRecord,
}

/// Rejection reasons for a config update. All checks run before any state is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetConfigError {
    /// `l2EffectiveBlock` is zero.
    ZeroEffectiveBlock,
    /// `l2EffectiveBlock <= currentBlock`.
    EffectiveBlockNotInFuture,
    /// A feature ID is above [`MAX_FEATURE_ID`].
    FeatureIdOutOfRange,
    /// A feature ID appears twice.
    DuplicateFeatureId,
    /// The encoded feature configs exceed [`MAX_CONFIG_WORDS`].
    TooManyTotalConfigWords,
    /// A feature carries more than [`MAX_FEATURE_VALUES`] values.
    TooManyFeatureValues,
}

impl SetConfigError {
    /// Returns the revert reason exposed by the precompile.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::ZeroEffectiveBlock => "effective block is zero",
            Self::EffectiveBlockNotInFuture => "effective block must be after current block",
            Self::FeatureIdOutOfRange => "feature id is out of range",
            Self::DuplicateFeatureId => "duplicate feature id",
            Self::TooManyTotalConfigWords => "too many total config words",
            Self::TooManyFeatureValues => "too many feature values",
        }
    }
}

impl XLayerConfigState {
    /// Returns the record effective at `block`, or `None` when no record is effective.
    pub fn effective_record(&self, block: U256) -> Option<&ConfigRecord> {
        if self.new_config.is_effective_at(block) {
            Some(&self.new_config)
        } else if self.old_config.is_effective_at(block) {
            Some(&self.old_config)
        } else {
            None
        }
    }

    /// Returns `newConfig` while it is still waiting for its effective block.
    pub fn pending_record(&self, block: U256) -> Option<&ConfigRecord> {
        (!self.new_config.is_empty() && block < self.new_config.effective_block)
            .then_some(&self.new_config)
    }

    /// Returns the immutable snapshot used by every EVM created for `block`.
    pub fn snapshot_at(&self, block: U256) -> XLayerConfigSnapshot {
        self.effective_record(block).cloned().map(XLayerConfigSnapshot::from).unwrap_or_default()
    }

    /// Applies one update submitted in `block` and returns the resulting state.
    ///
    /// The first update on an empty state writes the chain baseline as `oldConfig`, effective from
    /// `block + 1`, so the block that carries the update keeps the legacy defaults.
    pub fn apply_update(
        &self,
        chain_id: u64,
        block: U256,
        incoming: ConfigRecord,
    ) -> Result<Self, SetConfigError> {
        if incoming.effective_block.is_zero() {
            return Err(SetConfigError::ZeroEffectiveBlock);
        }
        if incoming.effective_block <= block {
            return Err(SetConfigError::EffectiveBlockNotInFuture);
        }
        validate_feature_flags(incoming.feature_flags)?;
        validate_feature_configs(&incoming.feature_configs)?;

        let old_config = if self.old_config.is_empty() && self.new_config.is_empty() {
            ConfigRecord {
                feature_flags: baseline_feature_flags(chain_id),
                feature_configs: Vec::new(),
                effective_block: block.saturating_add(U256::from(1)),
            }
        } else if self.new_config.is_effective_at(block) {
            self.new_config.clone()
        } else {
            self.old_config.clone()
        };
        Ok(Self { old_config, new_config: incoming })
    }
}

/// Rejects feature flags above the IDs understood by this node.
pub fn validate_feature_flags(feature_flags: U256) -> Result<(), SetConfigError> {
    if feature_flags >> (MAX_FEATURE_ID + 1) != U256::ZERO {
        return Err(SetConfigError::FeatureIdOutOfRange);
    }
    Ok(())
}

/// Validates feature IDs and value counts.
pub fn validate_feature_configs(configs: &[FeatureConfig]) -> Result<(), SetConfigError> {
    let mut seen = [false; MAX_FEATURE_BITS];
    let mut encoded_words: usize = if configs.is_empty() { 0 } else { 2 };
    for config in configs {
        if config.id > MAX_FEATURE_ID {
            return Err(SetConfigError::FeatureIdOutOfRange);
        }
        if seen[config.id] {
            return Err(SetConfigError::DuplicateFeatureId);
        }
        if config.config_values.len() > MAX_FEATURE_VALUES {
            return Err(SetConfigError::TooManyFeatureValues);
        }
        encoded_words = encoded_words.saturating_add(4).saturating_add(config.config_values.len());
        seen[config.id] = true;
    }
    if encoded_words > MAX_CONFIG_WORDS {
        return Err(SetConfigError::TooManyTotalConfigWords);
    }
    Ok(())
}

/// The block-scoped configuration selected at EVM creation.
///
/// [`Default`] is the disabled config: zero flags, no feature configs, effective block 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XLayerConfigSnapshot {
    /// Feature flags of the effective record.
    pub feature_flags: U256,
    /// Feature configs of the effective record.
    pub feature_configs: Vec<FeatureConfig>,
    /// Effective block of the selected record, or 0 when disabled.
    pub effective_block: U256,
}

impl From<ConfigRecord> for XLayerConfigSnapshot {
    fn from(record: ConfigRecord) -> Self {
        Self {
            feature_flags: record.feature_flags,
            feature_configs: record.feature_configs,
            effective_block: record.effective_block,
        }
    }
}

impl XLayerConfigSnapshot {
    /// Returns whether a feature is set in the block snapshot and its configured values.
    ///
    /// When the explicit config switch (bit 0) is clear, `load_xlayer_evm_config` replaces the
    /// snapshot with chain-specific legacy feature flags before EVM creation.
    pub fn feature_enabled(&self, bit: usize) -> (bool, &[B256]) {
        if bit > MAX_FEATURE_ID || !flag_enabled(self.feature_flags, bit) {
            return (false, &[]);
        }
        let values = self
            .feature_configs
            .iter()
            .find(|config| config.id == bit)
            .map(|config| config.config_values.as_slice())
            .unwrap_or(&[]);
        (true, values)
    }
}

/// Checks one bit of `feature_flags`.
pub const fn flag_enabled(feature_flags: U256, bit: usize) -> bool {
    bit < MAX_FEATURE_BITS && feature_flags.bit(bit)
}

/// Failure while loading a block's `XLayer` config snapshot.
#[derive(Debug)]
pub enum XLayerConfigReadError<E> {
    /// A direct database read failed.
    Database(E),
    /// Stored record data was malformed.
    InvalidFeatureData,
}

/// Storage slots of one config record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordSlots {
    /// `featureFlags` slot.
    pub feature_flags: U256,
    /// `effectiveBlock` slot.
    pub effective_block: U256,
    /// Number of 32-byte words of ABI-encoded `FeatureConfig[]`.
    pub config_word_count: U256,
    /// First slot of the ABI-encoded `FeatureConfig[]` words.
    pub config_data: U256,
}

impl RecordSlots {
    /// Slots of `oldConfig`.
    pub fn old_config() -> Self {
        Self::new(OLD_CONFIG_LABEL, OLD_CONFIG_DATA_LABEL)
    }

    /// Slots of `newConfig`.
    pub fn new_config() -> Self {
        Self::new(NEW_CONFIG_LABEL, NEW_CONFIG_DATA_LABEL)
    }

    fn new(label: &[u8], data_label: &[u8]) -> Self {
        let base = U256::from_be_bytes(keccak256(label).0);
        Self {
            feature_flags: base,
            effective_block: base + U256::from(1),
            config_word_count: base + U256::from(2),
            config_data: U256::from_be_bytes(keccak256(data_label).0),
        }
    }
}

/// ABI-encodes feature configs as storage words.
pub fn encode_feature_configs(configs: &[FeatureConfig]) -> Vec<U256> {
    if configs.is_empty() {
        return Vec::new();
    }
    let encoded = configs
        .iter()
        .map(|config| SolFeatureConfig {
            id: U256::from(config.id),
            configValues: config.config_values.clone(),
        })
        .collect::<Vec<_>>()
        .abi_encode();
    encoded
        .chunks(32)
        .map(|chunk| {
            let mut word = [0u8; 32];
            word[..chunk.len()].copy_from_slice(chunk);
            U256::from_be_bytes(word)
        })
        .collect()
}

/// Returns the `(slot, value)` writes that store `record` at `slots`.
///
/// Callers replacing a longer record must also clear its trailing config words.
pub fn record_storage(slots: RecordSlots, record: &ConfigRecord) -> Vec<(U256, U256)> {
    let words = encode_feature_configs(&record.feature_configs);
    let mut writes = Vec::with_capacity(words.len() + 3);
    writes.push((slots.feature_flags, record.feature_flags));
    writes.push((slots.effective_block, record.effective_block));
    writes.push((slots.config_word_count, U256::from(words.len())));
    writes.extend(
        words
            .into_iter()
            .enumerate()
            .map(|(index, word)| (slots.config_data + U256::from(index), word)),
    );
    writes
}

/// Decodes feature configs from ABI-encoded storage words and validates them.
pub fn decode_feature_configs(words: &[U256]) -> Option<Vec<FeatureConfig>> {
    if words.is_empty() {
        return Some(Vec::new());
    }
    let mut encoded = Vec::with_capacity(words.len() * 32);
    for word in words {
        encoded.extend_from_slice(&word.to_be_bytes::<32>());
    }
    let entries = <Vec<SolFeatureConfig> as SolValue>::abi_decode(&encoded).ok()?;
    let configs = entries
        .into_iter()
        .map(|entry| {
            Some(FeatureConfig { id: entry.id.try_into().ok()?, config_values: entry.configValues })
        })
        .collect::<Option<Vec<_>>>()?;
    validate_feature_configs(&configs).ok()?;
    Some(configs)
}

/// Reads one record through `read`, which loads one storage slot of the config precompile.
pub fn read_record_with<E>(
    read: &mut impl FnMut(U256) -> Result<U256, E>,
    slots: RecordSlots,
) -> Result<ConfigRecord, XLayerConfigReadError<E>> {
    let mut read = |slot| read(slot).map_err(XLayerConfigReadError::Database);
    let feature_flags = read(slots.feature_flags)?;
    validate_feature_flags(feature_flags).map_err(|_| XLayerConfigReadError::InvalidFeatureData)?;
    let effective_block = read(slots.effective_block)?;
    let word_count: usize = read(slots.config_word_count)?
        .try_into()
        .map_err(|_| XLayerConfigReadError::InvalidFeatureData)?;
    if word_count > MAX_CONFIG_WORDS {
        return Err(XLayerConfigReadError::InvalidFeatureData);
    }
    let mut words = Vec::with_capacity(word_count);
    for index in 0..word_count {
        words.push(read(slots.config_data + U256::from(index))?);
    }
    let feature_configs =
        decode_feature_configs(&words).ok_or(XLayerConfigReadError::InvalidFeatureData)?;
    Ok(ConfigRecord { feature_flags, feature_configs, effective_block })
}

/// Reads `oldConfig` and `newConfig` through `read`.
pub fn read_config_state_with<E>(
    mut read: impl FnMut(U256) -> Result<U256, E>,
) -> Result<XLayerConfigState, XLayerConfigReadError<E>> {
    Ok(XLayerConfigState {
        old_config: read_record_with(&mut read, RecordSlots::old_config())?,
        new_config: read_record_with(&mut read, RecordSlots::new_config())?,
    })
}

/// Reads `oldConfig` and `newConfig` directly from the database.
pub fn read_config_state<DB: Database>(
    db: &mut DB,
) -> Result<XLayerConfigState, XLayerConfigReadError<DB::Error>> {
    read_config_state_with(|slot| db.storage(XLAYER_CONFIG_STATE, slot))
}

/// Reads the stored records and selects the snapshot effective at `block`.
pub fn read_config_snapshot<DB: Database>(
    db: &mut DB,
    block: U256,
) -> Result<XLayerConfigSnapshot, XLayerConfigReadError<DB::Error>> {
    Ok(read_config_state(db)?.snapshot_at(block))
}

#[cfg(test)]
mod tests {
    use super::*;
    use revm::database::InMemoryDB;

    fn flags(bits: &[usize]) -> U256 {
        bits.iter().fold(U256::ZERO, |acc, bit| acc | (U256::from(1) << *bit))
    }

    fn record(feature_flags: U256, effective_block: u64) -> ConfigRecord {
        ConfigRecord {
            feature_flags,
            feature_configs: Vec::new(),
            effective_block: U256::from(effective_block),
        }
    }

    fn write_record(db: &mut InMemoryDB, slots: RecordSlots, record: &ConfigRecord) {
        for (slot, value) in record_storage(slots, record) {
            db.insert_account_storage(XLAYER_CONFIG_STATE, slot, value).unwrap();
        }
    }

    #[test]
    fn baselines_match_chain_ids() {
        assert_eq!(baseline_feature_flags(XLAYER_TESTNET_CHAIN_ID), U256::from(0x1f));
        assert_eq!(baseline_feature_flags(XLAYER_MAINNET_CHAIN_ID), U256::from(0x07));
        assert_eq!(
            XLAYER_TESTNET_BASELINE_FLAGS,
            flags(&[
                FEATURE_CONFIG_ENABLED,
                FEATURE_GASLESS,
                FEATURE_FORCE_TX_BLACKLIST,
                FEATURE_ML_DSA,
                FEATURE_SLH_DSA
            ])
        );
        assert_eq!(
            XLAYER_MAINNET_BASELINE_FLAGS,
            flags(&[FEATURE_CONFIG_ENABLED, FEATURE_GASLESS, FEATURE_FORCE_TX_BLACKLIST])
        );
        assert_eq!(baseline_feature_flags(10), U256::ZERO);
    }

    #[test]
    fn legacy_feature_flags_match_chain_ids() {
        assert_eq!(
            legacy_feature_flags(XLAYER_TESTNET_CHAIN_ID),
            flags(&[FEATURE_GASLESS, FEATURE_FORCE_TX_BLACKLIST, FEATURE_ML_DSA, FEATURE_SLH_DSA])
        );
        assert_eq!(
            legacy_feature_flags(XLAYER_DEVNET_CHAIN_ID),
            legacy_feature_flags(XLAYER_TESTNET_CHAIN_ID)
        );
        assert_eq!(
            legacy_feature_flags(XLAYER_MAINNET_CHAIN_ID),
            flags(&[FEATURE_GASLESS, FEATURE_FORCE_TX_BLACKLIST])
        );
        assert_eq!(legacy_feature_flags(10), U256::ZERO);
    }

    #[test]
    fn authorized_caller_is_the_aliased_system_config() {
        assert_eq!(
            apply_l1_to_l2_alias(Address::ZERO),
            address!("0x1111000000000000000000000000000000001111")
        );
        // Addition wraps modulo 2^160, matching `AddressAliasHelper`.
        assert_eq!(
            apply_l1_to_l2_alias(address!("0xffffffffffffffffffffffffffffffffffffffff")),
            address!("0x1111000000000000000000000000000000001110")
        );
        assert_eq!(
            authorized_config_caller(XLAYER_DEVNET_CHAIN_ID),
            apply_l1_to_l2_alias(XLAYER_DEVNET_SYSTEM_CONFIG)
        );
        let expected_alias = address!("0x4c95de1aa65538b797008b661e2ba7fe5329c2a7");
        assert_eq!(xlayer_system_config(XLAYER_TESTNET_CHAIN_ID), XLAYER_TESTNET_SYSTEM_CONFIG);
        assert_eq!(authorized_config_caller(XLAYER_TESTNET_CHAIN_ID), expected_alias);
        assert_eq!(xlayer_system_config(XLAYER_MAINNET_CHAIN_ID), XLAYER_MAINNET_SYSTEM_CONFIG);
        assert_eq!(authorized_config_caller(XLAYER_MAINNET_CHAIN_ID), expected_alias);
        assert_eq!(authorized_config_caller(10), Address::ZERO);
    }

    #[test]
    fn empty_state_is_disabled() {
        let snapshot = read_config_snapshot(&mut InMemoryDB::default(), U256::from(100)).unwrap();
        assert_eq!(snapshot, XLayerConfigSnapshot::default());
        for bit in 0..8 {
            assert_eq!(snapshot.feature_enabled(bit), (false, &[][..]));
        }
    }

    #[test]
    fn feature_enabled_uses_normalized_snapshot_flags() {
        let legacy = XLayerConfigSnapshot {
            feature_flags: legacy_feature_flags(XLAYER_TESTNET_CHAIN_ID),
            ..Default::default()
        };
        assert!(!legacy.feature_enabled(FEATURE_CONFIG_ENABLED).0);
        assert!(legacy.feature_enabled(FEATURE_ML_DSA).0);
        assert!(legacy.feature_enabled(FEATURE_SLH_DSA).0);
        assert!(!legacy.feature_enabled(FEATURE_EOA_SIGN_POLICY).0);

        let configured = XLayerConfigSnapshot {
            feature_flags: flags(&[
                FEATURE_CONFIG_ENABLED,
                FEATURE_ML_DSA,
                FEATURE_EOA_SIGN_POLICY,
            ]),
            feature_configs: vec![FeatureConfig {
                id: FEATURE_EOA_SIGN_POLICY,
                config_values: vec![B256::repeat_byte(0x42)],
            }],
            effective_block: U256::from(1),
        };
        assert!(configured.feature_enabled(FEATURE_ML_DSA).0);
        assert_eq!(
            configured.feature_enabled(FEATURE_EOA_SIGN_POLICY),
            (true, &[B256::repeat_byte(0x42)][..])
        );
        assert!(!configured.feature_enabled(FEATURE_SLH_DSA).0);
    }

    #[test]
    fn unsupported_feature_ids_are_not_exposed() {
        let snapshot = XLayerConfigSnapshot {
            feature_flags: flags(&[FEATURE_CONFIG_ENABLED, MAX_FEATURE_ID, MAX_FEATURE_ID + 1]),
            ..Default::default()
        };
        assert!(snapshot.feature_enabled(MAX_FEATURE_ID).0);
        assert!(!snapshot.feature_enabled(MAX_FEATURE_ID + 1).0);
        assert!(!snapshot.feature_enabled(MAX_FEATURE_BITS - 1).0);
    }

    #[test]
    fn first_update_writes_chain_baseline_from_next_block() {
        for (chain_id, baseline) in [
            (XLAYER_TESTNET_CHAIN_ID, XLAYER_TESTNET_BASELINE_FLAGS),
            (XLAYER_MAINNET_CHAIN_ID, XLAYER_MAINNET_BASELINE_FLAGS),
        ] {
            let c1 = record(flags(&[FEATURE_CONFIG_ENABLED, FEATURE_EOA_SIGN_POLICY]), 110);
            let state = XLayerConfigState::default()
                .apply_update(chain_id, U256::from(100), c1.clone())
                .unwrap();
            assert_eq!(state.old_config, record(baseline, 101));
            assert_eq!(state.new_config, c1);

            assert_eq!(state.snapshot_at(U256::from(100)), XLayerConfigSnapshot::default());
            for block in [101, 109] {
                assert_eq!(state.snapshot_at(U256::from(block)).feature_flags, baseline);
            }
            assert_eq!(state.snapshot_at(U256::from(110)).feature_flags, c1.feature_flags);
            assert_eq!(state.pending_record(U256::from(109)), Some(&c1));
            assert_eq!(state.pending_record(U256::from(110)), None);
        }
    }

    #[test]
    fn first_update_effective_next_block_uses_new_record() {
        let c1 = record(flags(&[FEATURE_CONFIG_ENABLED]), 101);
        let state = XLayerConfigState::default()
            .apply_update(XLAYER_TESTNET_CHAIN_ID, U256::from(100), c1.clone())
            .unwrap();
        assert_eq!(state.snapshot_at(U256::from(101)), XLayerConfigSnapshot::from(c1));
    }

    #[test]
    fn pending_update_overwrites_new_and_keeps_old() {
        let state = XLayerConfigState {
            old_config: record(XLAYER_TESTNET_BASELINE_FLAGS, 101),
            new_config: record(flags(&[FEATURE_CONFIG_ENABLED]), 110),
        };
        let c2 = record(flags(&[FEATURE_CONFIG_ENABLED, FEATURE_ML_DSA]), 105);
        let next =
            state.apply_update(XLAYER_TESTNET_CHAIN_ID, U256::from(103), c2.clone()).unwrap();
        assert_eq!(next.old_config, state.old_config);
        assert_eq!(next.new_config, c2);
    }

    #[test]
    fn effective_update_promotes_new_to_old() {
        let c1 = record(flags(&[FEATURE_CONFIG_ENABLED, FEATURE_ML_DSA]), 110);
        let state = XLayerConfigState {
            old_config: record(XLAYER_TESTNET_BASELINE_FLAGS, 101),
            new_config: c1.clone(),
        };
        let c2 = record(flags(&[FEATURE_CONFIG_ENABLED]), 120);
        let next =
            state.apply_update(XLAYER_TESTNET_CHAIN_ID, U256::from(115), c2.clone()).unwrap();
        assert_eq!(next.old_config, c1);
        assert_eq!(next.new_config, c2);
        for block in [115, 119] {
            assert_eq!(next.snapshot_at(U256::from(block)).feature_flags, c1.feature_flags);
        }
        assert_eq!(next.snapshot_at(U256::from(120)).feature_flags, c2.feature_flags);
    }

    #[test]
    fn invalid_updates_are_rejected() {
        let state = XLayerConfigState::default();
        let block = U256::from(100);
        let reject = |incoming| state.apply_update(XLAYER_TESTNET_CHAIN_ID, block, incoming);

        assert_eq!(reject(record(U256::ZERO, 0)), Err(SetConfigError::ZeroEffectiveBlock));
        assert_eq!(reject(record(U256::ZERO, 100)), Err(SetConfigError::EffectiveBlockNotInFuture));
        assert_eq!(reject(record(U256::ZERO, 99)), Err(SetConfigError::EffectiveBlockNotInFuture));

        assert_eq!(
            reject(record(flags(&[FEATURE_CONFIG_ENABLED, MAX_FEATURE_ID + 1]), 101)),
            Err(SetConfigError::FeatureIdOutOfRange)
        );
        let with_configs =
            |feature_configs| ConfigRecord { feature_configs, ..record(U256::ZERO, 101) };
        assert_eq!(
            reject(with_configs(vec![FeatureConfig {
                id: MAX_FEATURE_ID + 1,
                config_values: Vec::new(),
            }])),
            Err(SetConfigError::FeatureIdOutOfRange)
        );
        assert_eq!(
            reject(with_configs(vec![FeatureConfig::default(), FeatureConfig::default()])),
            Err(SetConfigError::DuplicateFeatureId)
        );
        assert_eq!(
            reject(with_configs(vec![FeatureConfig {
                id: 5,
                config_values: vec![B256::ZERO; MAX_FEATURE_VALUES + 1],
            }])),
            Err(SetConfigError::TooManyFeatureValues)
        );
    }

    #[test]
    fn reads_both_records_and_selects_by_block() {
        let mut db = InMemoryDB::default();
        let policy = Address::repeat_byte(0x42).into_word();
        let old = record(XLAYER_TESTNET_BASELINE_FLAGS, 101);
        let new = ConfigRecord {
            feature_configs: vec![FeatureConfig {
                id: FEATURE_EOA_SIGN_POLICY,
                config_values: vec![policy],
            }],
            ..record(flags(&[FEATURE_CONFIG_ENABLED, FEATURE_EOA_SIGN_POLICY]), 110)
        };
        write_record(&mut db, RecordSlots::old_config(), &old);
        write_record(&mut db, RecordSlots::new_config(), &new);

        let state = read_config_state(&mut db).unwrap();
        assert_eq!(state, XLayerConfigState { old_config: old, new_config: new });

        assert_eq!(read_config_snapshot(&mut db, U256::from(100)).unwrap(), Default::default());
        let baseline = read_config_snapshot(&mut db, U256::from(105)).unwrap();
        assert!(baseline.feature_enabled(FEATURE_ML_DSA).0);
        assert!(!baseline.feature_enabled(FEATURE_EOA_SIGN_POLICY).0);
        let current = read_config_snapshot(&mut db, U256::from(110)).unwrap();
        assert!(!current.feature_enabled(FEATURE_ML_DSA).0);
        assert_eq!(current.feature_enabled(FEATURE_EOA_SIGN_POLICY), (true, &[policy][..]));
    }

    #[test]
    fn malformed_stored_configs_fail_closed() {
        let mut db = InMemoryDB::default();
        let slots = RecordSlots::new_config();
        db.insert_account_storage(XLAYER_CONFIG_STATE, slots.effective_block, U256::from(1))
            .unwrap();
        db.insert_account_storage(XLAYER_CONFIG_STATE, slots.config_word_count, U256::from(1))
            .unwrap();
        db.insert_account_storage(XLAYER_CONFIG_STATE, slots.config_data, U256::from(0xdead))
            .unwrap();
        assert!(matches!(
            read_config_snapshot(&mut db, U256::from(1)),
            Err(XLayerConfigReadError::InvalidFeatureData)
        ));

        db.insert_account_storage(XLAYER_CONFIG_STATE, slots.config_word_count, U256::MAX).unwrap();
        assert!(matches!(
            read_config_snapshot(&mut db, U256::from(1)),
            Err(XLayerConfigReadError::InvalidFeatureData)
        ));
    }

    #[test]
    fn unsupported_stored_feature_flags_fail_closed() {
        let mut db = InMemoryDB::default();
        let slots = RecordSlots::new_config();
        db.insert_account_storage(
            XLAYER_CONFIG_STATE,
            slots.feature_flags,
            U256::from(1) << (MAX_FEATURE_ID + 1),
        )
        .unwrap();
        assert!(matches!(
            read_config_snapshot(&mut db, U256::from(1)),
            Err(XLayerConfigReadError::InvalidFeatureData)
        ));
    }

    #[test]
    fn feature_config_encoding_round_trips() {
        let configs = vec![
            FeatureConfig { id: 7, config_values: vec![B256::repeat_byte(7)] },
            FeatureConfig { id: 5, config_values: vec![B256::repeat_byte(5), B256::ZERO] },
        ];
        assert_eq!(decode_feature_configs(&encode_feature_configs(&configs)), Some(configs));
        assert_eq!(encode_feature_configs(&[]), Vec::<U256>::new());
    }

    #[test]
    fn supports_all_current_feature_ids() {
        let feature_flags = (U256::from(1) << (MAX_FEATURE_ID + 1)) - U256::from(1);
        let configs = (0..=MAX_FEATURE_ID)
            .map(|id| FeatureConfig { id, config_values: vec![B256::repeat_byte(id as u8)] })
            .collect::<Vec<_>>();
        assert_eq!(configs.len(), MAX_FEATURE_ID + 1);
        assert_eq!(validate_feature_flags(feature_flags), Ok(()));
        assert_eq!(validate_feature_configs(&configs), Ok(()));
        let encoded = encode_feature_configs(&configs);
        assert_eq!(decode_feature_configs(&encoded), Some(configs));
        assert!(encoded.len() <= MAX_CONFIG_WORDS);
    }

    #[test]
    fn rejects_flags_above_current_max_feature_id() {
        let incoming = record(flags(&[FEATURE_CONFIG_ENABLED, MAX_FEATURE_ID + 1]), 101);
        assert_eq!(
            XLayerConfigState::default().apply_update(
                XLAYER_TESTNET_CHAIN_ID,
                U256::from(100),
                incoming,
            ),
            Err(SetConfigError::FeatureIdOutOfRange)
        );
    }
}
