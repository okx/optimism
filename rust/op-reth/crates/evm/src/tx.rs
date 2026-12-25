//! OP transaction environment types.

pub use alloy_op_evm::OpTx;

/// Converter that builds an [`OpTx`] from an
/// [`OpTransactionRequest`](op_alloy_rpc_types::OpTransactionRequest).
///
/// Implements `TxEnvConverter` for use in `RpcConverter`, bypassing the orphan rule
/// issue with `TryIntoTxEnv` (neither `OpTransactionRequest` nor the trait is local).
#[derive(Debug, Clone, Copy, Default)]
pub struct OpTxEnvConverter;

#[cfg(feature = "rpc")]
mod rpc_impl {
    use super::*;
    use alloy_evm::rpc::{EthTxEnvError, TryIntoTxEnv};
    use op_alloy_rpc_types::OpTransactionRequest;
    use reth_evm::ConfigureEvm;
    use reth_rpc_eth_api::transaction::TxEnvConverter;

    impl<Evm> TxEnvConverter<OpTransactionRequest, Evm> for OpTxEnvConverter
    where
        Evm: ConfigureEvm,
        reth_evm::TxEnvFor<Evm>: From<OpTx>,
    {
        type Error = EthTxEnvError;

        fn convert_tx_env(
            &self,
            req: OpTransactionRequest,
            evm_env: &reth_evm::EvmEnvFor<Evm>,
        ) -> Result<reth_evm::TxEnvFor<Evm>, Self::Error> {
            let base: revm::context::TxEnv = req.as_ref().clone().try_into_tx_env(evm_env)?;
            let op_tx = OpTx(op_revm::OpTransaction {
                base,
                enveloped_tx: Some(alloy_primitives::Bytes::new()),
                deposit: Default::default(),
                is_gasless: false,
                // Only unsigned RPC requests receive the sender-policy exemption.
                is_rpc_simulation: true,
            });
            Ok(op_tx.into())
        }
    }
}

#[cfg(all(test, feature = "rpc"))]
mod tests {
    use super::*;
    use crate::OpEvmConfig;
    use alloy_consensus::TxLegacy;
    use alloy_evm::{EvmEnv, FromTxWithEncoded};
    use alloy_primitives::{Address, Bytes};
    use op_alloy_rpc_types::OpTransactionRequest;
    use op_revm::transaction::OpTxTr;
    use reth_rpc_eth_api::transaction::TxEnvConverter;

    #[test]
    fn unsigned_rpc_conversion_marks_simulation_but_signed_conversion_does_not() {
        let caller = Address::repeat_byte(0xaa);
        let mut request = OpTransactionRequest::default();
        request.as_mut().from = Some(caller);
        let simulated = <OpTxEnvConverter as TxEnvConverter<_, OpEvmConfig>>::convert_tx_env(
            &OpTxEnvConverter,
            request,
            &EvmEnv::default(),
        )
        .expect("unsigned RPC request must convert");
        assert!(simulated.is_rpc_simulation());
        assert_eq!(simulated.base.caller, caller);
        let real = OpTx::from_encoded_tx(&TxLegacy::default(), caller, Bytes::new());
        assert!(!real.is_rpc_simulation());
    }
}
