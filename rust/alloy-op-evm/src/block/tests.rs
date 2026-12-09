use alloc::{string::ToString, vec};
use alloy_consensus::{Sealable, Sealed, SignableTransaction, TxLegacy, transaction::Recovered};
use alloy_eips::{Encodable2718, eip2718::WithEncoded};
use alloy_evm::{EvmEnv, ToTxEnv};
use alloy_hardforks::ForkCondition;
use alloy_op_hardforks::{OpHardfork, OpHardforks};
use alloy_primitives::{Address, B256, Bytes, Signature, TxKind, U256, keccak256, uint};
use op_alloy::consensus::{
    OpTxEnvelope, PostExecPayload, SDMGasEntry, TxDeposit, build_post_exec_tx,
};
use op_revm::{
    L1BlockInfo, OpBuilder, OpSpecId, OpTransaction,
    constants::{
        BASE_FEE_SCALAR_OFFSET, ECOTONE_L1_BLOB_BASE_FEE_SLOT, ECOTONE_L1_FEE_SCALARS_SLOT,
        L1_BASE_FEE_SLOT, L1_BLOCK_CONTRACT, L1_FEE_RECIPIENT, OPERATOR_FEE_SCALARS_SLOT,
    },
};
use revm::{
    Context, MainContext,
    context::{BlockEnv, CfgEnv},
    context_interface::ContextTr,
    database::{CacheDB, EmptyDB, InMemoryDB, State},
    inspector::{JournalExt, NoOpInspector},
    interpreter::{CallInputs, CallOutcome, CreateInputs, CreateOutcome, Interpreter},
    primitives::HashMap,
    state::{Account, AccountInfo, Bytecode, EvmState},
};

use crate::{
    OpEvm,
    post_exec::{
        PostExecExecutedTx, PostExecRefundInspector, PostExecTxContext, RevertToCheckpointError,
    },
};

use super::*;

/// Wraps a `TxLegacy` in an `OpTxEnvelope::Legacy` recovered with a zero signer.
fn recovered_legacy(tx: TxLegacy) -> Recovered<OpTxEnvelope> {
    recovered_legacy_from(Address::ZERO, tx)
}

/// Wraps a `TxLegacy` in an `OpTxEnvelope::Legacy` recovered with the given signer.
fn recovered_legacy_from(sender: Address, tx: TxLegacy) -> Recovered<OpTxEnvelope> {
    Recovered::new_unchecked(
        OpTxEnvelope::Legacy(tx.into_signed(Signature::new(
            Default::default(),
            Default::default(),
            Default::default(),
        ))),
        sender,
    )
}

const BLACKLIST_IT_CONTRACT: Address = Address::repeat_byte(0x77);
const BLACKLIST_IT_CALLER: Address = Address::repeat_byte(0x11);
const BLACKLIST_IT_TARGET: Address = Address::repeat_byte(0x22);
const BLACKLIST_IT_SOURCE: B256 = B256::repeat_byte(0x42);
const BLACKLIST_IT_GAS_LIMIT: u64 = 100_000;
const BLACKLIST_RETURN_TRUE: &[u8] = &[0x60, 0x01, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xf3];
const BLACKLIST_RETURN_FALSE: &[u8] = &[0x60, 0x00, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xf3];
const BLACKLIST_REVERT: &[u8] = &[0x60, 0x00, 0x60, 0x00, 0xfd];
const BLACKLIST_PAYLOAD_SSTORE: &[u8] =
    &[0x60, 0x01, 0x60, 0x00, 0x55, 0x60, 0x00, 0x60, 0x00, 0xa0, 0x00];
const BLACKLIST_SSTORE_AND_RETURN_TRUE: &[u8] = &[
    0x60, 0x01, 0x60, 0x00, 0x55, 0x60, 0x00, 0x60, 0x00, 0xa0, 0x60, 0x01, 0x60, 0x00, 0x52, 0x60,
    0x20, 0x60, 0x00, 0xf3,
];
const GASLESS_ALLOW_HIGH: &[u8] = &[
    0x60, 0x01, 0x60, 0x00, 0x52, 0x62, 0xff, 0xff, 0xff, 0x60, 0x20, 0x52, 0x60, 0x40, 0x60, 0x00,
    0xf3,
];
// If called by the EIP-4788 system address, returns storage slot 0 as an ABI bool. Otherwise an
// empty-calldata call sets slot 0 to one and a non-empty-calldata call clears it.
const STATEFUL_BLACKLIST: &[u8] = &[
    0x33, 0x73, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0x14, 0x60, 0x2c, 0x57, 0x36, 0x15, 0x60, 0x25, 0x57, 0x60,
    0x00, 0x60, 0x00, 0x55, 0x00, 0x5b, 0x60, 0x01, 0x60, 0x00, 0x55, 0x00, 0x5b, 0x60, 0x00, 0x54,
    0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xf3,
];

fn recovered_blacklist_deposit() -> Recovered<OpTxEnvelope> {
    recovered_deposit_from(BLACKLIST_IT_CALLER, BLACKLIST_IT_SOURCE)
}

fn recovered_deposit_from(from: Address, source_hash: B256) -> Recovered<OpTxEnvelope> {
    recovered_deposit_with_system_flag(from, source_hash, false)
}

fn recovered_deposit_with_system_flag(
    from: Address,
    source_hash: B256,
    is_system_transaction: bool,
) -> Recovered<OpTxEnvelope> {
    Recovered::new_unchecked(
        TxDeposit {
            source_hash,
            from,
            to: TxKind::Call(BLACKLIST_IT_TARGET),
            mint: U256::from(10),
            gas_limit: BLACKLIST_IT_GAS_LIMIT,
            is_system_transaction,
            ..Default::default()
        }
        .into(),
        from,
    )
}

fn insert_test_code(db: &mut State<InMemoryDB>, address: Address, raw_code: &'static [u8]) {
    let code = Bytecode::new_raw(Bytes::from_static(raw_code));
    db.insert_account(
        address,
        AccountInfo { code_hash: code.hash_slow(), code: Some(code), ..Default::default() },
    );
}

fn build_blacklist_executor<'a>(
    db: &'a mut State<InMemoryDB>,
    receipt_builder: &'a OpAlloyReceiptBuilder,
    hardforks: &'a OpChainHardforks,
    query_code: &'static [u8],
) -> JovianTestExecutor<'a> {
    insert_test_code(db, BLACKLIST_IT_CONTRACT, query_code);
    insert_test_code(db, BLACKLIST_IT_TARGET, BLACKLIST_PAYLOAD_SSTORE);
    let mut executor = build_executor(
        db,
        receipt_builder,
        hardforks,
        1_000_000,
        JOVIAN_TIMESTAMP,
        None,
        0,
        Address::ZERO,
        Inspect::Enabled,
    );
    executor.evm.set_test_blacklist_contract(TxBlacklistContract::new(BLACKLIST_IT_CONTRACT));
    executor
}

fn build_stateful_blacklist_executor<'a>(
    db: &'a mut State<InMemoryDB>,
    receipt_builder: &'a OpAlloyReceiptBuilder,
    hardforks: &'a OpChainHardforks,
    initial_blacklisted: bool,
) -> JovianTestExecutor<'a> {
    insert_stateful_blacklist(db, initial_blacklisted);
    insert_test_code(db, BLACKLIST_IT_TARGET, BLACKLIST_PAYLOAD_SSTORE);
    let mut executor = build_executor(
        db,
        receipt_builder,
        hardforks,
        1_000_000,
        JOVIAN_TIMESTAMP,
        None,
        0,
        Address::ZERO,
        Inspect::Enabled,
    );
    executor.evm.set_test_blacklist_contract(TxBlacklistContract::new(BLACKLIST_IT_CONTRACT));
    executor
}

fn insert_stateful_blacklist(db: &mut State<InMemoryDB>, initial_blacklisted: bool) {
    let code = Bytecode::new_raw(Bytes::from_static(STATEFUL_BLACKLIST));
    db.insert_account_with_storage(
        BLACKLIST_IT_CONTRACT,
        AccountInfo { code_hash: code.hash_slow(), code: Some(code), ..Default::default() },
        HashMap::from_iter([(
            U256::ZERO,
            if initial_blacklisted { U256::from(1) } else { U256::ZERO },
        )]),
    );
}

fn assert_bypass_matches_baseline(tx: &Recovered<OpTxEnvelope>) {
    let mut feature_fixture = JovianExecutorFixture::default();
    let mut feature = build_stateful_blacklist_executor(
        &mut feature_fixture.db,
        &feature_fixture.receipt_builder,
        &feature_fixture.op_chain_hardforks,
        true,
    );
    let feature_gas = feature.execute_transaction(tx).expect("feature bypass executes");

    let mut baseline_fixture = JovianExecutorFixture::default();
    insert_stateful_blacklist(&mut baseline_fixture.db, true);
    insert_test_code(&mut baseline_fixture.db, BLACKLIST_IT_TARGET, BLACKLIST_PAYLOAD_SSTORE);
    let mut baseline = build_executor(
        &mut baseline_fixture.db,
        &baseline_fixture.receipt_builder,
        &baseline_fixture.op_chain_hardforks,
        1_000_000,
        JOVIAN_TIMESTAMP,
        None,
        0,
        Address::ZERO,
        Inspect::Enabled,
    );
    let baseline_gas = baseline.execute_transaction(tx).expect("baseline bypass executes");

    assert_eq!(feature.receipts, baseline.receipts);
    assert_eq!(feature_gas.tx_gas_used(), baseline_gas.tx_gas_used());
    assert_eq!(feature.gas_used, baseline.gas_used);
    assert_eq!(feature.evm_gas_used, baseline.evm_gas_used);
    assert_eq!(feature.da_footprint_used, baseline.da_footprint_used);
    assert_eq!(feature.refund_events_by_tx, baseline.refund_events_by_tx);
    assert_eq!(feature.evm.db().bundle_state, baseline.evm.db().bundle_state);
    assert_eq!(
        revm::Database::storage(feature.evm.db_mut(), BLACKLIST_IT_CONTRACT, U256::ZERO).unwrap(),
        U256::from(1),
        "bypassed deposits must not execute the query contract"
    );
}

fn blacklist_update(nonce: u64, add: bool) -> Recovered<OpTxEnvelope> {
    recovered_legacy(TxLegacy {
        nonce,
        gas_limit: 100_000,
        to: TxKind::Call(BLACKLIST_IT_CONTRACT),
        input: if add { Bytes::new() } else { Bytes::from_static(&[1]) },
        ..Default::default()
    })
}

#[test]
fn it_blacklisted_deposit_receipt_and_hash() {
    let mut fixture = JovianExecutorFixture::default();
    let tx = recovered_blacklist_deposit();
    let hash_before = tx.tx().trie_hash();
    let encoded_before: Bytes = tx.encoded_2718().into();
    let tx = WithEncoded::new(encoded_before.clone(), tx);
    let mut executor = build_blacklist_executor(
        &mut fixture.db,
        &fixture.receipt_builder,
        &fixture.op_chain_hardforks,
        BLACKLIST_RETURN_TRUE,
    );

    let gas = executor.execute_transaction(&tx).expect("failed deposits remain includable");
    assert_eq!(gas.tx_gas_used(), BLACKLIST_IT_GAS_LIMIT);
    assert_eq!(tx.value().tx().trie_hash(), hash_before);
    assert_eq!(tx.encoded_bytes(), &encoded_before);
    assert_eq!(alloy_primitives::keccak256(tx.encoded_bytes()), hash_before);
    assert_eq!(executor.receipts.len(), 1);
    assert!(!executor.receipts[0].status());
    assert!(executor.receipts[0].logs().is_empty());
    assert_eq!(executor.receipts[0].cumulative_gas_used(), BLACKLIST_IT_GAS_LIMIT);
    assert_eq!(
        revm::Database::storage(executor.evm.db_mut(), BLACKLIST_IT_TARGET, U256::ZERO).unwrap(),
        U256::ZERO,
        "blacklisted payload must not execute"
    );
    let caller = revm::Database::basic(executor.evm.db_mut(), BLACKLIST_IT_CALLER)
        .unwrap()
        .expect("failed deposit persists caller");
    assert_eq!(caller.balance, U256::from(10));
    assert_eq!(caller.nonce, 1);

    let expected = op_alloy::consensus::OpReceiptEnvelope::from_parts(
        false,
        BLACKLIST_IT_GAS_LIMIT,
        core::iter::empty::<&alloy_primitives::Log>(),
        op_alloy::consensus::OpTxType::Deposit,
        Some(0),
        Some(1),
    );
    assert_eq!(executor.receipts[0], expected);
    assert_eq!(executor.receipts[0].encoded_2718(), expected.encoded_2718());
    assert_eq!(
        alloy_primitives::keccak256(executor.receipts[0].encoded_2718()),
        alloy_primitives::keccak256(expected.encoded_2718())
    );
}

#[test]
fn it_unblacklisted_deposit_matches_baseline() {
    let tx = recovered_blacklist_deposit();

    let mut feature_fixture = JovianExecutorFixture::default();
    let mut feature = build_blacklist_executor(
        &mut feature_fixture.db,
        &feature_fixture.receipt_builder,
        &feature_fixture.op_chain_hardforks,
        BLACKLIST_RETURN_FALSE,
    );
    let feature_gas = feature.execute_transaction(&tx).expect("feature deposit executes");
    let feature_receipts = feature.receipts.clone();
    let feature_target =
        revm::Database::storage(feature.evm.db_mut(), BLACKLIST_IT_TARGET, U256::ZERO).unwrap();
    let feature_query =
        revm::Database::storage(feature.evm.db_mut(), BLACKLIST_IT_CONTRACT, U256::ZERO).unwrap();
    let feature_caller = revm::Database::basic(feature.evm.db_mut(), BLACKLIST_IT_CALLER).unwrap();

    let mut baseline_fixture = JovianExecutorFixture::default();
    insert_test_code(&mut baseline_fixture.db, BLACKLIST_IT_CONTRACT, BLACKLIST_RETURN_FALSE);
    insert_test_code(&mut baseline_fixture.db, BLACKLIST_IT_TARGET, BLACKLIST_PAYLOAD_SSTORE);
    let mut baseline = build_executor(
        &mut baseline_fixture.db,
        &baseline_fixture.receipt_builder,
        &baseline_fixture.op_chain_hardforks,
        1_000_000,
        JOVIAN_TIMESTAMP,
        None,
        0,
        Address::ZERO,
        Inspect::Enabled,
    );
    let baseline_gas = baseline.execute_transaction(&tx).expect("baseline deposit executes");
    let baseline_target =
        revm::Database::storage(baseline.evm.db_mut(), BLACKLIST_IT_TARGET, U256::ZERO).unwrap();
    let baseline_query =
        revm::Database::storage(baseline.evm.db_mut(), BLACKLIST_IT_CONTRACT, U256::ZERO).unwrap();
    let baseline_caller =
        revm::Database::basic(baseline.evm.db_mut(), BLACKLIST_IT_CALLER).unwrap();

    assert_eq!(feature_receipts, baseline.receipts);
    assert_eq!(feature_gas.tx_gas_used(), baseline_gas.tx_gas_used());
    assert_eq!(feature_target, baseline_target);
    assert_eq!(feature_query, baseline_query);
    assert_eq!(feature_caller, baseline_caller);
    assert_eq!(feature.evm.db().bundle_state, baseline.evm.db().bundle_state);
    assert_eq!(feature.gas_used, baseline.gas_used);
    assert_eq!(feature.evm_gas_used, baseline.evm_gas_used);
    assert_eq!(feature.da_footprint_used, baseline.da_footprint_used);
    assert_eq!(feature.refund_events_by_tx, baseline.refund_events_by_tx);
    assert!(feature_receipts[0].status());
    assert_eq!(feature_receipts[0].logs().len(), 1);
    assert_eq!(feature_target, U256::from(1), "unblacklisted payload must execute");
    assert_eq!(feature_query, U256::ZERO, "read-only query must leave no storage");
}

#[test]
fn it_query_revert_and_malformed_fail_open() {
    for query_code in
        [BLACKLIST_REVERT, &[0x60, 0x01, 0x60, 0x00, 0x53, 0x60, 0x01, 0x60, 0x00, 0xf3][..]]
    {
        let mut fixture = JovianExecutorFixture::default();
        let mut executor = build_blacklist_executor(
            &mut fixture.db,
            &fixture.receipt_builder,
            &fixture.op_chain_hardforks,
            query_code,
        );
        executor
            .execute_transaction(&recovered_blacklist_deposit())
            .expect("query failure is fail-open");
        assert!(executor.receipts[0].status());
        assert_eq!(
            revm::Database::storage(executor.evm.db_mut(), BLACKLIST_IT_TARGET, U256::ZERO)
                .unwrap(),
            U256::from(1)
        );
    }
}

#[test]
fn it_add_then_deposit_intercepts() {
    let mut fixture = JovianExecutorFixture::default();
    let mut executor = build_stateful_blacklist_executor(
        &mut fixture.db,
        &fixture.receipt_builder,
        &fixture.op_chain_hardforks,
        false,
    );
    executor.execute_transaction(&blacklist_update(0, true)).expect("add hash");
    executor
        .execute_transaction(&recovered_blacklist_deposit())
        .expect("deposit remains includable");
    assert!(executor.receipts[0].status());
    assert!(!executor.receipts[1].status());
}

#[test]
fn it_remove_then_deposit_executes() {
    let mut fixture = JovianExecutorFixture::default();
    let mut executor = build_stateful_blacklist_executor(
        &mut fixture.db,
        &fixture.receipt_builder,
        &fixture.op_chain_hardforks,
        true,
    );
    executor.execute_transaction(&blacklist_update(0, false)).expect("remove hash");
    executor.execute_transaction(&recovered_blacklist_deposit()).expect("deposit executes");
    assert!(executor.receipts[0].status());
    assert!(executor.receipts[1].status());
}

#[test]
fn it_deposit_then_later_add_not_retroactive() {
    let mut fixture = JovianExecutorFixture::default();
    let mut executor = build_stateful_blacklist_executor(
        &mut fixture.db,
        &fixture.receipt_builder,
        &fixture.op_chain_hardforks,
        false,
    );
    executor.execute_transaction(&recovered_blacklist_deposit()).expect("deposit executes first");
    executor.execute_transaction(&blacklist_update(0, true)).expect("later add succeeds");
    assert!(executor.receipts[0].status());
    assert!(executor.receipts[1].status());
}

#[test]
fn it_hit_then_normal_tx_isolated() {
    let normal = recovered_legacy(TxLegacy {
        nonce: 0,
        gas_limit: 100_000,
        to: TxKind::Call(BLACKLIST_IT_TARGET),
        ..Default::default()
    });
    let mut side_effect_fixture = JovianExecutorFixture::default();
    let mut side_effect = build_blacklist_executor(
        &mut side_effect_fixture.db,
        &side_effect_fixture.receipt_builder,
        &side_effect_fixture.op_chain_hardforks,
        BLACKLIST_SSTORE_AND_RETURN_TRUE,
    );
    side_effect
        .execute_transaction(&recovered_blacklist_deposit())
        .expect("failed deposit included");
    side_effect.execute_transaction(&normal).expect("following tx executes independently");

    let mut control_fixture = JovianExecutorFixture::default();
    let mut control = build_blacklist_executor(
        &mut control_fixture.db,
        &control_fixture.receipt_builder,
        &control_fixture.op_chain_hardforks,
        BLACKLIST_RETURN_TRUE,
    );
    control
        .execute_transaction(&recovered_blacklist_deposit())
        .expect("control failed deposit included");
    control.execute_transaction(&normal).expect("control following tx executes independently");

    assert_eq!(side_effect.receipts, control.receipts);
    assert_eq!(side_effect.gas_used, control.gas_used);
    assert_eq!(side_effect.evm_gas_used, control.evm_gas_used);
    assert_eq!(side_effect.da_footprint_used, control.da_footprint_used);
    assert_eq!(side_effect.refund_events_by_tx, control.refund_events_by_tx);
    assert_eq!(side_effect.evm.db().bundle_state, control.evm.db().bundle_state);
    assert!(!side_effect.receipts[0].status());
    assert!(side_effect.receipts[1].status());
    assert_eq!(side_effect.receipts[1].logs().len(), 1);
    assert_eq!(
        revm::Database::storage(side_effect.evm.db_mut(), BLACKLIST_IT_TARGET, U256::ZERO).unwrap(),
        U256::from(1)
    );
}

#[test]
fn it_attributes_blacklisted_hash_bypasses() {
    let tx = recovered_deposit_from(
        xlayer_blacklist_contract::L1_ATTRIBUTES_DEPOSITOR,
        BLACKLIST_IT_SOURCE,
    );
    assert_bypass_matches_baseline(&tx);
}

#[test]
fn it_system_deposit_bypasses_without_query() {
    let tx =
        recovered_deposit_with_system_flag(Address::repeat_byte(0x33), BLACKLIST_IT_SOURCE, true);
    assert_bypass_matches_baseline(&tx);
}

#[test]
fn it_query_state_is_never_committed() {
    let mut side_effect_fixture = JovianExecutorFixture::default();
    let mut side_effect = build_blacklist_executor(
        &mut side_effect_fixture.db,
        &side_effect_fixture.receipt_builder,
        &side_effect_fixture.op_chain_hardforks,
        BLACKLIST_SSTORE_AND_RETURN_TRUE,
    );
    let side_effect_gas = side_effect
        .execute_transaction(&recovered_blacklist_deposit())
        .expect("failed deposit included");

    let mut control_fixture = JovianExecutorFixture::default();
    let mut control = build_blacklist_executor(
        &mut control_fixture.db,
        &control_fixture.receipt_builder,
        &control_fixture.op_chain_hardforks,
        BLACKLIST_RETURN_TRUE,
    );
    let control_gas = control
        .execute_transaction(&recovered_blacklist_deposit())
        .expect("control deposit included");

    assert_eq!(side_effect.receipts, control.receipts);
    assert_eq!(side_effect_gas.tx_gas_used(), control_gas.tx_gas_used());
    assert_eq!(side_effect.gas_used, control.gas_used);
    assert_eq!(side_effect.evm_gas_used, control.evm_gas_used);
    assert_eq!(side_effect.da_footprint_used, control.da_footprint_used);
    assert_eq!(side_effect.refund_events_by_tx, control.refund_events_by_tx);
    assert_eq!(side_effect.evm.db().bundle_state, control.evm.db().bundle_state);
    assert!(!side_effect.receipts[0].status());
    assert!(side_effect.receipts[0].logs().is_empty());
    assert_eq!(side_effect.receipts[0].cumulative_gas_used(), BLACKLIST_IT_GAS_LIMIT);
    assert_eq!(
        revm::Database::storage(side_effect.evm.db_mut(), BLACKLIST_IT_CONTRACT, U256::ZERO)
            .unwrap(),
        U256::ZERO
    );
}

#[test]
fn it_hit_then_gasless_tx_isolated() {
    let gasless = recovered_legacy(TxLegacy {
        nonce: 0,
        gas_limit: 100_000,
        gas_price: 0,
        to: TxKind::Call(BLACKLIST_IT_TARGET),
        ..Default::default()
    });
    let mut side_effect_fixture = JovianExecutorFixture::default();
    insert_test_code(
        &mut side_effect_fixture.db,
        XLAYER_DEVNET_GASLESS_CONTRACT,
        GASLESS_ALLOW_HIGH,
    );
    let mut side_effect = build_blacklist_executor(
        &mut side_effect_fixture.db,
        &side_effect_fixture.receipt_builder,
        &side_effect_fixture.op_chain_hardforks,
        BLACKLIST_SSTORE_AND_RETURN_TRUE,
    )
    .with_gasless_contract(Some(GaslessContract::new(XLAYER_DEVNET_GASLESS_CONTRACT)));
    side_effect
        .execute_transaction(&recovered_blacklist_deposit())
        .expect("failed deposit included");
    side_effect.execute_transaction(&gasless).expect("following gasless tx executes");

    let mut control_fixture = JovianExecutorFixture::default();
    insert_test_code(&mut control_fixture.db, XLAYER_DEVNET_GASLESS_CONTRACT, GASLESS_ALLOW_HIGH);
    let mut control = build_blacklist_executor(
        &mut control_fixture.db,
        &control_fixture.receipt_builder,
        &control_fixture.op_chain_hardforks,
        BLACKLIST_RETURN_TRUE,
    )
    .with_gasless_contract(Some(GaslessContract::new(XLAYER_DEVNET_GASLESS_CONTRACT)));
    control
        .execute_transaction(&recovered_blacklist_deposit())
        .expect("control failed deposit included");
    control.execute_transaction(&gasless).expect("control gasless tx executes");

    assert_eq!(side_effect.receipts, control.receipts);
    assert_eq!(side_effect.gas_used, control.gas_used);
    assert_eq!(side_effect.evm_gas_used, control.evm_gas_used);
    assert_eq!(side_effect.da_footprint_used, control.da_footprint_used);
    assert_eq!(side_effect.refund_events_by_tx, control.refund_events_by_tx);
    assert_eq!(side_effect.evm.db().bundle_state, control.evm.db().bundle_state);
    assert!(!side_effect.receipts[0].status());
    assert!(side_effect.receipts[1].status());
    assert_eq!(side_effect.receipts[1].logs().len(), 1);
    assert_eq!(
        revm::Database::storage(side_effect.evm.db_mut(), BLACKLIST_IT_TARGET, U256::ZERO).unwrap(),
        U256::from(1)
    );
}

#[test]
fn it_hit_does_not_leak_post_exec_tracking() {
    let normal = recovered_legacy(TxLegacy {
        nonce: 0,
        gas_limit: 100_000,
        to: TxKind::Call(BLACKLIST_IT_TARGET),
        ..Default::default()
    });
    let mut side_effect_fixture = JovianExecutorFixture::default();
    let mut side_effect = build_blacklist_executor(
        &mut side_effect_fixture.db,
        &side_effect_fixture.receipt_builder,
        &side_effect_fixture.op_chain_hardforks,
        BLACKLIST_SSTORE_AND_RETURN_TRUE,
    );
    side_effect.set_post_exec_mode(PostExecMode::Produce);
    side_effect
        .execute_transaction(&recovered_blacklist_deposit())
        .expect("failed deposit included");
    side_effect.execute_transaction(&normal).expect("following tracked tx executes");

    let mut control_fixture = JovianExecutorFixture::default();
    let mut control = build_blacklist_executor(
        &mut control_fixture.db,
        &control_fixture.receipt_builder,
        &control_fixture.op_chain_hardforks,
        BLACKLIST_RETURN_TRUE,
    );
    control.set_post_exec_mode(PostExecMode::Produce);
    control
        .execute_transaction(&recovered_blacklist_deposit())
        .expect("control failed deposit included");
    control.execute_transaction(&normal).expect("control tracked tx executes");

    assert_eq!(side_effect.receipts, control.receipts);
    assert_eq!(side_effect.gas_used, control.gas_used);
    assert_eq!(side_effect.evm_gas_used, control.evm_gas_used);
    assert_eq!(side_effect.da_footprint_used, control.da_footprint_used);
    assert_eq!(side_effect.refund_events_by_tx, control.refund_events_by_tx);
    assert_eq!(side_effect.evm.db().bundle_state, control.evm.db().bundle_state);
    assert!(!side_effect.receipts[0].status());
    assert!(side_effect.receipts[1].status());
    assert_eq!(side_effect.refund_events_by_tx.len(), 2);
}

#[test]
fn test_with_encoded() {
    let executor_factory = OpBlockExecutorFactory::new(
        OpAlloyReceiptBuilder::default(),
        hardforks(OpHardfork::Regolith, &[]),
        OpEvmFactory::<crate::OpTx>::default(),
    );
    let mut db = State::builder().with_database(CacheDB::<EmptyDB>::default()).build();
    let evm = executor_factory.evm_factory.create_evm(&mut db, EvmEnv::default());
    let mut executor = executor_factory.create_executor(evm, OpBlockExecutionCtx::default());
    let tx = recovered_legacy(TxLegacy::default());
    let tx_with_encoded = WithEncoded::new(tx.encoded_2718().into(), tx.clone());

    // make sure we can use both `WithEncoded` and transaction itself as inputs.
    let _ = executor.execute_transaction(&tx);
    let _ = executor.execute_transaction(&tx_with_encoded);
}

fn prepare_jovian_db(da_footprint_gas_scalar: u16) -> State<InMemoryDB> {
    const L1_BASE_FEE: U256 = uint!(1_U256);
    const L1_BLOB_BASE_FEE: U256 = uint!(2_U256);
    const L1_BASE_FEE_SCALAR: u64 = 3;
    const L1_BLOB_BASE_FEE_SCALAR: u64 = 4;
    const L1_FEE_SCALARS: U256 = U256::from_limbs([
        0,
        (L1_BASE_FEE_SCALAR << (64 - BASE_FEE_SCALAR_OFFSET * 2)) | L1_BLOB_BASE_FEE_SCALAR,
        0,
        0,
    ]);
    const OPERATOR_FEE_SCALAR: u8 = 5;
    const OPERATOR_FEE_CONST: u8 = 6;
    let da_footprint_gas_scalar_bytes = da_footprint_gas_scalar.to_be_bytes();
    let mut operator_fee_and_da_footprint = [0u8; 32];
    operator_fee_and_da_footprint[31] = OPERATOR_FEE_CONST;
    operator_fee_and_da_footprint[23] = OPERATOR_FEE_SCALAR;
    operator_fee_and_da_footprint[19] = da_footprint_gas_scalar_bytes[1];
    operator_fee_and_da_footprint[18] = da_footprint_gas_scalar_bytes[0];
    let operator_fee_and_da_footprint_u256 = U256::from_be_bytes(operator_fee_and_da_footprint);

    let mut db = State::builder().with_database(InMemoryDB::default()).build();

    db.insert_account_with_storage(
        L1_BLOCK_CONTRACT,
        Default::default(),
        HashMap::from_iter([
            (L1_BASE_FEE_SLOT, L1_BASE_FEE),
            (ECOTONE_L1_FEE_SCALARS_SLOT, L1_FEE_SCALARS),
            (ECOTONE_L1_BLOB_BASE_FEE_SLOT, L1_BLOB_BASE_FEE),
            (OPERATOR_FEE_SCALARS_SLOT, operator_fee_and_da_footprint_u256),
        ]),
    );

    db.insert_account(
        Address::ZERO,
        AccountInfo { balance: U256::from(400_000_000), ..Default::default() },
    );

    db
}

type JovianTestExecutor<'a> = OpBlockExecutor<
    OpEvm<
        &'a mut State<InMemoryDB>,
        NoOpInspector,
        op_revm::precompiles::OpPrecompiles,
        crate::OpTx,
    >,
    &'a OpAlloyReceiptBuilder,
    &'a OpChainHardforks,
>;

const DEFAULT_DA_FOOTPRINT_GAS_SCALAR: u16 = 7;
const DEFAULT_GAS_LIMIT: u64 = 100_000;
const JOVIAN_TIMESTAMP: u64 = 1_746_806_402;

/// Every fork through `genesis` active from genesis, each `scheduled` fork at its timestamp, and
/// every other fork never.
fn hardforks(genesis: OpHardfork, scheduled: &[(OpHardfork, u64)]) -> OpChainHardforks {
    OpChainHardforks::new(OpHardfork::VARIANTS.iter().map(|&fork| {
        let condition = if fork == OpHardfork::Bedrock {
            ForkCondition::Block(0)
        } else if fork <= genesis {
            ForkCondition::Timestamp(0)
        } else if let Some(&(_, timestamp)) = scheduled.iter().find(|(f, _)| *f == fork) {
            ForkCondition::Timestamp(timestamp)
        } else {
            ForkCondition::Never
        };
        (fork, condition)
    }))
}

/// Whether [`build_executor`] attaches an inspector to the EVM — a self-documenting alternative to
/// a bare `bool` at the call sites.
enum Inspect {
    Enabled,
    /// Models real block building and validation, which construct the EVM without an inspector
    /// (`create_evm` passes `false`). The inspected `inspect_tx` path is then reached *only* via
    /// SDM Produce's `begin_post_exec_tx`, exactly as in production.
    Disabled,
}

#[allow(clippy::too_many_arguments)]
fn build_executor<'a>(
    db: &'a mut State<InMemoryDB>,
    receipt_builder: &'a OpAlloyReceiptBuilder,
    op_chain_hardforks: &'a OpChainHardforks,
    gas_limit: u64,
    block_timestamp: u64,
    parent_timestamp: Option<u64>,
    base_fee: u64,
    beneficiary: Address,
    inspect: Inspect,
) -> JovianTestExecutor<'a> {
    let ctx = Context::mainnet()
        .with_tx(crate::OpTx(OpTransaction::builder().build_fill()))
        // Initialize directly at Jovian so `GasParams` includes Prague's EIP-7623 floor.
        .with_cfg(CfgEnv::new_with_spec(OpSpecId::JOVIAN))
        .with_chain(L1BlockInfo::default())
        .with_db(db)
        .with_chain(L1BlockInfo {
            operator_fee_scalar: Some(U256::from(2)),
            operator_fee_constant: Some(U256::from(50)),
            ..Default::default()
        })
        .with_block(BlockEnv {
            timestamp: U256::from(block_timestamp),
            gas_limit,
            basefee: base_fee,
            beneficiary,
            ..Default::default()
        });

    let evm = OpEvm::new(
        ctx.build_op_with_inspector(NoOpInspector {}),
        matches!(inspect, Inspect::Enabled),
    );

    // Like production call sites, the activation-block flag is computed where the parent
    // timestamp is available and left `false` where it isn't.
    let no_user_tx_activation_block = parent_timestamp.is_some_and(|parent_timestamp| {
        op_chain_hardforks.is_no_user_tx_activation_block(parent_timestamp, block_timestamp)
    });

    OpBlockExecutor::new(
        evm,
        OpBlockExecutionCtx { no_user_tx_activation_block, ..Default::default() },
        op_chain_hardforks,
        receipt_builder,
    )
}

struct JovianExecutorFixture {
    db: State<InMemoryDB>,
    receipt_builder: OpAlloyReceiptBuilder,
    op_chain_hardforks: OpChainHardforks,
    gas_limit: u64,
    jovian_timestamp: u64,
    parent_timestamp: Option<u64>,
    base_fee: u64,
    beneficiary: Address,
}

/// Every fork through Isthmus at genesis, with Jovian at `jovian_timestamp`.
fn jovian_hardforks(jovian_timestamp: u64) -> OpChainHardforks {
    hardforks(OpHardfork::Isthmus, &[(OpHardfork::Jovian, jovian_timestamp)])
}

impl JovianExecutorFixture {
    fn new(da_footprint_gas_scalar: u16, gas_limit: u64, jovian_timestamp: u64) -> Self {
        Self {
            db: prepare_jovian_db(da_footprint_gas_scalar),
            receipt_builder: OpAlloyReceiptBuilder::default(),
            op_chain_hardforks: jovian_hardforks(jovian_timestamp),
            gas_limit,
            jovian_timestamp,
            // These Jovian execution tests run normal (non-activation) blocks; leaving the parent
            // timestamp unset skips the fork-activation guard, matching op-reth's import path.
            parent_timestamp: None,
            // Default to a zero base fee; settlement tests opt into a non-zero one.
            base_fee: 0,
            // Default beneficiary is the zero address; coinbase-warmth tests opt into a distinct
            // one so the block beneficiary is separable from the (also-zero) default tx sender.
            beneficiary: Address::ZERO,
        }
    }

    fn executor(&mut self) -> JovianTestExecutor<'_> {
        build_executor(
            &mut self.db,
            &self.receipt_builder,
            &self.op_chain_hardforks,
            self.gas_limit,
            self.jovian_timestamp,
            self.parent_timestamp,
            self.base_fee,
            self.beneficiary,
            Inspect::Enabled,
        )
    }

    fn executor_with_post_exec_mode(
        &mut self,
        post_exec_mode: PostExecMode,
    ) -> JovianTestExecutor<'_> {
        let mut executor = self.executor();
        executor.set_post_exec_mode(post_exec_mode);
        executor
    }

    fn verifier(&mut self, block_number: u64, entries: Vec<SDMGasEntry>) -> JovianTestExecutor<'_> {
        self.executor_with_post_exec_mode(PostExecMode::Verify(PostExecPayload {
            version: 1,
            block_number,
            gas_refund_entries: entries,
        }))
    }
}

impl Default for JovianExecutorFixture {
    fn default() -> Self {
        Self::new(DEFAULT_DA_FOOTPRINT_GAS_SCALAR, DEFAULT_GAS_LIMIT, JOVIAN_TIMESTAMP)
    }
}

#[test]
fn test_jovian_da_footprint_estimation() {
    let mut fixture = JovianExecutorFixture::default();
    let mut executor = fixture.executor();
    let tx = recovered_legacy(TxLegacy { gas_limit: DEFAULT_GAS_LIMIT, ..Default::default() });
    let tx_env = tx.to_tx_env();

    let expected_da_footprint = executor.jovian_da_footprint_estimation(&tx_env, &tx).unwrap();

    executor.execute_transaction(&tx).expect("legacy tx executes");
    assert_eq!(executor.da_footprint_used, expected_da_footprint);
}

#[test]
fn test_jovian_da_footprint_estimation_out_of_gas() {
    const GAS_LIMIT: u64 = 100;

    let mut fixture =
        JovianExecutorFixture::new(DEFAULT_DA_FOOTPRINT_GAS_SCALAR, GAS_LIMIT, JOVIAN_TIMESTAMP);
    let mut executor = fixture.executor();
    let tx = recovered_legacy(TxLegacy { gas_limit: GAS_LIMIT, ..Default::default() });
    let tx_env = tx.to_tx_env();

    let expected_da_footprint = executor.jovian_da_footprint_estimation(&tx_env, &tx).unwrap();

    let err = executor.execute_transaction(&tx).expect_err("must reject when DA exceeds limit");
    match err {
        BlockExecutionError::Validation(BlockValidationError::Other(err)) => {
            assert_eq!(
                err.to_string(),
                OpBlockExecutionError::TransactionDaFootprintAboveGasLimit {
                    transaction_da_footprint: expected_da_footprint,
                    available_block_da_footprint: GAS_LIMIT,
                }
                .to_string(),
            );
        }
        _ => panic!("expected TransactionDaFootprintAboveGasLimit error"),
    }
}

#[test]
fn test_jovian_da_footprint_estimation_maxed_out_da_footprint() {
    const DA_FOOTPRINT_GAS_SCALAR: u16 = 2000;
    const GAS_LIMIT: u64 = 200_000;

    let mut fixture =
        JovianExecutorFixture::new(DA_FOOTPRINT_GAS_SCALAR, GAS_LIMIT, JOVIAN_TIMESTAMP);
    let mut executor = fixture.executor();
    let tx = recovered_legacy(TxLegacy { gas_limit: GAS_LIMIT, ..Default::default() });
    let tx_env = tx.to_tx_env();

    let expected_da_footprint = executor.jovian_da_footprint_estimation(&tx_env, &tx).unwrap();
    let gas_used_tx =
        executor.execute_transaction(&tx).expect("failed to execute transaction").tx_gas_used();

    // The legacy gas used must stay below the DA-derived footprint so the latter dominates.
    assert!(gas_used_tx < expected_da_footprint);

    // After Jovian, `blob_gas_used` reports the DA footprint when it exceeds the legacy gas used.
    let (_, result) = executor.finish().expect("failed to finish executor");
    assert_eq!(result.blob_gas_used, expected_da_footprint);
    assert_eq!(result.gas_used, gas_used_tx);
    assert!(result.blob_gas_used > result.gas_used);
}

/// Asserts that `err` is a `TransactionGasLimitMoreThanAvailableBlockGas` with the expected fields.
fn assert_gas_limit_exceeded(
    err: BlockExecutionError,
    expected_tx_gas_limit: u64,
    expected_available: u64,
) {
    match err {
        BlockExecutionError::Validation(
            BlockValidationError::TransactionGasLimitMoreThanAvailableBlockGas {
                transaction_gas_limit,
                block_available_gas,
            },
        ) => {
            assert_eq!(transaction_gas_limit, expected_tx_gas_limit);
            assert_eq!(block_available_gas, expected_available);
        }
        other => panic!("expected TransactionGasLimitMoreThanAvailableBlockGas, got: {other:?}"),
    }
}

// With the stock null refund policy `evm_gas_used` equals `gas_used`, so a tx over the block gas
// limit is rejected with the full block gas limit as available gas.
#[test]
fn test_pre_refund_gas_limit_never_binds_with_sdm_off() {
    const BLOCK_GAS_LIMIT: u64 = 100_000;
    let mut fixture = JovianExecutorFixture::new(
        DEFAULT_DA_FOOTPRINT_GAS_SCALAR,
        BLOCK_GAS_LIMIT,
        JOVIAN_TIMESTAMP,
    );
    let mut executor = fixture.executor();

    let tx = recovered_legacy(TxLegacy { gas_limit: BLOCK_GAS_LIMIT + 1, ..Default::default() });
    let err = executor.execute_transaction(&tx).expect_err("tx over the block gas limit");

    assert_gas_limit_exceeded(err, BLOCK_GAS_LIMIT + 1, BLOCK_GAS_LIMIT);
}

/// A deposit transaction emulating the L1-attributes / network-upgrade deposits that a
/// fork-activation block legitimately contains. Detection is parent-timestamp based, so the
/// calldata contents are irrelevant here.
fn recovered_deposit() -> Recovered<OpTxEnvelope> {
    // A depositor distinct from `Address::ZERO` (the signer of the user legacy txs) so the deposit
    // doesn't bump the user's nonce.
    let deposit = TxDeposit {
        source_hash: B256::ZERO,
        from: Address::with_last_byte(1),
        to: TxKind::Call(L1_BLOCK_CONTRACT),
        mint: U256::ZERO,
        value: U256::ZERO,
        gas_limit: 50_000,
        is_system_transaction: false,
        input: Bytes::new(),
    };
    Recovered::new_unchecked(
        OpTxEnvelope::Deposit(Sealed::new_unchecked(deposit, B256::ZERO)),
        Address::with_last_byte(1),
    )
}

const KARST_TIMESTAMP: u64 = JOVIAN_TIMESTAMP + 1_000;

/// Builds a chain scheduling every fork at or after Jovian at a distinct, increasing timestamp,
/// returned alongside the `(fork, activation_timestamp)` schedule.
///
/// Driven by [`OpHardfork::forks_from`], so a future hardfork variant is scheduled — and, via the
/// rejection test's loop over the returned schedule, exercised — automatically. `KARST_TIMESTAMP`
/// (`JOVIAN_TIMESTAMP + 1_000`) is the schedule's second entry, used by the single-fork tests.
///
/// Pre-Jovian forks are active from genesis.
fn no_user_tx_activation_hardforks() -> (OpChainHardforks, Vec<(OpHardfork, u64)>) {
    let schedule: Vec<_> = OpHardfork::Jovian
        .forks_from()
        .enumerate()
        .map(|(i, fork)| (fork, JOVIAN_TIMESTAMP + i as u64 * 1_000))
        .collect();
    (hardforks(OpHardfork::Isthmus, &schedule), schedule)
}

#[test]
fn test_no_user_tx_activation_block_rejects_user_tx() {
    // Loops over every fork >= Jovian. Forwards-compatible: adding a hardfork variant schedules
    // and exercises it here automatically, without editing this test.
    let (hardforks, schedule) = no_user_tx_activation_hardforks();
    for (fork, fork_timestamp) in schedule {
        let mut db = prepare_jovian_db(0);
        let receipt_builder = OpAlloyReceiptBuilder::default();
        let mut executor = build_executor(
            &mut db,
            &receipt_builder,
            &hardforks,
            DEFAULT_GAS_LIMIT,
            fork_timestamp,
            Some(fork_timestamp - 1),
            0,
            Address::ZERO,
            Inspect::Enabled,
        );
        assert!(
            executor.ctx.no_user_tx_activation_block,
            "{fork:?} activation block should be flagged"
        );

        let user_tx = recovered_legacy(TxLegacy { gas_limit: 21_000, ..Default::default() });
        let err = executor
            .execute_transaction(&user_tx)
            .expect_err("user tx must be rejected on a fork-activation block");
        match err {
            BlockExecutionError::Validation(BlockValidationError::Other(inner)) => assert!(
                matches!(
                    inner.downcast_ref::<OpBlockExecutionError>(),
                    Some(OpBlockExecutionError::UnexpectedNonDepositTxInForkActivationBlock)
                ),
                "expected UnexpectedNonDepositTxInForkActivationBlock for {fork:?}, got {inner}"
            ),
            other => panic!("expected a validation error for {fork:?}, got {other:?}"),
        }
    }
}

#[test]
fn test_fork_activation_block_accepts_deposits_only() {
    let mut db = prepare_jovian_db(0);
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let (hardforks, _) = no_user_tx_activation_hardforks();
    let mut executor = build_executor(
        &mut db,
        &receipt_builder,
        &hardforks,
        DEFAULT_GAS_LIMIT,
        KARST_TIMESTAMP,
        Some(KARST_TIMESTAMP - 1),
        0,
        Address::ZERO,
        Inspect::Enabled,
    );
    assert!(executor.ctx.no_user_tx_activation_block);

    // Deposits (L1-attributes + network-upgrade automatic deposits) are accepted.
    executor
        .execute_transaction(&recovered_deposit())
        .expect("deposit executes on activation block");

    let (_, result) = executor.finish().expect("activation block finishes");
    // With no user transactions the DA footprint stays at zero.
    assert_eq!(result.blob_gas_used, 0);
}

#[test]
fn test_normal_post_activation_block_accepts_user_tx() {
    // Parent already in Karst -> this is NOT an activation block, so user txs are allowed.
    let mut db = prepare_jovian_db(DEFAULT_DA_FOOTPRINT_GAS_SCALAR);
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let (hardforks, _) = no_user_tx_activation_hardforks();
    let mut executor = build_executor(
        &mut db,
        &receipt_builder,
        &hardforks,
        DEFAULT_GAS_LIMIT,
        KARST_TIMESTAMP + 2,
        Some(KARST_TIMESTAMP + 1),
        0,
        Address::ZERO,
        Inspect::Enabled,
    );
    assert!(!executor.ctx.no_user_tx_activation_block);

    let user_tx = recovered_legacy(TxLegacy { gas_limit: DEFAULT_GAS_LIMIT, ..Default::default() });
    executor.execute_transaction(&user_tx).expect("user tx accepted on a normal Karst block");
}

#[test]
fn test_non_activation_karst_block_not_rejected() {
    // False-trigger guard: a Karst block whose parent is also in Karst is NOT an activation block.
    let mut db = prepare_jovian_db(DEFAULT_DA_FOOTPRINT_GAS_SCALAR);
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let (hardforks, _) = no_user_tx_activation_hardforks();
    let mut executor = build_executor(
        &mut db,
        &receipt_builder,
        &hardforks,
        DEFAULT_GAS_LIMIT,
        KARST_TIMESTAMP + 100,
        Some(KARST_TIMESTAMP + 50),
        0,
        Address::ZERO,
        Inspect::Enabled,
    );
    assert!(!executor.ctx.no_user_tx_activation_block);

    let user_tx = recovered_legacy(TxLegacy { gas_limit: DEFAULT_GAS_LIMIT, ..Default::default() });
    executor
        .execute_transaction(&user_tx)
        .expect("user tx accepted on a non-activation Karst block");
}

#[test]
fn test_none_parent_timestamp_skips_check() {
    // With no parent timestamp (op-reth import path), the guard is skipped even though the
    // block/parent would otherwise make this the Karst activation block.
    let mut db = prepare_jovian_db(0);
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let (hardforks, _) = no_user_tx_activation_hardforks();
    let mut executor = build_executor(
        &mut db,
        &receipt_builder,
        &hardforks,
        DEFAULT_GAS_LIMIT,
        KARST_TIMESTAMP,
        None,
        0,
        Address::ZERO,
        Inspect::Enabled,
    );
    assert!(!executor.ctx.no_user_tx_activation_block);

    let user_tx = recovered_legacy(TxLegacy { gas_limit: DEFAULT_GAS_LIMIT, ..Default::default() });
    executor
        .execute_transaction(&user_tx)
        .expect("check skipped when the parent timestamp is unavailable");
}

const OBSERVER_TEST_CONTRACT: Address = Address::with_last_byte(0x42);
const CALLDATA_FLOOR_TEST_CONTRACT: Address = Address::with_last_byte(0x43);

/// Bytecode that executes CREATE, CALL, and SELFDESTRUCT. Every opcode also drives `step`.
const OBSERVER_TEST_BYTECODE: &[u8] = &[
    0x60, 0x00, 0x60, 0x00, 0x60, 0x00, 0xf0, 0x50, // CREATE; POP
    0x60, 0x00, 0x60, 0x00, 0x60, 0x00, 0x60, 0x00, // CALL output/input offsets
    0x60, 0x00, 0x60, 0x00, 0x5a, 0xf1, 0x50, // value, target, GAS, CALL, POP
    0x60, 0x00, 0xff, // SELFDESTRUCT to the zero address
];

fn prepare_observer_db() -> State<InMemoryDB> {
    let mut db = prepare_jovian_db(0);
    let code = Bytes::from_static(OBSERVER_TEST_BYTECODE);
    db.insert_account(
        OBSERVER_TEST_CONTRACT,
        AccountInfo {
            code_hash: keccak256(&code),
            code: Some(Bytecode::new_raw(code)),
            ..Default::default()
        },
    );
    db
}

/// Builds a state whose test contract both earns a native EVM refund and executes enough work to
/// remain above the EIP-7623 floor before SDM is applied.
fn prepare_calldata_floor_db() -> State<InMemoryDB> {
    let mut db = prepare_jovian_db(0);
    let mut raw_code = Vec::with_capacity(304);
    for _ in 0..100 {
        // Repeatedly read slot zero: PUSH0; SLOAD; POP.
        raw_code.extend_from_slice(&[0x5f, 0x54, 0x50]);
    }
    // Clear the originally non-zero slot to earn a native EVM storage refund, then stop.
    raw_code.extend_from_slice(&[0x5f, 0x5f, 0x55, 0x00]);
    let code = Bytes::from(raw_code);
    db.insert_account_with_storage(
        CALLDATA_FLOOR_TEST_CONTRACT,
        AccountInfo {
            code_hash: keccak256(&code),
            code: Some(Bytecode::new_raw(code)),
            ..Default::default()
        },
        HashMap::from_iter([(U256::ZERO, U256::from(1))]),
    );
    db
}

type PolicyTestExecutor<'a, R> = OpBlockExecutor<
    OpEvm<
        &'a mut State<InMemoryDB>,
        NoOpInspector,
        op_revm::precompiles::OpPrecompiles,
        crate::OpTx,
        R,
    >,
    &'a OpAlloyReceiptBuilder,
    &'a OpChainHardforks,
>;

fn build_policy_executor<'a, R>(
    db: &'a mut State<InMemoryDB>,
    receipt_builder: &'a OpAlloyReceiptBuilder,
    hardforks: &'a OpChainHardforks,
) -> PolicyTestExecutor<'a, R>
where
    R: Default + PostExecRefundInspector,
{
    build_policy_executor_with(db, receipt_builder, hardforks, 0, Address::ZERO, Inspect::Enabled)
}

/// [`build_policy_executor`] with an explicit base fee, beneficiary, and inspector setting, for
/// tests whose assertion depends on fees actually moving ETH or on how the EVM is constructed.
fn build_policy_executor_with<'a, R>(
    db: &'a mut State<InMemoryDB>,
    receipt_builder: &'a OpAlloyReceiptBuilder,
    hardforks: &'a OpChainHardforks,
    base_fee: u64,
    beneficiary: Address,
    inspect: Inspect,
) -> PolicyTestExecutor<'a, R>
where
    R: Default + PostExecRefundInspector,
{
    let ctx = Context::mainnet()
        .with_tx(crate::OpTx(OpTransaction::builder().build_fill()))
        // Initialize directly at Jovian so `GasParams` includes Prague's EIP-7623 floor.
        .with_cfg(CfgEnv::new_with_spec(OpSpecId::JOVIAN))
        .with_chain(L1BlockInfo::default())
        .with_db(db)
        .with_block(BlockEnv {
            timestamp: U256::from(JOVIAN_TIMESTAMP),
            gas_limit: 500_000,
            basefee: base_fee,
            beneficiary,
            ..Default::default()
        });

    let evm: OpEvm<_, _, _, crate::OpTx, R> = OpEvm::new(
        ctx.build_op_with_inspector(NoOpInspector {}),
        matches!(inspect, Inspect::Enabled),
    );
    OpBlockExecutor::new(
        evm,
        OpBlockExecutionCtx { post_exec_mode: PostExecMode::Produce, ..Default::default() },
        hardforks,
        receipt_builder,
    )
}

fn observer_test_tx() -> Recovered<OpTxEnvelope> {
    recovered_legacy(TxLegacy {
        to: TxKind::Call(OBSERVER_TEST_CONTRACT),
        gas_limit: 200_000,
        ..Default::default()
    })
}

/// An execution-heavy transaction with enough non-zero calldata for a meaningful EIP-7623 floor.
fn calldata_floor_test_tx() -> Recovered<OpTxEnvelope> {
    recovered_legacy(TxLegacy {
        to: TxKind::Call(CALLDATA_FLOOR_TEST_CONTRACT),
        gas_limit: 200_000,
        input: Bytes::from(vec![0xff; 128]),
        ..Default::default()
    })
}

#[derive(Debug, Clone, Default)]
struct HookObservingPolicy {
    observed_hooks: u64,
}

impl PostExecRefundInspector for HookObservingPolicy {
    type Checkpoint = u64;

    fn begin_tx(&mut self, _ctx: PostExecTxContext) {
        self.observed_hooks = 0;
    }

    fn note_account_touch(&mut self, _address: Address) {}

    fn finish_tx(&mut self) -> PostExecExecutedTx {
        PostExecExecutedTx { refund_total: self.observed_hooks, refund_events: Vec::new() }
    }

    fn inspect_step<CTX>(&mut self, _interp: &mut Interpreter, _context: &mut CTX)
    where
        CTX: ContextTr<Journal: JournalExt>,
    {
        self.observed_hooks |= 1;
    }

    fn inspect_call<CTX>(&mut self, _context: &mut CTX, _inputs: &mut CallInputs)
    where
        CTX: ContextTr<Journal: JournalExt>,
    {
        self.observed_hooks |= 2;
    }

    fn inspect_call_end<CTX>(
        &mut self,
        _context: &mut CTX,
        _inputs: &CallInputs,
        _outcome: &CallOutcome,
    ) where
        CTX: ContextTr<Journal: JournalExt>,
    {
        self.observed_hooks |= 16;
    }

    fn inspect_create<CTX>(&mut self, _context: &mut CTX, _inputs: &mut CreateInputs)
    where
        CTX: ContextTr<Journal: JournalExt>,
    {
        self.observed_hooks |= 4;
    }

    fn inspect_create_end<CTX>(
        &mut self,
        _context: &mut CTX,
        _inputs: &CreateInputs,
        _outcome: &CreateOutcome,
    ) where
        CTX: ContextTr<Journal: JournalExt>,
    {
        self.observed_hooks |= 32;
    }

    fn inspect_selfdestruct(&mut self, _contract: Address, _target: Address, _value: U256) {
        self.observed_hooks |= 8;
    }

    fn checkpoint(&mut self) -> Self::Checkpoint {
        self.observed_hooks
    }

    fn revert_to_checkpoint(
        &mut self,
        checkpoint: Self::Checkpoint,
    ) -> Result<(), RevertToCheckpointError> {
        self.observed_hooks = checkpoint;
        Ok(())
    }
}

/// Block-executor-level tests for X Layer gasless transactions. The block executor and payload
/// builder reuse one EVM for every tx in a block, so these executor-level tests are the only ones
/// that can observe cross-transaction effects — e.g. `cfg.disable_base_fee` leaking from a gasless
/// transaction into the next transaction of the *same* block, or the `getGaslessAllowance` system
/// call inflating a transaction's or the block's reported `gas_used`.
///
/// See [`run_gasless_cfg_isolation_scenario`] for the leak-detection contract (an underpriced
/// non-gasless sentinel that reuses the following full-price tx's nonce).
mod xlayer_tests {
    use super::*;

    /// The outcome forced on the leading gasless transaction of the block. Each outcome must leave
    /// `cfg.disable_base_fee` restored so the sentinel that follows is still rejected.
    #[derive(Clone, Copy, Debug)]
    enum GaslessOutcome {
        /// Gasless tx executes and commits successfully.
        Success,
        /// Gasless contract `REVERT`s (executed-but-failed result); still an included tx.
        Revert,
        /// Gasless tx fails transaction validation *after* the cfg bypass is toggled (nonce too
        /// high), exercising the restore-on-validation-error path through `OpEvm::transact_raw`.
        ValidationError,
    }

    // Minimal contract returning ABI `(true, 0xffffff)` for any call — approves every gasless query
    // with a gas allowance far above the per-tx gas limit. Layout: `mem[0..32]=1` (allowed),
    // `mem[32..64]=0xffffff` (gasLimit), `return mem[0..64]`.
    const ALLOW_HIGH_GAS_BYTECODE: [u8; 17] = [
        0x60, 0x01, 0x60, 0x00, 0x52, 0x62, 0xff, 0xff, 0xff, 0x60, 0x20, 0x52, 0x60, 0x40, 0x60,
        0x00, 0xf3,
    ];
    /// Contract runtime that unconditionally reverts: `PUSH1 0x00 PUSH1 0x00 REVERT`.
    const REVERT_BYTECODE: [u8; 5] = [0x60, 0x00, 0x60, 0x00, 0xfd];

    const BLOCK_GAS_LIMIT: u64 = 30_000_000;
    const TX_GAS_LIMIT: u64 = 50_000;
    const HEADER_BASEFEE: u64 = 100;

    const GASLESS_SENDER: Address = Address::new([0x11; 20]);
    const SENTINEL_NORMAL_SENDER: Address = Address::new([0x22; 20]);
    const CALL_TARGET: Address = Address::new([0x33; 20]);
    const REVERT_CONTRACT: Address = Address::new([0x44; 20]);

    fn contract_account(code_bytes: &'static [u8]) -> AccountInfo {
        let code = Bytecode::new_raw(Bytes::from_static(code_bytes));
        AccountInfo { code_hash: code.hash_slow(), code: Some(code), ..Default::default() }
    }

    fn funded_account() -> AccountInfo {
        AccountInfo { balance: uint!(1_000_000_000_000_000_000_U256), ..Default::default() }
    }

    /// The `getGaslessAllowance` whitelist system call must not inflate the transaction's or the
    /// block's reported `gas_used`: it is metered separately and excluded from both counters.
    #[test]
    fn gasless_allowance_check_excluded_from_tx_and_block_gas() {
        // This gasless whitelist test executes a single zero-priced transfer, so it uses a smaller
        // block/tx gas budget than the cross-transaction isolation scenario above.
        const BLOCK_GAS_LIMIT: u64 = 1_000_000;
        const TX_GAS_LIMIT: u64 = 21_000;

        // Funded sender (Address::ZERO) + L1 block info; DA footprint scalar 0 so Jovian adds none.
        let mut db = prepare_jovian_db(0);

        // Deploy the whitelist contract at the gasless predeploy address.
        db.insert_account(
            XLAYER_DEVNET_GASLESS_CONTRACT,
            contract_account(&ALLOW_HIGH_GAS_BYTECODE),
        );

        let op_chain_hardforks =
            hardforks(OpHardfork::Isthmus, &[(OpHardfork::Jovian, JOVIAN_TIMESTAMP)]);
        let receipt_builder = OpAlloyReceiptBuilder::default();
        let mut executor = build_executor(
            &mut db,
            &receipt_builder,
            &op_chain_hardforks,
            BLOCK_GAS_LIMIT,
            JOVIAN_TIMESTAMP,
            // No parent timestamp: this is a plain Jovian block, not a fork-activation block, so
            // the no-user-tx activation guard stays off and the gasless user tx is admitted.
            None,
            0,
            Address::ZERO,
            Inspect::Enabled,
        )
        .with_gasless_contract(Some(GaslessContract::new(XLAYER_DEVNET_GASLESS_CONTRACT)));

        // Zero-priced (`gas_price == 0` => `max_fee_per_gas == 0`) legacy transfer to a fresh EOA.
        // Zero value keeps the cost at exactly the 21000 intrinsic gas (no new-account charge).
        let tx = recovered_legacy(TxLegacy {
            gas_limit: TX_GAS_LIMIT,
            gas_price: 0,
            to: TxKind::Call(Address::from([0x11; 20])),
            value: U256::ZERO,
            ..Default::default()
        });

        let tx_gas_used = executor
            .execute_transaction(&tx)
            .expect("gasless whitelisted tx should execute")
            .tx_gas_used();
        let (_, result) = executor.finish().expect("failed to finish executor");

        assert_eq!(
            tx_gas_used, TX_GAS_LIMIT,
            "tx gasUsed must be the intrinsic transfer cost, not inflated by the \
             getGaslessAllowance system call"
        );
        assert_eq!(
            result.gas_used, TX_GAS_LIMIT,
            "block cumulative gas_used must exclude the getGaslessAllowance system call"
        );
    }

    /// Builds the leading gasless tx for `outcome`. All are zero-priced (`max_fee_per_gas == 0`)
    /// so the executor classifies them gasless via the whitelist contract.
    fn gasless_tx(outcome: GaslessOutcome) -> Recovered<OpTxEnvelope> {
        let (nonce, to) = match outcome {
            GaslessOutcome::Success => (0, TxKind::Call(CALL_TARGET)),
            GaslessOutcome::Revert => (0, TxKind::Call(REVERT_CONTRACT)),
            // Nonce far ahead of the sender's actual nonce (0) → `NonceTooHigh` inside `transact`,
            // i.e. after `disable_base_fee` has been toggled on for the gasless tx.
            GaslessOutcome::ValidationError => (9, TxKind::Call(CALL_TARGET)),
        };
        recovered_legacy_from(
            GASLESS_SENDER,
            TxLegacy {
                nonce,
                gas_price: 0,
                gas_limit: TX_GAS_LIMIT,
                to,
                value: U256::ZERO,
                ..Default::default()
            },
        )
    }

    /// The underpriced non-gasless **sentinel**. Leak-detection contract:
    /// - `gas_price > 0` so it is never classified gasless;
    /// - `gas_price < HEADER_BASEFEE` so, when `disable_base_fee` is correctly restored, it is
    ///   rejected by the base-fee check and consumes no nonce;
    /// - shares [`SENTINEL_NORMAL_SENDER`] + nonce `0` with the follow-up full-price tx, so a cfg
    ///   leak (sentinel wrongly executes) would consume that nonce and break the follow-up tx.
    fn sentinel_tx() -> Recovered<OpTxEnvelope> {
        recovered_legacy_from(
            SENTINEL_NORMAL_SENDER,
            TxLegacy {
                nonce: 0,
                gas_price: (HEADER_BASEFEE / 2) as u128,
                gas_limit: TX_GAS_LIMIT,
                to: TxKind::Call(CALL_TARGET),
                value: U256::ZERO,
                ..Default::default()
            },
        )
    }

    /// The follow-up full-price normal tx: `gas_price >= HEADER_BASEFEE`, same nonce as the
    /// sentinel. Must be included once the sentinel is (correctly) rejected.
    fn normal_tx() -> Recovered<OpTxEnvelope> {
        recovered_legacy_from(
            SENTINEL_NORMAL_SENDER,
            TxLegacy {
                nonce: 0,
                gas_price: HEADER_BASEFEE as u128,
                gas_limit: TX_GAS_LIMIT,
                to: TxKind::Call(CALL_TARGET),
                value: U256::ZERO,
                ..Default::default()
            },
        )
    }

    /// Runs, on a single shared block EVM: gasless tx (per `outcome`) → underpriced non-gasless
    /// sentinel → full-price normal tx. Asserts the sentinel is rejected and the normal tx is
    /// included, which proves `disable_base_fee` did not leak out of the gasless tx.
    fn run_gasless_cfg_isolation_scenario(outcome: GaslessOutcome) {
        // Funded sender (Address::ZERO) + L1 block info; DA footprint scalar 0 so Jovian adds none.
        let mut db = prepare_jovian_db(0);
        db.insert_account(
            XLAYER_DEVNET_GASLESS_CONTRACT,
            contract_account(&ALLOW_HIGH_GAS_BYTECODE),
        );
        db.insert_account(REVERT_CONTRACT, contract_account(&REVERT_BYTECODE));
        db.insert_account(GASLESS_SENDER, funded_account());
        db.insert_account(SENTINEL_NORMAL_SENDER, funded_account());

        let op_chain_hardforks =
            hardforks(OpHardfork::Isthmus, &[(OpHardfork::Jovian, JOVIAN_TIMESTAMP)]);
        let receipt_builder = OpAlloyReceiptBuilder::default();
        let mut executor = build_executor(
            &mut db,
            &receipt_builder,
            &op_chain_hardforks,
            BLOCK_GAS_LIMIT,
            JOVIAN_TIMESTAMP,
            None,
            HEADER_BASEFEE,
            Address::ZERO,
            Inspect::Enabled,
        )
        .with_gasless_contract(Some(GaslessContract::new(XLAYER_DEVNET_GASLESS_CONTRACT)));

        // 1) Leading gasless tx: Success/Revert are included (Ok), ValidationError is rejected
        //    (Err) — in every case `transact_raw` must restore `disable_base_fee` before returning.
        let gasless_result = executor.execute_transaction(&gasless_tx(outcome));
        match outcome {
            GaslessOutcome::Success | GaslessOutcome::Revert => assert!(
                gasless_result.is_ok(),
                "gasless {outcome:?} tx should be included (Ok), got {gasless_result:?}"
            ),
            GaslessOutcome::ValidationError => assert!(
                gasless_result.is_err(),
                "gasless {outcome:?} tx should be rejected by validation (Err)"
            ),
        }

        // 2) Underpriced non-gasless sentinel: rejected iff `disable_base_fee` was restored.
        assert!(
            executor.execute_transaction(&sentinel_tx()).is_err(),
            "underpriced non-gasless sentinel must be rejected after gasless {outcome:?}: a cfg \
             leak would let it execute and consume the shared nonce",
        );

        // 3) Full-price normal tx reusing the sentinel's nonce: included only if the sentinel
        //    neither executed nor consumed the nonce (i.e. no cfg leak).
        assert!(
            executor.execute_transaction(&normal_tx()).is_ok(),
            "full-price normal tx (sentinel's nonce) must be included after gasless {outcome:?}: \
             failure implies the sentinel leaked through and consumed the nonce",
        );
    }

    /// Drives the three leading-gasless outcomes `success | REVERT | validation-failure -> normal`,
    /// each guarded by the underpriced non-gasless sentinel, through one parameterized scenario so
    /// every outcome is proven not to leak the base-fee bypass into a later tx of the same block.
    #[test]
    fn test_gasless_cfg_does_not_leak_within_block() {
        for outcome in
            [GaslessOutcome::Success, GaslessOutcome::Revert, GaslessOutcome::ValidationError]
        {
            run_gasless_cfg_isolation_scenario(outcome);
        }
    }
}
#[test]
fn post_exec_composite_dispatches_every_observer_hook() {
    let mut db = prepare_observer_db();
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let hardforks = hardforks(OpHardfork::Isthmus, &[]);
    let mut executor =
        build_policy_executor::<HookObservingPolicy>(&mut db, &receipt_builder, &hardforks);

    executor.execute_transaction(&observer_test_tx()).expect("observer workload executes");

    assert_eq!(
        executor.post_exec_entries(),
        &[op_alloy::consensus::SDMGasEntry { index: 0, gas_refund: 63 }],
        "step, call, call_end, create, create_end, and selfdestruct must all reach the refund policy"
    );
}

/// Claims one unit of refund per transaction and counts the candidates it saw. With
/// `REVERTS = false` it refuses every revert, like a policy handed a checkpoint it did not issue.
#[derive(Debug, Clone, Default)]
struct ScriptedRefundPolicy<const REVERTS: bool = true> {
    executed_candidates: u64,
}

impl<const REVERTS: bool> PostExecRefundInspector for ScriptedRefundPolicy<REVERTS> {
    type Checkpoint = u64;

    fn begin_tx(&mut self, _ctx: PostExecTxContext) {}

    fn note_account_touch(&mut self, _address: Address) {}

    fn finish_tx(&mut self) -> PostExecExecutedTx {
        self.executed_candidates += 1;
        PostExecExecutedTx { refund_total: self.executed_candidates, refund_events: Vec::new() }
    }

    fn inspect_step<CTX>(&mut self, _interp: &mut Interpreter, _context: &mut CTX)
    where
        CTX: ContextTr<Journal: JournalExt>,
    {
    }

    fn inspect_call<CTX>(&mut self, _context: &mut CTX, _inputs: &mut CallInputs)
    where
        CTX: ContextTr<Journal: JournalExt>,
    {
    }

    fn inspect_call_end<CTX>(
        &mut self,
        _context: &mut CTX,
        _inputs: &CallInputs,
        _outcome: &CallOutcome,
    ) where
        CTX: ContextTr<Journal: JournalExt>,
    {
    }

    fn inspect_create<CTX>(&mut self, _context: &mut CTX, _inputs: &mut CreateInputs)
    where
        CTX: ContextTr<Journal: JournalExt>,
    {
    }

    fn inspect_create_end<CTX>(
        &mut self,
        _context: &mut CTX,
        _inputs: &CreateInputs,
        _outcome: &CreateOutcome,
    ) where
        CTX: ContextTr<Journal: JournalExt>,
    {
    }

    fn inspect_selfdestruct(&mut self, _contract: Address, _target: Address, _value: U256) {}

    fn checkpoint(&mut self) -> Self::Checkpoint {
        self.executed_candidates
    }

    fn revert_to_checkpoint(
        &mut self,
        checkpoint: Self::Checkpoint,
    ) -> Result<(), RevertToCheckpointError> {
        if !REVERTS {
            return Err(RevertToCheckpointError::new("scripted to refuse every revert"));
        }
        self.executed_candidates = checkpoint;
        Ok(())
    }
}

#[test]
fn declined_candidate_reverts_refund_policy_checkpoint() {
    let mut db = prepare_observer_db();
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let hardforks = hardforks(OpHardfork::Isthmus, &[]);
    let mut executor =
        build_policy_executor::<ScriptedRefundPolicy>(&mut db, &receipt_builder, &hardforks);
    let tx = observer_test_tx();

    let declined = executor
        .execute_transaction_with_commit_condition(&tx, |_| CommitChanges::No)
        .expect("declined candidate executes");
    assert!(declined.is_none());

    executor.execute_transaction(&tx).expect("committed candidate executes");
    assert_eq!(
        executor.post_exec_entries(),
        &[op_alloy::consensus::SDMGasEntry { index: 0, gas_refund: 1 }],
        "a declined candidate must not leak policy state into the committed transaction"
    );
}

fn assert_refund_policy_revert_error(err: &BlockExecutionError) {
    let revert_error = RevertToCheckpointError::from_block_execution_error(err)
        .unwrap_or_else(|| panic!("expected the policy's revert error, got {err}"));
    assert_eq!(revert_error.reason(), "scripted to refuse every revert");
}

#[test]
fn declined_candidate_fails_when_refund_policy_cannot_revert() {
    let mut db = prepare_observer_db();
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let hardforks = hardforks(OpHardfork::Isthmus, &[]);
    let mut executor =
        build_policy_executor::<ScriptedRefundPolicy<false>>(&mut db, &receipt_builder, &hardforks);

    let err = executor
        .execute_transaction_with_commit_condition(&observer_test_tx(), |_| CommitChanges::No)
        .expect_err("a policy that cannot undo the declined candidate fails the call");
    assert_refund_policy_revert_error(&err);
}

// The policy's revert error outranks the candidate's own execution error: a caller that saw only
// the invalid transaction would skip it and keep building on unspecified policy state.
#[test]
fn failed_candidate_reports_refund_policy_revert_error_over_its_own() {
    let mut db = prepare_observer_db();
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let hardforks = hardforks(OpHardfork::Isthmus, &[]);
    let mut executor =
        build_policy_executor::<ScriptedRefundPolicy<false>>(&mut db, &receipt_builder, &hardforks);
    let nonce_too_high = recovered_legacy(TxLegacy {
        to: TxKind::Call(OBSERVER_TEST_CONTRACT),
        gas_limit: 200_000,
        nonce: 7,
        ..Default::default()
    });

    let err = executor
        .execute_transaction(&nonce_too_high)
        .expect_err("an invalid transaction whose rollback also fails errors");
    assert_refund_policy_revert_error(&err);
}

#[test]
fn failed_candidate_reports_its_own_error_when_refund_policy_reverts() {
    let mut db = prepare_observer_db();
    let receipt_builder = OpAlloyReceiptBuilder::default();
    let hardforks = hardforks(OpHardfork::Isthmus, &[]);
    let mut executor =
        build_policy_executor::<ScriptedRefundPolicy>(&mut db, &receipt_builder, &hardforks);
    let nonce_too_high = recovered_legacy(TxLegacy {
        to: TxKind::Call(OBSERVER_TEST_CONTRACT),
        gas_limit: 200_000,
        nonce: 7,
        ..Default::default()
    });

    let err =
        executor.execute_transaction(&nonce_too_high).expect_err("an invalid transaction errors");
    assert!(
        matches!(err, BlockExecutionError::Validation(BlockValidationError::InvalidTx { .. })),
        "expected the transaction's own validation error, got {err}"
    );
}

/// Only errors that the transactions cause make a derived payload invalid. A failure of the node
/// classified as invalid would derive a wrong deposits-only block.
#[test]
fn only_transaction_errors_make_a_payload_invalid() {
    let validation = BlockExecutionError::Validation;
    let op = validation_error;
    let cases = [
        (
            validation(BlockValidationError::InvalidTx {
                hash: B256::ZERO,
                error: Box::new(revm::context::result::InvalidTransaction::NonceTooHigh {
                    tx: 5,
                    state: 0,
                }),
            }),
            true,
        ),
        (
            validation(BlockValidationError::TransactionGasLimitMoreThanAvailableBlockGas {
                transaction_gas_limit: 2,
                block_available_gas: 1,
            }),
            true,
        ),
        (validation(BlockValidationError::BlockGasExceeded), true),
        (
            op(OpBlockExecutionError::TransactionDaFootprintAboveGasLimit {
                transaction_da_footprint: 2,
                available_block_da_footprint: 1,
            }),
            true,
        ),
        (op(OpBlockExecutionError::UnexpectedNonDepositTxInForkActivationBlock), true),
        (op(OpBlockExecutionError::InvalidPostExecPayload("invalid".to_string())), true),
        (
            op(OpBlockExecutionError::PostExecSettlementUnderflow {
                address: Address::ZERO,
                delta: U256::from(1),
            }),
            true,
        ),
        (validation(BlockValidationError::msg("unclassified")), false),
        (validation(BlockValidationError::IncrementBalanceFailed), false),
        (validation(BlockValidationError::MissingParentBeaconBlockRoot), false),
        (BlockExecutionError::msg("database read failed"), false),
        // A failure of the node goes through `BlockExecutionError::other`, whatever its type.
        (
            BlockExecutionError::other(OpBlockExecutionError::InvalidPostExecPayload(
                "invalid".to_string(),
            )),
            false,
        ),
        (
            BlockExecutionError::Internal(InternalBlockExecutionError::EVM {
                hash: B256::ZERO,
                error: "internal EVM failure".into(),
            }),
            false,
        ),
    ];

    for (err, expected) in cases {
        assert_eq!(is_invalid_payload_error(&err), expected, "{err:?}");
    }
}

mod structural_tests;
