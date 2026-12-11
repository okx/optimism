//! `XLayer` SLH-DSA-SHA2-128s (FIPS 205) signature verification precompile.
//!
//! Input layout (BEP-736 / EIP-8141 order): `pk (32) ++ msg (32) ++ signature (7856)`, exactly
//! [`SLH_DSA_SHA2_128S_INPUT_LEN`] bytes. There is no header and no length field. The message is a
//! fixed 32-byte digest, typically a transaction or user-operation hash.
//!
//! The output is always a 32-byte word: `0x00..01` when the signature verifies, `0x00..00`
//! otherwise (wrong input length, malformed key or signature, or failed verification). The
//! precompile never reverts; running out of gas is the only failure mode. Verification is the pure
//! FIPS 205 `slh-verify` with an empty context string.

use alloy_evm::precompiles::PrecompileInput;
use alloy_primitives::{B256, Bytes};
use revm::precompile::{
    EthPrecompileOutput, EthPrecompileResult, PrecompileHalt, PrecompileOutput, PrecompileResult,
};
use slh_dsa::{Sha2_128s, Signature, VerifyingKey};

/// Length in bytes of an SLH-DSA-SHA2-128s public key.
pub const SLH_DSA_SHA2_128S_PK_LEN: usize = 32;

/// Length in bytes of the signed message (a 32-byte digest).
pub const SLH_DSA_SHA2_128S_MSG_LEN: usize = 32;

/// Length in bytes of an SLH-DSA-SHA2-128s signature.
pub const SLH_DSA_SHA2_128S_SIG_LEN: usize = 7856;

/// Exact input length: public key, message digest and signature.
pub const SLH_DSA_SHA2_128S_INPUT_LEN: usize =
    SLH_DSA_SHA2_128S_PK_LEN + SLH_DSA_SHA2_128S_MSG_LEN + SLH_DSA_SHA2_128S_SIG_LEN;

/// Flat gas charged for every call, whatever the input and whether or not the signature is valid.
///
/// Calibrated with the `xlayer_slh_dsa` bench (AWS Linux instance, release build, `revm/secp256k1`
/// as in xlayer-reth, valid signature only):
///
/// | operation                   | time      |
/// |-----------------------------|-----------|
/// | SLH-DSA-SHA2-128s verify    | ~193 us   |
/// | `ecrecover` (3000 gas)      | ~31.7 us  |
///
/// The ratio is ~6.2x, i.e. ~18600 gas at the `ecrecover` price. 30000 leaves a ~1.6x margin for
/// slower node hardware. Not yet covered: invalid-input worst case and zkVM (SP1) proving cost.
/// BEP-736 specifies 60000, so this deliberately deviates from it.
pub const SLH_DSA_SHA2_128S_GAS: u64 = 30_000;

/// SLH-DSA-SHA2-128s precompile entry point, to be wrapped in a `DynPrecompile` at registration.
pub fn slh_dsa_precompile(input: PrecompileInput<'_>) -> PrecompileResult {
    Ok(PrecompileOutput::from_eth_result(
        slh_dsa_sha2_128s_run(input.data, input.gas),
        input.reservoir,
    ))
}

/// Runs SLH-DSA-SHA2-128s verification over `input` with `gas_limit`.
///
/// Charges [`SLH_DSA_SHA2_128S_GAS`] up front, then verifies. Input of any length other than
/// [`SLH_DSA_SHA2_128S_INPUT_LEN`] yields `0` after the same charge.
pub fn slh_dsa_sha2_128s_run(input: &[u8], gas_limit: u64) -> EthPrecompileResult {
    if SLH_DSA_SHA2_128S_GAS > gas_limit {
        return Err(PrecompileHalt::OutOfGas);
    }

    let valid = input.len() == SLH_DSA_SHA2_128S_INPUT_LEN && {
        let (pk, rest) = input.split_at(SLH_DSA_SHA2_128S_PK_LEN);
        let (msg, sig) = rest.split_at(SLH_DSA_SHA2_128S_MSG_LEN);
        verify(pk, sig, msg)
    };
    Ok(output(valid))
}

/// Pure FIPS 205 `slh-verify` with an empty context.
///
/// Accepts a message of any length so that the NIST known-answer vectors, whose messages are not
/// 32 bytes, can exercise the same code path.
pub(crate) fn verify(pk: &[u8], sig: &[u8], msg: &[u8]) -> bool {
    let Ok(vk) = VerifyingKey::<Sha2_128s>::try_from(pk) else {
        return false;
    };
    let Ok(sig) = Signature::<Sha2_128s>::try_from(sig) else {
        return false;
    };
    vk.try_verify_with_context(msg, &[], &sig).is_ok()
}

fn output(valid: bool) -> EthPrecompileOutput {
    EthPrecompileOutput::new(
        SLH_DSA_SHA2_128S_GAS,
        Bytes::copy_from_slice(B256::with_last_byte(valid.into()).as_slice()),
    )
}
