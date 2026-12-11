// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

contract XLayerEcrecoverVerifierMock {
    function recover(bytes32 hash, uint8 v, bytes32 r, bytes32 s) external view returns (address) {
        (bool ok, bytes memory out) = address(1).staticcall(abi.encode(hash, v, r, s));
        if (!ok || out.length < 32) return address(0);
        return abi.decode(out, (address));
    }
}
