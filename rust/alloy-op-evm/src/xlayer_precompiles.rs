//! XLayer-specific precompile set.

use alloc::string::ToString;
use alloy_evm::precompiles::{DynPrecompile, PrecompileInput, PrecompilesMap};
use alloy_primitives::{Address, Bytes, U256, address};
use op_revm::{
    OpSpecId,
    precompiles::OpPrecompiles,
    xlayer_eoa_policy::{
        ENABLED_SLOT, ecrecover_tx_key, eoa_sign_disabled_key, xlayer_eoa_policy_contract,
    },
};
use revm::precompile::{PrecompileError, PrecompileId, PrecompileOutput, PrecompileResult};

#[cfg(feature = "xlayer-mldsa65")]
use crate::xlayer_ml_dsa::ml_dsa_precompile;

pub(crate) const ECRECOVER_ADDRESS: Address =
    address!("0x0000000000000000000000000000000000000001");
/// Address of the `XLayer` ML-DSA-65 verification precompile (`"xlayer"` ASCII prefix + `0x0100`).
pub const ML_DSA_PRECOMPILE_ADDRESS: Address =
    address!("0x786c617965720000000000000000000000000100");
const SLH_DSA_PRECOMPILE_ADDRESS: Address = address!("0x786c617965720000000000000000000000000101");

/// `XLayer` precompile set built on top of the OP precompile baseline.
#[derive(Debug)]
pub struct XLayerPrecompiles {
    inner: PrecompilesMap,
}

impl XLayerPrecompiles {
    /// Builds the `XLayer` precompile set for one OP spec.
    pub fn new(spec_id: OpSpecId) -> Self {
        let mut inner =
            PrecompilesMap::from_static(OpPrecompiles::new_with_spec(spec_id).precompiles());
        if should_xlayer_precompile(&ECRECOVER_ADDRESS) {
            inner.map_precompile(&ECRECOVER_ADDRESS, |_| {
                DynPrecompile::new_stateful(PrecompileId::EcRec, policy_ecrecover)
            });
        }
        if should_xlayer_precompile(&ML_DSA_PRECOMPILE_ADDRESS) {
            inner.apply_precompile(&ML_DSA_PRECOMPILE_ADDRESS, |_| Some(ml_dsa_for_spec(spec_id)));
        }
        if should_xlayer_precompile(&SLH_DSA_PRECOMPILE_ADDRESS) {
            inner.apply_precompile(&SLH_DSA_PRECOMPILE_ADDRESS, |_| {
                Some(DynPrecompile::new(PrecompileId::custom("xlayer-slh-dsa"), slh_dsa_precompile))
            });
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

fn policy_ecrecover(mut input: PrecompileInput<'_>) -> PrecompileResult {
    let mut output = PrecompileOutput::from_eth_result(
        revm::precompile::secp256k1::ec_recover_run(input.data, input.gas),
        input.reservoir,
    );
    if !output.status.is_success() || output.bytes.len() < 32 {
        return Ok(output);
    }

    let Some(policy) = xlayer_eoa_policy_contract(input.internals.chain_id()) else {
        return Ok(output);
    };
    let enabled = input
        .internals
        .sload(policy, ENABLED_SLOT.into())
        .map_err(|err| PrecompileError::Fatal(err.to_string()))?
        .data;
    if enabled == U256::ZERO {
        return Ok(output);
    }

    let recovered = Address::from_slice(&output.bytes[12..32]);
    let disabled = input
        .internals
        .sload(policy, eoa_sign_disabled_key(recovered).into())
        .map_err(|err| PrecompileError::Fatal(err.to_string()))?
        .data;
    if disabled == U256::ZERO ||
        input.internals.tload(policy, ecrecover_tx_key(input.caller).into()) != U256::ZERO
    {
        return Ok(output);
    }

    output.bytes = Bytes::new();
    Ok(output)
}

const fn should_xlayer_precompile(_address: &Address) -> bool {
    // TODO: replace with the XLayer precompile configuration contract check.
    true
}

/// [`PrecompileId`] of the ML-DSA-65 verification precompile.
pub const ML_DSA_PRECOMPILE_ID: &str = "xlayer-mldsa65-verify";
/// [`PrecompileId`] of the not-activated ML-DSA scaffold stub.
pub(crate) const ML_DSA_STUB_ID: &str = "xlayer-ml-dsa";

/// Selects the precompile served at [`ML_DSA_PRECOMPILE_ADDRESS`] for `spec_id`.
///
/// The ML-DSA-65 verifier is active only with the `xlayer-mldsa65` feature on Karst and later.
/// Otherwise the scaffold stub is kept.
#[cfg(feature = "xlayer-mldsa65")]
fn ml_dsa_for_spec(spec_id: OpSpecId) -> DynPrecompile {
    if spec_id.is_enabled_in(OpSpecId::KARST) {
        DynPrecompile::new(PrecompileId::custom(ML_DSA_PRECOMPILE_ID), ml_dsa_precompile)
    } else {
        ml_dsa_stub()
    }
}

/// Without the `xlayer-mldsa65` feature the verifier is not compiled in; the stub is kept.
#[cfg(not(feature = "xlayer-mldsa65"))]
fn ml_dsa_for_spec(_spec_id: OpSpecId) -> DynPrecompile {
    ml_dsa_stub()
}

fn ml_dsa_stub() -> DynPrecompile {
    DynPrecompile::new(PrecompileId::custom(ML_DSA_STUB_ID), ml_dsa_not_activated)
}

fn ml_dsa_not_activated(_input: PrecompileInput<'_>) -> PrecompileResult {
    // TODO: replace with the XLayer precompile activation check.
    Err(PrecompileError::Fatal("ML-DSA precompile not activated".into()))
}

fn slh_dsa_precompile(_input: PrecompileInput<'_>) -> PrecompileResult {
    // TODO: implement the SLH-DSA precompile.
    Err(PrecompileError::Fatal("SLH-DSA precompile not implemented".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OpEvmFactory, OpTx};
    use alloy_evm::{EvmEnv, EvmFactory, precompiles::Precompile};
    use alloy_primitives::hex;
    use op_revm::xlayer_eoa_policy::{
        ENABLED_SLOT, XLAYER_DEVNET_CHAIN_ID, XLAYER_DEVNET_EOA_POLICY_CONTRACT, ecrecover_tx_key,
        eoa_sign_disabled_key,
    };
    use revm::{
        context::{BlockEnv, CfgEnv},
        context_interface::{ContextTr, JournalTr},
        database::InMemoryDB,
    };

    const RECOVERED: Address = address!("0x70997970C51812dc3A010C7d01b50e0d17dc79C8");

    fn test_env() -> EvmEnv<OpSpecId, BlockEnv> {
        let mut cfg = CfgEnv::new_with_spec(OpSpecId::JOVIAN);
        cfg.chain_id = XLAYER_DEVNET_CHAIN_ID;
        EvmEnv::new(cfg, BlockEnv { gas_limit: 1_000_000, ..Default::default() })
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

    fn ecrecover_input() -> [u8; 128] {
        hex!(
            "0000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000001ba3eb8a3051b84c92c81278bac5dc78fd5e2ac6a81052422e66857cce4f8db5ed1fb707adf6fffd4da49a83cd6b99708ef135fda19abb51a38afc6c8aa7d03216"
        )
    }

    #[test]
    fn xlayer_precompiles_can_add_future_precompile() {
        let future_precompile = address!("0x0000000000000000000000000000000000000100");
        let mut precompiles = XLayerPrecompiles::new(OpSpecId::JOVIAN);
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
        let precompiles = XLayerPrecompiles::new(OpSpecId::JOVIAN).into_inner();
        assert!(precompiles.get(&ML_DSA_PRECOMPILE_ADDRESS).is_some());
        assert!(precompiles.get(&SLH_DSA_PRECOMPILE_ADDRESS).is_some());
    }

    #[test]
    fn policy_blocks_disabled_ecrecover() {
        let mut evm = OpEvmFactory::<OpTx>::default().create_evm(disabled_policy_db(), test_env());
        let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
        let precompile = precompiles.get(&ECRECOVER_ADDRESS).unwrap();
        let result = precompile
            .call(PrecompileInput {
                data: &ecrecover_input(),
                gas: 100_000,
                reservoir: 0,
                caller: Address::repeat_byte(0x11),
                value: U256::ZERO,
                is_static: false,
                target_address: ECRECOVER_ADDRESS,
                bytecode_address: ECRECOVER_ADDRESS,
                internals: alloy_evm::EvmInternals::from_context(ctx),
            })
            .unwrap();

        assert!(result.is_success());
        assert!(result.bytes.is_empty());
    }

    #[test]
    fn tx_scope_allows_disabled_ecrecover() {
        let caller = Address::repeat_byte(0x22);
        let mut evm = OpEvmFactory::<OpTx>::default().create_evm(disabled_policy_db(), test_env());
        evm.inner.0.ctx.journal_mut().tstore(
            XLAYER_DEVNET_EOA_POLICY_CONTRACT,
            ecrecover_tx_key(caller).into(),
            U256::from(1),
        );
        let (precompiles, ctx) = (&mut evm.inner.0.precompiles, &mut evm.inner.0.ctx);
        let precompile = precompiles.get(&ECRECOVER_ADDRESS).unwrap();
        let result = precompile
            .call(PrecompileInput {
                data: &ecrecover_input(),
                gas: 100_000,
                reservoir: 0,
                caller,
                value: U256::ZERO,
                is_static: false,
                target_address: ECRECOVER_ADDRESS,
                bytecode_address: ECRECOVER_ADDRESS,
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
        let precompile = precompiles.get(&ECRECOVER_ADDRESS).unwrap();
        let result = precompile
            .call(PrecompileInput {
                data: &ecrecover_input(),
                gas: 100_000,
                reservoir: 0,
                caller: Address::repeat_byte(0x33),
                value: U256::ZERO,
                is_static: false,
                target_address: ECRECOVER_ADDRESS,
                bytecode_address: ECRECOVER_ADDRESS,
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
        let precompile = precompiles.get(&ECRECOVER_ADDRESS).unwrap();
        precompile
            .call(PrecompileInput {
                data,
                gas,
                reservoir,
                caller,
                value: U256::ZERO,
                is_static: false,
                target_address: ECRECOVER_ADDRESS,
                bytecode_address: ECRECOVER_ADDRESS,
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
        let regular = op_precompiles.precompiles().get(&ECRECOVER_ADDRESS).unwrap();

        let cases = [
            ("valid signature", &valid_input[..], 100_000),
            ("invalid signature", &invalid_input[..], 100_000),
            ("out of gas", &valid_input[..], 2_999),
        ];

        for (name, data, gas) in cases {
            let expected = regular.execute(data, gas, reservoir).unwrap();
            let actual = policy_ecrecover_output(
                enabled_policy_db_with_disabled(Address::repeat_byte(0x55)),
                data,
                gas,
                reservoir,
                caller,
            );

            assert_eq!(actual, expected, "ecrecover output differs for {name}");
        }
    }
}
