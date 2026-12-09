//! `XLayer` EOA sign-disable policy.

use crate::{
    api::exec::OpContextTr,
    xlayer_config::{
        FEATURE_ADDRESS_EOA_POLICY_SLOT, FEATURE_EIP7702_AUTHORITY_GUARD, read_feature_address,
    },
};
use revm::{
    context_interface::{
        Cfg, ContextTr, Database, JournalTr, Transaction,
        result::InvalidTransaction,
        transaction::{AuthorizationTr, TransactionType},
    },
    handler::pre_execution::apply_auth_list,
    interpreter::InitialAndFloorGas,
    primitives::{Address, B256, U256, address, b256},
};

/// `XLayer` devnet chain ID.
pub const XLAYER_DEVNET_CHAIN_ID: u64 = 195;
/// `XLayer` testnet chain ID.
pub const XLAYER_TESTNET_CHAIN_ID: u64 = 1952;
/// `XLayer` mainnet chain ID.
pub const XLAYER_MAINNET_CHAIN_ID: u64 = 196;

/// Production predeploy address placeholder.
///
/// Not an approved production predeploy: it is intentionally not wired into
/// [`xlayer_eoa_policy_contract`] for testnet or mainnet until the address is approved.
pub const EOA_POLICY_CONTRACT: Address = address!("0x0000000000000000000000000000000000001000");

/// Devnet predeploy address used by local E2E.
pub const XLAYER_DEVNET_EOA_POLICY_CONTRACT: Address =
    address!("0xdc64a140aa3e981100a9beca4e685f962f0cf6c9");

/// Global policy switch slot.
pub const ENABLED_SLOT: B256 =
    b256!("0xbbd2bb1ae25990e553c061dfce2f6dfe75631151a9cc73564ed5dc376e51ab2b");
/// Per-account EOA sign-disable slot.
pub const EOA_SIGN_DISABLED_SLOT: B256 =
    b256!("0x4cddc5d73c4f329acdcdb5e7ffc23a678b9d3cf0acbabfb935156bf9d8dd9b06");
/// Transaction-scoped ecrecover override slot.
pub const ECRECOVER_TX_SCOPE: B256 =
    b256!("0x3142e8c6be93a73da380ca9dceea492c92eac451c61c19026656f6b111fc925c");

/// Returns the policy predeploy for chains where the policy is active.
///
/// Only the devnet is active. Testnet and mainnet return `None` (baseline behavior, no extra
/// state reads) until a production predeploy address is approved.
pub const fn xlayer_eoa_policy_contract(chain_id: u64) -> Option<Address> {
    match chain_id {
        XLAYER_DEVNET_CHAIN_ID => Some(XLAYER_DEVNET_EOA_POLICY_CONTRACT),
        _ => None,
    }
}

const fn storage_key(slot: B256) -> U256 {
    U256::from_be_bytes(slot.0)
}

fn address_mapping_key(account: Address, slot: B256) -> B256 {
    let mut encoded = [0u8; 64];
    encoded[12..32].copy_from_slice(account.as_slice());
    encoded[32..].copy_from_slice(slot.as_slice());
    revm::primitives::keccak256(encoded)
}

/// Solidity `keccak256(abi.encode(account, EOA_SIGN_DISABLED_SLOT))`.
pub fn eoa_sign_disabled_key(account: Address) -> B256 {
    address_mapping_key(account, EOA_SIGN_DISABLED_SLOT)
}

/// Solidity `keccak256(abi.encode(caller, ECRECOVER_TX_SCOPE))`.
pub fn ecrecover_tx_key(caller: Address) -> B256 {
    address_mapping_key(caller, ECRECOVER_TX_SCOPE)
}

/// Returns whether the `XLayer` policy global switch is enabled.
pub fn policy_enabled<J, E>(journal: &mut J, chain_id: u64) -> Result<bool, E>
where
    J: JournalTr,
    E: From<InvalidTransaction> + From<<J::Database as Database>::Error>,
{
    let Some(policy) = xlayer_eoa_policy_contract(chain_id) else { return Ok(false) };
    policy_enabled_at(journal, policy)
}

/// Returns whether the supplied policy contract has its global switch enabled.
pub fn policy_enabled_at<J, E>(journal: &mut J, policy: Address) -> Result<bool, E>
where
    J: JournalTr,
    E: From<InvalidTransaction> + From<<J::Database as Database>::Error>,
{
    let _ = journal.load_account(policy)?;
    Ok(journal.sload(policy, storage_key(ENABLED_SLOT))?.data == U256::from(1))
}

/// Returns whether `account` has EOA signing disabled.
pub fn eoa_sign_disabled<J, E>(journal: &mut J, chain_id: u64, account: Address) -> Result<bool, E>
where
    J: JournalTr,
    E: From<InvalidTransaction> + From<<J::Database as Database>::Error>,
{
    let Some(policy) = xlayer_eoa_policy_contract(chain_id) else { return Ok(false) };
    eoa_sign_disabled_at(journal, policy, account)
}

/// Returns whether `account` is disabled by the supplied policy contract.
pub fn eoa_sign_disabled_at<J, E>(
    journal: &mut J,
    policy: Address,
    account: Address,
) -> Result<bool, E>
where
    J: JournalTr,
    E: From<InvalidTransaction> + From<<J::Database as Database>::Error>,
{
    if !policy_enabled_at::<J, E>(journal, policy)? {
        return Ok(false);
    }
    Ok(journal.sload(policy, storage_key(eoa_sign_disabled_key(account)))?.data == U256::from(1))
}

fn reject_if_authority_disabled<J, E>(
    journal: &mut J,
    policy: Address,
    authority: Address,
) -> Result<(), E>
where
    J: JournalTr,
    E: From<InvalidTransaction> + From<<J::Database as Database>::Error>,
{
    if eoa_sign_disabled_at::<J, E>(journal, policy, authority)? {
        return Err(InvalidTransaction::Str("eoa authorization signer disabled".into()).into());
    }
    Ok(())
}

/// Applies EIP-7702 authorizations after rejecting sign-disabled authorities.
pub fn apply_xlayer_eip7702_auth_list<CTX, ERROR>(
    context: &mut CTX,
    init_and_floor_gas: &mut InitialAndFloorGas,
) -> Result<u64, ERROR>
where
    CTX: OpContextTr,
    ERROR: From<InvalidTransaction> + From<<CTX::Db as Database>::Error>,
{
    let chain_id = context.cfg().chain_id();
    let is_eip8037 = context.cfg().is_amsterdam_eip8037_enabled();
    let config = context.chain().xlayer_config.clone();
    let (tx, journal) = context.tx_journal_mut();

    if tx.tx_type() != TransactionType::Eip7702 {
        return Ok(0);
    }

    let policy = match config.as_ref() {
        Some(config) if config.config_enabled() => {
            if config.feature_enabled(FEATURE_EIP7702_AUTHORITY_GUARD) {
                Some(read_feature_address(journal.db_mut(), FEATURE_ADDRESS_EOA_POLICY_SLOT)?)
            } else {
                None
            }
        }
        _ => xlayer_eoa_policy_contract(chain_id),
    };

    if let Some(policy) = policy.filter(|address| !address.is_zero()) {
        for authorization in tx.authorization_list() {
            let Some(authority) = authorization.authority() else { continue };
            reject_if_authority_disabled::<_, ERROR>(journal, policy, authority)?;
        }
    }

    let (refunded_accounts, refunded_bytecodes) =
        apply_auth_list::<_, ERROR>(chain_id, tx.authorization_list(), journal)?;

    let params = context.cfg().gas_params();
    if is_eip8037 {
        init_and_floor_gas.state_refund +=
            params.tx_eip7702_state_refund(refunded_accounts, refunded_bytecodes);
    }

    Ok(params.tx_eip7702_auth_refund_regular().saturating_mul(refunded_accounts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::convert::Infallible;

    #[derive(Debug)]
    struct TestError;

    impl From<InvalidTransaction> for TestError {
        fn from(_: InvalidTransaction) -> Self {
            Self
        }
    }

    impl From<Infallible> for TestError {
        fn from(_: Infallible) -> Self {
            Self
        }
    }

    #[test]
    fn policy_is_xlayer_only() {
        assert_eq!(xlayer_eoa_policy_contract(195), Some(XLAYER_DEVNET_EOA_POLICY_CONTRACT));
        assert_eq!(xlayer_eoa_policy_contract(XLAYER_TESTNET_CHAIN_ID), None);
        assert_eq!(xlayer_eoa_policy_contract(XLAYER_MAINNET_CHAIN_ID), None);
        assert_eq!(xlayer_eoa_policy_contract(1), None);
    }

    #[test]
    fn mapping_keys_match_solidity_abi_encoding() {
        let account = address!("0x70997970C51812dc3A010C7d01b50e0d17dc79C8");
        assert_eq!(
            eoa_sign_disabled_key(account),
            b256!("0x02850c7d634388c98f40e35ca895220db19039290481b23c4787c81fff5e70d0")
        );
        assert_eq!(
            ecrecover_tx_key(account),
            b256!("0xa1fbf6952eac2b862f19b6e84882482dc7f3235425934ac0907de2a2b26ff0cc")
        );
    }

    #[test]
    fn disabled_authority_fails_closed() {
        let authority = address!("0x70997970C51812dc3A010C7d01b50e0d17dc79C8");
        let mut db = revm::database::InMemoryDB::default();
        db.insert_account_storage(
            XLAYER_DEVNET_EOA_POLICY_CONTRACT,
            storage_key(ENABLED_SLOT),
            U256::from(1),
        )
        .unwrap();
        db.insert_account_storage(
            XLAYER_DEVNET_EOA_POLICY_CONTRACT,
            storage_key(eoa_sign_disabled_key(authority)),
            U256::from(1),
        )
        .unwrap();
        let mut journal: revm::Journal<_, revm::JournalEntry> = revm::Journal::new(db);

        assert!(
            reject_if_authority_disabled::<_, TestError>(
                &mut journal,
                XLAYER_DEVNET_EOA_POLICY_CONTRACT,
                authority,
            )
            .is_err()
        );
    }
}
