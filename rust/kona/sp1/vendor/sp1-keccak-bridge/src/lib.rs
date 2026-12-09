//! Typed bridge from the vendored `libcrux-sha3` portable backend to SP1's Keccak-f[1600]
//! precompile. Empty outside the zkVM, so native builds never reference the syscall.
#![no_std]

/// Applies the 24-round Keccak-f[1600] permutation to `state` in place via SP1's
/// `syscall_keccak_permute` (provided by `sp1-zkvm`). Lanes are in the standard `x + 5 * y`
/// order.
#[cfg(target_os = "zkvm")]
#[inline]
pub fn permute(state: &mut [u64; 25]) {
    unsafe extern "C" {
        fn syscall_keccak_permute(state: *mut [u64; 25]);
    }
    // The reference guarantees an initialized and 8-byte-aligned state
    // with exclusive access for the duration of the in-place permutation.
    unsafe { syscall_keccak_permute(state) };
}
