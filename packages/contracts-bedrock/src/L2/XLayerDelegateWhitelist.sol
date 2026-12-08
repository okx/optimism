// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Initializable } from "@openzeppelin/contracts-upgradeable-v5/proxy/utils/Initializable.sol";
import { OwnableUpgradeable } from "@openzeppelin/contracts-upgradeable-v5/access/OwnableUpgradeable.sol";
import { IDelegateWhitelist } from "src/L2/EoaPolicy.sol";

/// @custom:proxied true
/// @title XLayer Delegate Whitelist
/// @notice Allows only governance-approved EIP-7702 delegates to call EoaPolicy.
contract XLayerDelegateWhitelist is IDelegateWhitelist, Initializable, OwnableUpgradeable {
    bytes32 private constant KECCAK_EMPTY = 0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470;

    mapping(address delegate => bool allowed) public allowedDelegate;
    bool public whitelistEnabled;

    struct DelegateConfig {
        address delegate;
        bool allowed;
    }

    event DelegateAllowedSet(address indexed delegate, bool allowed);
    event WhitelistEnabledSet(bool enabled);

    error ZeroAddress();

    /// @custom:oz-upgrades-unsafe-allow constructor
    constructor() {
        _disableInitializers();
    }

    function initialize(address initialOwner) external initializer {
        __Ownable_init(initialOwner);
    }

    function setAllowedDelegate(address delegate, bool allowed) external onlyOwner {
        _setAllowedDelegate(delegate, allowed);
    }

    function batchSetAllowedDelegates(DelegateConfig[] calldata configs) external onlyOwner {
        for (uint256 i; i < configs.length; ++i) {
            _setAllowedDelegate(configs[i].delegate, configs[i].allowed);
        }
    }

    function setWhitelistEnabled(bool isEnabled) external onlyOwner {
        whitelistEnabled = isEnabled;
        emit WhitelistEnabledSet(isEnabled);
    }

    function isAllowed(address account) external view returns (bool) {
        if (!whitelistEnabled) return false;
        (address delegate, bool ok) = delegatedAddress(account);
        return ok && allowedDelegate[delegate];
    }

    function delegatedAddress(address account) public view returns (address delegate, bool ok) {
        bytes32 codeHash = account.codehash;
        if (codeHash == bytes32(0) || codeHash == KECCAK_EMPTY) return (address(0), false);

        bytes memory code = account.code;
        if (code.length != 23) return (address(0), false);
        if (code[0] != 0xef || code[1] != 0x01 || code[2] != 0x00) return (address(0), false);

        assembly {
            delegate := shr(96, mload(add(code, 35)))
        }
        return (delegate, true);
    }

    function _setAllowedDelegate(address delegate, bool allowed) internal {
        if (delegate == address(0)) revert ZeroAddress();
        allowedDelegate[delegate] = allowed;
        emit DelegateAllowedSet(delegate, allowed);
    }
}
