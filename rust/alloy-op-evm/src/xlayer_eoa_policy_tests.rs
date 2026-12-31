//! X Layer EOA policy integration tests.
//!
//! These run whole transactions through [`OpEvmFactory`] so the handler hooks, the `XLayer`
//! precompile layer and the journal (transient storage, revert, transaction boundaries) are
//! exercised together. The policy contract is modelled by raw bytecode / seeded storage; the key
//! derivation is pinned to the Solidity `EoaPolicy` by `op-revm` unit tests.

use super::*;
use crate::xlayer_config_tests::{CONFIG_TEST_BLOCK, seed_effective_config};
use alloy_eips::eip7702::{Authorization, RecoveredAuthority, RecoveredAuthorization};
use alloy_evm::{Evm, EvmEnv, EvmFactory};
use alloy_primitives::{B256, TxKind, U256, address, hex};
use op_revm::{
    transaction::deposit::DepositTransactionParts,
    xlayer_config::{
        FEATURE_CONFIG_ENABLED, FEATURE_ECRECOVER_POLICY, FEATURE_EIP7702_AUTHORITY_GUARD,
        FEATURE_EOA_SIGN_POLICY, FeatureConfig, XLAYER_DEVNET_CHAIN_ID,
    },
    xlayer_eoa_policy::{
        ENABLED_SLOT, XLAYER_DEVNET_EOA_POLICY_CONTRACT, ecrecover_tx_key, eoa_sign_disabled_key,
    },
};
use revm::{
    Database,
    context::{BlockEnv, CfgEnv, TxEnv},
    context_interface::result::{EVMError, ExecutionResult, Output},
    database::{DBErrorMarker, InMemoryDB},
    inspector::NoOpInspector,
    state::{AccountInfo, Bytecode},
};

const POLICY: Address = XLAYER_DEVNET_EOA_POLICY_CONTRACT;
/// Signer recovered from [`ecrecover_input`].
const SIGNER: Address = address!("0x70997970C51812dc3A010C7d01b50e0d17dc79C8");
const SENDER: Address = Address::repeat_byte(0x11);
/// Precompile caller whose transient allowance key is hard-coded in the policy mock.
const VERIFIER: Address = Address::repeat_byte(0xa1);
/// Same code as the verifier, different address: must not inherit the verifier's allowance.
const OTHER_VERIFIER: Address = Address::repeat_byte(0xa2);
const REVERTING_SETTER: Address = Address::repeat_byte(0xa3);
const AUTHORITY_CLEAN: Address = Address::repeat_byte(0xc1);
const AUTHORITY_CLEAN_2: Address = Address::repeat_byte(0xc2);
const AUTHORITY_CLEAN_3: Address = Address::repeat_byte(0xc3);
const DELEGATE: Address = Address::repeat_byte(0xd1);

const OP_STOP: u8 = 0x00;
const OP_EQ: u8 = 0x14;
const OP_CALLDATASIZE: u8 = 0x36;
const OP_CALLDATACOPY: u8 = 0x37;
const OP_RETURNDATASIZE: u8 = 0x3d;
const OP_RETURNDATACOPY: u8 = 0x3e;
const OP_JUMPI: u8 = 0x57;
const OP_GAS: u8 = 0x5a;
const OP_JUMPDEST: u8 = 0x5b;
const OP_TSTORE: u8 = 0x5d;
const OP_PUSH1: u8 = 0x60;
const OP_PUSH20: u8 = 0x73;
const OP_PUSH32: u8 = 0x7f;
const OP_POP: u8 = 0x50;
const OP_CALL: u8 = 0xf1;
const OP_RETURN: u8 = 0xf3;
const OP_STATICCALL: u8 = 0xfa;
const OP_REVERT: u8 = 0xfd;

fn ecrecover_input() -> Vec<u8> {
    hex!(
        "0000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000001ba3eb8a3051b84c92c81278bac5dc78fd5e2ac6a81052422e66857cce4f8db5ed1fb707adf6fffd4da49a83cd6b99708ef135fda19abb51a38afc6c8aa7d03216"
    )
    .to_vec()
}

/// Policy mock: opens the transient ecrecover allowance for [`VERIFIER`] when called.
fn policy_allow_code() -> Vec<u8> {
    let mut code = vec![OP_PUSH1, 1, OP_PUSH32];
    code.extend_from_slice(ecrecover_tx_key(VERIFIER).as_slice());
    code.extend_from_slice(&[OP_TSTORE, OP_STOP]);
    code
}

/// `CALL(target)` with no calldata or value, result discarded.
fn call(code: &mut Vec<u8>, target: Address) {
    code.extend_from_slice(&[OP_PUSH1, 0, OP_PUSH1, 0, OP_PUSH1, 0, OP_PUSH1, 0, OP_PUSH1, 0]);
    code.push(OP_PUSH20);
    code.extend_from_slice(target.as_slice());
    code.extend_from_slice(&[OP_GAS, OP_CALL, OP_POP]);
}

/// Forwards calldata to the ecrecover precompile and returns exactly what it returned.
fn ecrecover_and_return(code: &mut Vec<u8>) {
    code.extend_from_slice(&[OP_CALLDATASIZE, OP_PUSH1, 0, OP_PUSH1, 0, OP_CALLDATACOPY]);
    code.extend_from_slice(&[
        OP_PUSH1,
        0,
        OP_PUSH1,
        0,
        OP_CALLDATASIZE,
        OP_PUSH1,
        0,
        OP_PUSH1,
        1,
        OP_GAS,
        OP_STATICCALL,
        OP_POP,
    ]);
    code.extend_from_slice(&[OP_RETURNDATASIZE, OP_PUSH1, 0, OP_PUSH1, 0, OP_RETURNDATACOPY]);
    code.extend_from_slice(&[OP_RETURNDATASIZE, OP_PUSH1, 0, OP_RETURN]);
}

/// Verifier that only forwards ecrecover.
fn plain_verifier_code() -> Vec<u8> {
    let mut code = Vec::new();
    ecrecover_and_return(&mut code);
    code
}

/// Verifier that opens the allowance through [`POLICY`] first, but only when the calldata is not
/// exactly 128 bytes. This lets one contract be both the "AA" and the plain caller across txs.
fn allowing_verifier_code() -> Vec<u8> {
    let mut head = vec![OP_CALLDATASIZE, OP_PUSH1, 128, OP_EQ, OP_PUSH1];
    let mut body = Vec::new();
    call(&mut body, POLICY);
    // head: 5 bytes + 1 byte jump target + JUMPI.
    let dest = (head.len() + 1 + 1 + body.len()) as u8;
    head.extend_from_slice(&[dest, OP_JUMPI]);
    let mut code = head;
    code.extend_from_slice(&body);
    code.push(OP_JUMPDEST);
    ecrecover_and_return(&mut code);
    code
}

/// Calls [`POLICY`] (opening the allowance) and then reverts.
fn reverting_setter_code() -> Vec<u8> {
    let mut code = Vec::new();
    call(&mut code, POLICY);
    code.extend_from_slice(&[OP_PUSH1, 0, OP_PUSH1, 0, OP_REVERT]);
    code
}

/// Calls the reverting setter, then forwards ecrecover.
fn verifier_after_reverted_setter_code() -> Vec<u8> {
    let mut code = Vec::new();
    call(&mut code, REVERTING_SETTER);
    ecrecover_and_return(&mut code);
    code
}

fn insert_code(db: &mut InMemoryDB, address: Address, raw: Vec<u8>) {
    let code = Bytecode::new_raw(Bytes::from(raw));
    db.insert_account_info(
        address,
        AccountInfo { code_hash: code.hash_slow(), code: Some(code), ..Default::default() },
    );
}

#[derive(Clone, Copy)]
struct PolicyState {
    enabled: bool,
    sender_disabled: bool,
    signer_disabled: bool,
    authority_disabled: Option<Address>,
}

const POLICY_ON: PolicyState = PolicyState {
    enabled: true,
    sender_disabled: false,
    signer_disabled: true,
    authority_disabled: None,
};

fn policy_db(state: PolicyState) -> InMemoryDB {
    let mut db = InMemoryDB::default();
    insert_code(&mut db, POLICY, policy_allow_code());
    let mut set = |key: B256| db.insert_account_storage(POLICY, key.into(), U256::from(1)).unwrap();
    if state.enabled {
        set(ENABLED_SLOT);
    }
    if state.sender_disabled {
        set(eoa_sign_disabled_key(SENDER));
    }
    if state.signer_disabled {
        set(eoa_sign_disabled_key(SIGNER));
    }
    if let Some(authority) = state.authority_disabled {
        set(eoa_sign_disabled_key(authority));
    }
    seed_xlayer_config(
        &mut db,
        (U256::from(1u8) << FEATURE_EOA_SIGN_POLICY) |
            (U256::from(1u8) << FEATURE_EIP7702_AUTHORITY_GUARD) |
            (U256::from(1u8) << FEATURE_ECRECOVER_POLICY),
    );
    db
}

fn seed_xlayer_config(db: &mut InMemoryDB, feature_bits: U256) {
    let feature_configs =
        [FEATURE_EOA_SIGN_POLICY, FEATURE_EIP7702_AUTHORITY_GUARD, FEATURE_ECRECOVER_POLICY]
            .into_iter()
            .map(|id| FeatureConfig { id, config_values: vec![POLICY.into_word()] })
            .collect();
    seed_effective_config(
        db,
        feature_bits | (U256::from(1u8) << FEATURE_CONFIG_ENABLED),
        feature_configs,
    );
}

fn env(chain_id: u64) -> EvmEnv<OpSpecId, BlockEnv> {
    let mut cfg = CfgEnv::new_with_spec(OpSpecId::JOVIAN);
    cfg.chain_id = chain_id;
    EvmEnv::new(
        cfg,
        BlockEnv {
            number: U256::from(CONFIG_TEST_BLOCK),
            gas_limit: 5_000_000,
            ..Default::default()
        },
    )
}

fn call_tx(caller: Address, nonce: u64, target: Address, data: Vec<u8>) -> OpTx {
    OpTx(OpTransaction {
        base: TxEnv {
            caller,
            nonce,
            chain_id: None,
            gas_limit: 1_000_000,
            kind: TxKind::Call(target),
            data: Bytes::from(data),
            ..Default::default()
        },
        ..Default::default()
    })
}
fn deposit_tx(caller: Address) -> OpTx {
    OpTx(OpTransaction {
        base: TxEnv {
            tx_type: op_revm::transaction::deposit::DEPOSIT_TRANSACTION_TYPE,
            caller,
            gas_limit: 1_000_000,
            kind: TxKind::Call(Address::repeat_byte(0xee)),
            ..Default::default()
        },
        enveloped_tx: None,
        deposit: DepositTransactionParts {
            source_hash: B256::repeat_byte(0x42),
            mint: Some(0),
            is_system_transaction: false,
        },
        ..Default::default()
    })
}

fn auth(authority: Address, nonce: u64) -> RecoveredAuthorization {
    RecoveredAuthorization::new_unchecked(
        Authorization { chain_id: U256::ZERO, address: DELEGATE, nonce },
        RecoveredAuthority::Valid(authority),
    )
}

fn set_code_tx(chain_id: u64, authorities: &[Address]) -> OpTx {
    let mut base = TxEnv {
        tx_type: 4,
        caller: SENDER,
        chain_id: Some(chain_id),
        gas_limit: 1_000_000,
        kind: TxKind::Call(Address::repeat_byte(0xee)),
        ..Default::default()
    };
    base.set_recovered_authorization(authorities.iter().map(|a| auth(*a, 0)).collect());
    OpTx(OpTransaction { base, ..Default::default() })
}

type Outcome<E> = Result<ResultAndState<OpHaltReason>, EVMError<E, OpTxError>>;

fn run<DB: Database + Debug>(db: DB, chain_id: u64, txs: Vec<OpTx>) -> Vec<Outcome<DB::Error>>
where
    DB::Error: DBErrorMarker,
{
    let mut evm = OpEvmFactory::<OpTx>::default().create_evm(db, env(chain_id));
    txs.into_iter().map(|tx| evm.transact_raw(tx)).collect()
}

fn run_with_inspector<DB: Database + Debug>(db: DB, chain_id: u64, tx: OpTx) -> Outcome<DB::Error>
where
    DB::Error: DBErrorMarker,
{
    OpEvmFactory::<OpTx>::default()
        .create_evm_with_inspector(db, env(chain_id), NoOpInspector {})
        .transact_raw(tx)
}

fn output<E: core::fmt::Debug>(outcome: Outcome<E>) -> Bytes {
    match outcome.expect("tx must execute").result {
        ExecutionResult::Success { output: Output::Call(bytes), .. } => bytes,
        other => panic!("unexpected execution result: {other:?}"),
    }
}

fn assert_recovers_signer(bytes: &Bytes) {
    assert_eq!(bytes.len(), 32, "expected a recovered address word, got {bytes:?}");
    assert_eq!(Address::from_slice(&bytes[12..]), SIGNER);
}

fn assert_blocked(bytes: &Bytes) {
    assert!(bytes.is_empty(), "blocked ecrecover must return empty output, got {bytes:?}");
}

fn assert_reverted<E: core::fmt::Debug>(outcome: Outcome<E>) {
    assert!(
        matches!(outcome.expect("tx must execute").result, ExecutionResult::Revert { .. }),
        "direct blocked ecrecover must revert"
    );
}

fn verifier_db(state: PolicyState, address: Address, code: Vec<u8>) -> InMemoryDB {
    let mut db = policy_db(state);
    insert_code(&mut db, address, code);
    db
}

// --- ecrecover: direct, allowance, caller dimension, revert, transaction boundary ---------------

#[test]
fn direct_ecrecover_of_disabled_signer_is_blocked() {
    let tx = call_tx(SENDER, 0, Address::with_last_byte(1), ecrecover_input());
    let mut results = run(policy_db(POLICY_ON), XLAYER_DEVNET_CHAIN_ID, vec![tx]);
    assert_reverted(results.remove(0));
}

#[test]
fn ecrecover_of_enabled_signer_is_unchanged() {
    let state = PolicyState { signer_disabled: false, ..POLICY_ON };
    let tx = call_tx(SENDER, 0, Address::with_last_byte(1), ecrecover_input());
    let mut results = run(policy_db(state), XLAYER_DEVNET_CHAIN_ID, vec![tx]);
    assert_recovers_signer(&output(results.remove(0)));
}

#[test]
fn ecrecover_is_unchanged_while_global_policy_is_disabled() {
    // Recovery path: owner switches the policy off, disabled flags no longer bind.
    let state = PolicyState { enabled: false, ..POLICY_ON };
    let tx = call_tx(SENDER, 0, Address::with_last_byte(1), ecrecover_input());
    let mut results = run(policy_db(state), XLAYER_DEVNET_CHAIN_ID, vec![tx]);
    assert_recovers_signer(&output(results.remove(0)));
}

#[test]
fn ecrecover_is_unchanged_on_non_xlayer_chain() {
    let tx = call_tx(SENDER, 0, Address::with_last_byte(1), ecrecover_input());
    let mut results = run(policy_db(POLICY_ON), 1, vec![tx]);
    assert_recovers_signer(&output(results.remove(0)));
}

#[test]
fn allowance_set_in_same_tx_lets_verifier_recover() {
    let db = verifier_db(POLICY_ON, VERIFIER, allowing_verifier_code());
    // 129 bytes: any extra byte makes the verifier call the policy first.
    let mut data = ecrecover_input();
    data.push(0);
    let mut results = run(db, XLAYER_DEVNET_CHAIN_ID, vec![call_tx(SENDER, 0, VERIFIER, data)]);
    assert_recovers_signer(&output(results.remove(0)));
}

#[test]
fn verifier_without_allowance_is_blocked() {
    let db = verifier_db(POLICY_ON, VERIFIER, plain_verifier_code());
    let tx = call_tx(SENDER, 0, VERIFIER, ecrecover_input());
    let mut results = run(db, XLAYER_DEVNET_CHAIN_ID, vec![tx]);
    assert_blocked(&output(results.remove(0)));
}

#[test]
fn allowance_does_not_leak_to_another_caller() {
    // OTHER_VERIFIER opens the same policy mock but its own caller key is never set.
    let db = verifier_db(POLICY_ON, OTHER_VERIFIER, allowing_verifier_code());
    let mut data = ecrecover_input();
    data.push(0);
    let mut results =
        run(db, XLAYER_DEVNET_CHAIN_ID, vec![call_tx(SENDER, 0, OTHER_VERIFIER, data)]);
    assert_blocked(&output(results.remove(0)));
}

#[test]
fn allowance_does_not_survive_into_the_next_transaction() {
    let db = verifier_db(POLICY_ON, VERIFIER, allowing_verifier_code());
    let mut with_allowance = ecrecover_input();
    with_allowance.push(0);
    let txs = vec![
        call_tx(SENDER, 0, VERIFIER, with_allowance),
        call_tx(SENDER, 0, VERIFIER, ecrecover_input()),
    ];
    let mut results = run(db, XLAYER_DEVNET_CHAIN_ID, txs).into_iter();
    assert_recovers_signer(&output(results.next().unwrap()));
    assert_blocked(&output(results.next().unwrap()));
}

#[test]
fn reverted_allowance_does_not_apply() {
    let mut db = verifier_db(POLICY_ON, VERIFIER, verifier_after_reverted_setter_code());
    insert_code(&mut db, REVERTING_SETTER, reverting_setter_code());
    let tx = call_tx(SENDER, 0, VERIFIER, ecrecover_input());
    let mut results = run(db, XLAYER_DEVNET_CHAIN_ID, vec![tx]);
    assert_blocked(&output(results.remove(0)));
}

#[test]
fn both_factory_constructors_install_the_policy_precompile() {
    // `create_evm` path.
    let tx = call_tx(SENDER, 0, Address::with_last_byte(1), ecrecover_input());
    let mut results = run(policy_db(POLICY_ON), XLAYER_DEVNET_CHAIN_ID, vec![tx.clone()]);
    assert_reverted(results.remove(0));

    // `create_evm_with_inspector` path.
    let blocked = run_with_inspector(policy_db(POLICY_ON), XLAYER_DEVNET_CHAIN_ID, tx.clone());
    assert_reverted(blocked);

    let db = verifier_db(POLICY_ON, VERIFIER, allowing_verifier_code());
    let mut data = ecrecover_input();
    data.push(0);
    let allowed =
        run_with_inspector(db, XLAYER_DEVNET_CHAIN_ID, call_tx(SENDER, 0, VERIFIER, data));
    assert_recovers_signer(&output(allowed));

    // Non-XLayer chain keeps the baseline through the inspector path as well.
    let baseline = run_with_inspector(policy_db(POLICY_ON), 1, tx);
    assert_recovers_signer(&output(baseline));
}

// --- sender interception ---------------------------------------------------------------------

#[test]
fn disabled_sender_is_rejected_before_execution() {
    let state = PolicyState { sender_disabled: true, ..POLICY_ON };
    let tx = call_tx(SENDER, 0, Address::repeat_byte(0xee), vec![]);
    let mut results = run(policy_db(state), XLAYER_DEVNET_CHAIN_ID, vec![tx]);
    let err = results.remove(0).expect_err("disabled sender must be rejected");
    assert!(err.to_string().contains("eoa sign disabled"), "unexpected error: {err}");
}

#[test]
fn sender_policy_follows_eip3607_simulation_flag() {
    for sender_disabled in [false, true] {
        let db = policy_db(PolicyState { sender_disabled, ..POLICY_ON });
        let mut simulation = env(XLAYER_DEVNET_CHAIN_ID);
        simulation.cfg_env.disable_eip3607 = true;
        let mut evm = OpEvmFactory::<OpTx>::default().create_evm(db, simulation);
        let tx = call_tx(SENDER, 0, Address::repeat_byte(0xee), vec![]);
        let result = evm.transact_raw(tx).expect("simulation must skip the sender policy");
        assert!(result.result.is_success());
    }
}

#[test]
fn disabled_sender_deposit_is_intercepted() {
    let state = PolicyState { sender_disabled: true, ..POLICY_ON };
    let mut results = run(policy_db(state), XLAYER_DEVNET_CHAIN_ID, vec![deposit_tx(SENDER)]);
    let outcome = results.remove(0).expect("deposit must be represented as a failed deposit");
    assert!(
        matches!(outcome.result, ExecutionResult::Halt { reason: OpHaltReason::FailedDeposit, .. }),
        "unexpected execution result: {:?}",
        outcome.result
    );
}

#[test]
fn deposit_sender_is_accepted_when_policy_disabled_or_feature_off() {
    let disabled = PolicyState { sender_disabled: true, ..POLICY_ON };
    let policy_off = PolicyState { enabled: false, ..disabled };
    let outcome = run(policy_db(policy_off), XLAYER_DEVNET_CHAIN_ID, vec![deposit_tx(SENDER)])
        .remove(0)
        .expect("policy-off deposit must execute");
    assert!(matches!(outcome.result, ExecutionResult::Success { .. }));

    let mut feature_off = policy_db(disabled);
    seed_xlayer_config(&mut feature_off, U256::ZERO);
    let outcome = run(feature_off, XLAYER_DEVNET_CHAIN_ID, vec![deposit_tx(SENDER)])
        .remove(0)
        .expect("feature-off deposit must execute");
    assert!(matches!(outcome.result, ExecutionResult::Success { .. }));
}

#[test]
fn sender_is_accepted_when_not_disabled_policy_off_or_other_chain() {
    let tx = call_tx(SENDER, 0, Address::repeat_byte(0xee), vec![]);

    let not_disabled = run(policy_db(POLICY_ON), XLAYER_DEVNET_CHAIN_ID, vec![tx.clone()]);
    assert!(not_disabled[0].is_ok());

    // Restore path: enable() clears the flag, modelled by removing it.
    let policy_off = PolicyState { enabled: false, sender_disabled: true, ..POLICY_ON };
    let off = run(policy_db(policy_off), XLAYER_DEVNET_CHAIN_ID, vec![tx.clone()]);
    assert!(off[0].is_ok());

    let disabled = PolicyState { sender_disabled: true, ..POLICY_ON };
    let other_chain = run(policy_db(disabled), 1, vec![tx]);
    assert!(other_chain[0].is_ok());
}

#[test]
fn config_feature_flag_short_circuits_eoa_sender_policy() {
    let tx = call_tx(SENDER, 0, Address::repeat_byte(0xee), vec![]);
    let disabled = PolicyState { sender_disabled: true, ..POLICY_ON };
    let mut feature_off = policy_db(disabled);
    seed_xlayer_config(&mut feature_off, U256::ZERO);
    assert!(run(feature_off, XLAYER_DEVNET_CHAIN_ID, vec![tx.clone()])[0].is_ok());

    let mut feature_on = policy_db(disabled);
    seed_xlayer_config(&mut feature_on, U256::from(1u8) << FEATURE_EOA_SIGN_POLICY);
    let error = run(feature_on, XLAYER_DEVNET_CHAIN_ID, vec![tx]).remove(0).unwrap_err();
    assert!(error.to_string().contains("eoa sign disabled"));
}

// --- EIP-7702 authorization list ---------------------------------------------------------------

#[test]
fn disabled_authority_fails_the_whole_transaction_in_any_position() {
    let state = PolicyState { authority_disabled: Some(AUTHORITY_CLEAN_2), ..POLICY_ON };

    for authorities in [
        vec![AUTHORITY_CLEAN_2],
        vec![AUTHORITY_CLEAN_2, AUTHORITY_CLEAN],
        vec![AUTHORITY_CLEAN, AUTHORITY_CLEAN_3, AUTHORITY_CLEAN_2],
    ] {
        let tx = set_code_tx(XLAYER_DEVNET_CHAIN_ID, &authorities);
        let mut results = run(policy_db(state), XLAYER_DEVNET_CHAIN_ID, vec![tx]);
        let err = results.remove(0).expect_err("tx with a disabled authority must fail");
        assert!(
            err.to_string().contains("eoa authorization signer disabled"),
            "unexpected error: {err}"
        );
    }
}

#[test]
fn clean_authorities_are_still_applied() {
    let tx = set_code_tx(XLAYER_DEVNET_CHAIN_ID, &[AUTHORITY_CLEAN, AUTHORITY_CLEAN_2]);
    let outcome = run(policy_db(POLICY_ON), XLAYER_DEVNET_CHAIN_ID, vec![tx]).remove(0);
    let state = outcome.expect("clean authorization list must execute").state;
    for authority in [AUTHORITY_CLEAN, AUTHORITY_CLEAN_2] {
        let code = state[&authority].info.code.clone().expect("delegation code");
        assert_eq!(code.bytes_slice()[..3], [0xef, 0x01, 0x00], "{authority} not delegated");
    }
}

#[test]
fn disabled_authority_is_applied_when_policy_is_off_or_chain_is_not_xlayer() {
    let state = PolicyState { authority_disabled: Some(AUTHORITY_CLEAN_2), ..POLICY_ON };
    let tx = set_code_tx(XLAYER_DEVNET_CHAIN_ID, &[AUTHORITY_CLEAN, AUTHORITY_CLEAN_2]);

    let policy_off = PolicyState { enabled: false, ..state };
    assert!(run(policy_db(policy_off), XLAYER_DEVNET_CHAIN_ID, vec![tx])[0].is_ok());
    let other_chain_tx = set_code_tx(1, &[AUTHORITY_CLEAN, AUTHORITY_CLEAN_2]);
    assert!(run(policy_db(state), 1, vec![other_chain_tx])[0].is_ok());
}

#[test]
fn config_feature_flag_short_circuits_7702_authority_guard() {
    let state = PolicyState { authority_disabled: Some(AUTHORITY_CLEAN_2), ..POLICY_ON };
    let tx = set_code_tx(XLAYER_DEVNET_CHAIN_ID, &[AUTHORITY_CLEAN, AUTHORITY_CLEAN_2]);
    let mut feature_off = policy_db(state);
    seed_xlayer_config(&mut feature_off, U256::ZERO);
    assert!(run(feature_off, XLAYER_DEVNET_CHAIN_ID, vec![tx.clone()])[0].is_ok());

    let mut feature_on = policy_db(state);
    seed_xlayer_config(&mut feature_on, U256::from(1u8) << FEATURE_EIP7702_AUTHORITY_GUARD);
    let error = run(feature_on, XLAYER_DEVNET_CHAIN_ID, vec![tx]).remove(0).unwrap_err();
    assert!(error.to_string().contains("eoa authorization signer disabled"));
}

#[test]
fn failed_authorization_list_leaves_no_partial_state() {
    let state = PolicyState { authority_disabled: Some(AUTHORITY_CLEAN_2), ..POLICY_ON };
    let mut evm =
        OpEvmFactory::<OpTx>::default().create_evm(policy_db(state), env(XLAYER_DEVNET_CHAIN_ID));
    assert!(
        evm.transact_raw(set_code_tx(
            XLAYER_DEVNET_CHAIN_ID,
            &[AUTHORITY_CLEAN, AUTHORITY_CLEAN_2]
        ))
        .is_err()
    );

    // The same sender (nonce untouched by the failed tx) executes normally afterwards and the
    // earlier, clean authority of the rejected list was not delegated.
    let next = evm.transact_raw(call_tx(SENDER, 0, Address::repeat_byte(0xee), vec![])).unwrap();
    assert!(!next.state.contains_key(&AUTHORITY_CLEAN));
}

// --- database errors are propagated, never fail-open --------------------------------------------

#[derive(Debug)]
struct PolicyReadError;

impl core::fmt::Display for PolicyReadError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("injected policy storage read failure")
    }
}

impl core::error::Error for PolicyReadError {}
impl DBErrorMarker for PolicyReadError {}

/// Fails storage reads on the policy contract: every slot, or only `fail_slot` when set.
#[derive(Debug)]
struct FailingPolicyDb {
    inner: InMemoryDB,
    fail_slot: Option<U256>,
}

impl FailingPolicyDb {
    const fn all(inner: InMemoryDB) -> Self {
        Self { inner, fail_slot: None }
    }
}

impl Database for FailingPolicyDb {
    type Error = PolicyReadError;

    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>, Self::Error> {
        Ok(self.inner.basic(address).expect("InMemoryDB is infallible"))
    }

    fn code_by_hash(&mut self, code_hash: B256) -> Result<Bytecode, Self::Error> {
        Ok(self.inner.code_by_hash(code_hash).expect("InMemoryDB is infallible"))
    }

    fn storage(&mut self, address: Address, index: U256) -> Result<U256, Self::Error> {
        if address == POLICY && self.fail_slot.is_none_or(|slot| slot == index) {
            return Err(PolicyReadError);
        }
        Ok(self.inner.storage(address, index).expect("InMemoryDB is infallible"))
    }

    fn block_hash(&mut self, number: u64) -> Result<B256, Self::Error> {
        Ok(self.inner.block_hash(number).expect("InMemoryDB is infallible"))
    }
}

#[test]
fn policy_read_errors_fail_sender_and_authorization_checks() {
    let sender_tx = call_tx(SENDER, 0, Address::repeat_byte(0xee), vec![]);
    let outcome =
        run(FailingPolicyDb::all(policy_db(POLICY_ON)), XLAYER_DEVNET_CHAIN_ID, vec![sender_tx]);
    assert!(outcome[0].is_err(), "policy read error must not be treated as 'not disabled'");

    let auth_tx = set_code_tx(XLAYER_DEVNET_CHAIN_ID, &[AUTHORITY_CLEAN]);
    let outcome =
        run(FailingPolicyDb::all(policy_db(POLICY_ON)), XLAYER_DEVNET_CHAIN_ID, vec![auth_tx]);
    assert!(outcome[0].is_err());

    // Baseline chain never touches the policy contract, so the same DB is harmless there.
    let tx = call_tx(SENDER, 0, Address::repeat_byte(0xee), vec![]);
    let outcome = run(FailingPolicyDb::all(policy_db(POLICY_ON)), 1, vec![tx]);
    assert!(outcome[0].is_ok());
}

#[test]
fn policy_read_error_inside_ecrecover_is_not_fail_open() {
    // Only the signer's flag read fails, so the sender check and the global switch succeed and the
    // error originates inside the ecrecover precompile.
    let mut db = policy_db(POLICY_ON);
    insert_code(&mut db, VERIFIER, plain_verifier_code());
    let db = FailingPolicyDb { inner: db, fail_slot: Some(eoa_sign_disabled_key(SIGNER).into()) };
    let outcome =
        run(db, XLAYER_DEVNET_CHAIN_ID, vec![call_tx(SENDER, 0, VERIFIER, ecrecover_input())]);
    assert!(outcome[0].is_err(), "a policy read error must abort, never recover the signer");
}
