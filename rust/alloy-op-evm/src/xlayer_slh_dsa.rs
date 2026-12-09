//! `XLayer` SLH-DSA-SHA2-128s (FIPS 205) signature verification precompile.
//!
//! Input layout: `pk (32) ++ signature (7856) ++ message (remaining bytes, may be empty)`. There
//! is no header and no length field.
//!
//! The output is always a 32-byte word: `0x00..01` when the signature verifies, `0x00..00`
//! otherwise (invalid signature, malformed input, or input shorter than
//! [`SLH_DSA_SHA2_128S_MIN_INPUT_LEN`]). The precompile never reverts; running out of gas is the
//! only failure mode.

use alloc::borrow::Cow;
use alloy_primitives::{Address, B256, Bytes, address};
use revm::precompile::{
    EthPrecompileOutput, EthPrecompileResult, Precompile, PrecompileHalt, PrecompileId,
    PrecompileOutput, PrecompileResult,
};
use slh_dsa::{Sha2_128s, Signature, VerifyingKey};

/// Address of the SLH-DSA-SHA2-128s verification precompile.
///
/// Placeholder value, subject to change.
pub const SLH_DSA_SHA2_128S_ADDRESS: Address =
    address!("0x0000000000000000000000000000000000010001");

/// Length in bytes of an SLH-DSA-SHA2-128s public key.
pub const SLH_DSA_SHA2_128S_PK_LEN: usize = 32;

/// Length in bytes of an SLH-DSA-SHA2-128s signature.
pub const SLH_DSA_SHA2_128S_SIG_LEN: usize = 7856;

/// Minimum input length: public key plus signature, with an empty message.
pub const SLH_DSA_SHA2_128S_MIN_INPUT_LEN: usize =
    SLH_DSA_SHA2_128S_PK_LEN + SLH_DSA_SHA2_128S_SIG_LEN;

/// Flat gas charged for every call, including calls with too-short input.
///
/// Rough placeholder estimate, NOT benchmarked. Recalibrate with the `xlayer_slh_dsa` bench.
pub const SLH_DSA_BASE_GAS: u64 = 50_000;

/// Gas charged per 32-byte word of message (rounded up).
///
/// Rough placeholder estimate, NOT benchmarked. Recalibrate with the `xlayer_slh_dsa` bench.
pub const SLH_DSA_WORD_GAS: u64 = 6;

const WORD_LEN: u64 = 32;

/// Returns the gas cost of verifying a message of `msg_len` bytes.
///
/// `SLH_DSA_BASE_GAS + SLH_DSA_WORD_GAS * ceil(msg_len / 32)`.
pub fn slh_dsa_gas(msg_len: usize) -> u64 {
    let words = u64::try_from(msg_len).unwrap_or(u64::MAX).div_ceil(WORD_LEN);
    SLH_DSA_BASE_GAS.saturating_add(SLH_DSA_WORD_GAS.saturating_mul(words))
}

/// The SLH-DSA-SHA2-128s precompile at [`SLH_DSA_SHA2_128S_ADDRESS`].
///
/// Only part of the precompile set once the `XLayerPq` hardfork is active, see
/// [`xlayer_pq_precompiles`](crate::xlayer_pq::xlayer_pq_precompiles).
pub const SLH_DSA_SHA2_128S: Precompile = Precompile::new(
    PrecompileId::Custom(Cow::Borrowed("XLAYER_SLH_DSA_SHA2_128S")),
    SLH_DSA_SHA2_128S_ADDRESS,
    slh_dsa_sha2_128s,
);

fn slh_dsa_sha2_128s(input: &[u8], gas_limit: u64, reservoir: u64) -> PrecompileResult {
    Ok(PrecompileOutput::from_eth_result(slh_dsa_sha2_128s_run(input, gas_limit), reservoir))
}

/// Runs SLH-DSA-SHA2-128s verification over `input` with `gas_limit`.
pub fn slh_dsa_sha2_128s_run(input: &[u8], gas_limit: u64) -> EthPrecompileResult {
    let Some((pk, rest)) = input.split_at_checked(SLH_DSA_SHA2_128S_PK_LEN) else {
        return charge(SLH_DSA_BASE_GAS, gas_limit).map(|gas| output(gas, false));
    };
    let Some((sig, msg)) = rest.split_at_checked(SLH_DSA_SHA2_128S_SIG_LEN) else {
        return charge(SLH_DSA_BASE_GAS, gas_limit).map(|gas| output(gas, false));
    };

    let gas = charge(slh_dsa_gas(msg.len()), gas_limit)?;
    Ok(output(gas, verify(pk, sig, msg)))
}

const fn charge(gas: u64, gas_limit: u64) -> Result<u64, PrecompileHalt> {
    if gas > gas_limit { Err(PrecompileHalt::OutOfGas) } else { Ok(gas) }
}

/// Pure FIPS 205 `slh-verify` with an empty context.
fn verify(pk: &[u8], sig: &[u8], msg: &[u8]) -> bool {
    let Ok(vk) = VerifyingKey::<Sha2_128s>::try_from(pk) else {
        return false;
    };
    let Ok(sig) = Signature::<Sha2_128s>::try_from(sig) else {
        return false;
    };
    vk.try_verify_with_context(msg, &[], &sig).is_ok()
}

fn output(gas: u64, valid: bool) -> EthPrecompileOutput {
    EthPrecompileOutput::new(
        gas,
        Bytes::copy_from_slice(B256::with_last_byte(valid.into()).as_slice()),
    )
}
