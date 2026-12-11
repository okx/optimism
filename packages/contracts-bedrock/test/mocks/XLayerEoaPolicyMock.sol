// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

contract XLayerEoaPolicyMock {
    bytes32 private constant ENABLED_SLOT = keccak256("XLAYER_EOA_ENABLED");
    bytes32 private constant EOA_SIGN_DISABLED_SLOT = keccak256("XLAYER_EOA_SIGN_DISABLED");

    function initialize() external {
        bytes32 slot = ENABLED_SLOT;
        assembly ("memory-safe") {
            sstore(slot, 1)
        }
    }

    function setDisabled(address account, bool isDisabled) external {
        bytes32 slot = keccak256(abi.encode(account, EOA_SIGN_DISABLED_SLOT));
        uint256 value = isDisabled ? 1 : 0;
        assembly ("memory-safe") {
            sstore(slot, value)
        }
    }

    function disabled(address account) external view returns (bool value) {
        bytes32 slot = keccak256(abi.encode(account, EOA_SIGN_DISABLED_SLOT));
        uint256 raw;
        assembly ("memory-safe") {
            raw := sload(slot)
        }
        value = raw == 1;
    }
}
