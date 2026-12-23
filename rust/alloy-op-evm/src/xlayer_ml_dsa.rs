//! Experimental `XLayer` ML-DSA-65 (FIPS 204) signature verification precompile.
//!
//! The input/output ABI follows the EIP-8355 draft; the address is `XLayer` specific:
//!
//! - Address: [`ML_DSA_PRECOMPILE_ADDRESS`](crate::xlayer_precompiles::ML_DSA_PRECOMPILE_ADDRESS).
//! - Input: `public_key (1952 bytes) || signature (3309 bytes) || message`. The FIPS 204 context
//!   string is fixed to the empty string.
//! - Output: one 32-byte word, `1` if the signature is valid and `0` otherwise.
//! - Gas: `9000 + 6 * ceil(len(message) / 32)`. Inputs shorter than `public_key || signature` are
//!   charged the base cost and return `0`. Invalid signatures are charged by the same rule and also
//!   return `0`; the call never reverts. A gas limit below the required gas halts with `OutOfGas`.
//!
//! Verification always uses the libcrux portable implementation, never a platform-specific SIMD
//! backend, so that every node runs the same deterministic code path.
//!
//! Registration lives in [`crate::xlayer_precompiles`]; like the SLH-DSA precompile, it is served
//! on every spec.

use alloy_evm::precompiles::PrecompileInput;
use alloy_primitives::Bytes;
use libcrux_ml_dsa::ml_dsa_65::{MLDSA65Signature, MLDSA65VerificationKey, portable};
use revm::precompile::{
    EthPrecompileOutput, EthPrecompileResult, PrecompileHalt, PrecompileOutput, PrecompileResult,
};

/// Length of an encoded ML-DSA-65 public (verification) key.
pub const PUBLIC_KEY_LEN: usize = 1952;
/// Length of an encoded ML-DSA-65 signature.
pub const SIGNATURE_LEN: usize = 3309;
/// Minimum input length: `public_key || signature` with an empty message.
pub const MIN_INPUT_LEN: usize = PUBLIC_KEY_LEN + SIGNATURE_LEN;
/// Base gas charged for every call.
pub const BASE_GAS: u64 = 9_000;
/// Gas charged per (rounded up) 32-byte word of message.
pub const GAS_PER_MESSAGE_WORD: u64 = 6;

/// Returns the gas required for an input of `input_len` bytes.
///
/// Only the bytes after `public_key || signature` are charged per word, so a short input costs
/// exactly [`BASE_GAS`].
pub const fn required_gas(input_len: usize) -> u64 {
    let message_words = input_len.saturating_sub(MIN_INPUT_LEN).div_ceil(32) as u64;
    BASE_GAS.saturating_add(GAS_PER_MESSAGE_WORD.saturating_mul(message_words))
}

/// ML-DSA-65 precompile entry point, to be wrapped in a `DynPrecompile` at registration.
pub fn ml_dsa_precompile(input: PrecompileInput<'_>) -> PrecompileResult {
    Ok(PrecompileOutput::from_eth_result(run(input.data, input.gas), input.reservoir))
}

/// Runs the ML-DSA-65 verification precompile.
pub fn run(input: &[u8], gas_limit: u64) -> EthPrecompileResult {
    let gas = required_gas(input.len());
    if gas_limit < gas {
        return Err(PrecompileHalt::OutOfGas);
    }

    let valid = input.len() >= MIN_INPUT_LEN && {
        let (encoded, message) = input.split_at(MIN_INPUT_LEN);
        let (public_key, signature) = encoded.split_at(PUBLIC_KEY_LEN);
        verify(public_key, signature, message, &[])
    };

    let mut output = [0u8; 32];
    output[31] = u8::from(valid);
    Ok(EthPrecompileOutput::new(gas, Bytes::copy_from_slice(&output)))
}

/// Verifies an ML-DSA-65 `signature` over `message` and `context` with the portable backend.
///
/// Returns `false` for a key or signature of the wrong length, a context longer than 255
/// bytes, a malformed encoding, or an invalid signature. The precompile always passes an empty
/// `context`.
pub fn verify(public_key: &[u8], signature: &[u8], message: &[u8], context: &[u8]) -> bool {
    let (Ok(public_key), Ok(signature)) =
        (<[u8; PUBLIC_KEY_LEN]>::try_from(public_key), <[u8; SIGNATURE_LEN]>::try_from(signature))
    else {
        return false;
    };
    portable::verify(
        &MLDSA65VerificationKey::new(public_key),
        message,
        context,
        &MLDSA65Signature::new(signature),
    )
    .is_ok()
}
