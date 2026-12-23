// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Initializable } from "@openzeppelin/contracts-upgradeable-v5/proxy/utils/Initializable.sol";
import { OwnableUpgradeable } from "@openzeppelin/contracts-upgradeable-v5/access/OwnableUpgradeable.sol";

interface IDelegateWhitelist {
    function isAllowed(address account) external view returns (bool);
}

/// @custom:proxied true
/// @title EOA Policy
/// @notice Tracks EOA signing policy and transaction-scoped ecrecover overrides.
contract EoaPolicy is Initializable, OwnableUpgradeable {
    bytes32 private constant ENABLED_SLOT = keccak256("XLAYER_EOA_ENABLED");
    bytes32 private constant EOA_SIGN_DISABLED_SLOT = keccak256("XLAYER_EOA_SIGN_DISABLED");
    bytes32 private constant ECRECOVER_TX_SCOPE = keccak256("XLAYER_ECRECOVER_TX");

    IDelegateWhitelist public immutable delegateWhitelist;

    event PolicyEnabledSet(bool enabled);
    event EoaSignDisabled(address indexed account);
    event EoaSignEnabled(address indexed account);
    event EcrecoverEnabledForTx(address indexed account);
    event EcrecoverDisabledForTx(address indexed account);

    error ZeroAddress();
    error PolicyDisabled();
    error DelegateNotAllowed(address account);
    error EoaSignNotDisabled(address account);

    /// @custom:oz-upgrades-unsafe-allow constructor
    constructor(address whitelist) {
        if (whitelist == address(0)) revert ZeroAddress();
        delegateWhitelist = IDelegateWhitelist(whitelist);
        _disableInitializers();
    }

    function initialize(address initialOwner) external initializer {
        __Ownable_init(initialOwner);
    }

    function setPolicyEnabled(bool isEnabled) external onlyOwner {
        bytes32 slot = ENABLED_SLOT;
        uint256 value = isEnabled ? 1 : 0;
        assembly {
            sstore(slot, value)
        }
        emit PolicyEnabledSet(isEnabled);
    }

    function enabled() public view returns (bool value) {
        bytes32 slot = ENABLED_SLOT;
        uint256 raw;
        assembly {
            raw := sload(slot)
        }
        value = raw == 1;
    }

    function disableEoaSign() external {
        if (!enabled()) revert PolicyDisabled();
        if (!delegateWhitelist.isAllowed(msg.sender)) revert DelegateNotAllowed(msg.sender);

        bytes32 slot = eoaSignDisabledSlot(msg.sender);
        assembly {
            sstore(slot, 1)
        }
        emit EoaSignDisabled(msg.sender);
    }

    function enableEoaSign() external {
        bytes32 slot = eoaSignDisabledSlot(msg.sender);
        assembly {
            sstore(slot, 0)
        }
        emit EoaSignEnabled(msg.sender);
    }

    function enableEcrecoverForTx() external {
        if (!enabled()) revert PolicyDisabled();
        if (!isEoaSignDisabled(msg.sender)) revert EoaSignNotDisabled(msg.sender);

        bytes32 slot = ecrecoverTxSlot(msg.sender);
        assembly {
            tstore(slot, 1)
        }
        emit EcrecoverEnabledForTx(msg.sender);
    }

    function disableEcrecoverForTx() external {
        bytes32 slot = ecrecoverTxSlot(msg.sender);
        assembly {
            tstore(slot, 0)
        }
        emit EcrecoverDisabledForTx(msg.sender);
    }

    function isEoaSignDisabled(address account) public view returns (bool value) {
        bytes32 slot = eoaSignDisabledSlot(account);
        uint256 raw;
        assembly {
            raw := sload(slot)
        }
        value = raw == 1;
    }

    function isEcrecoverEnabledForTx(address caller) external view returns (bool value) {
        bytes32 slot = ecrecoverTxSlot(caller);
        uint256 raw;
        assembly {
            raw := tload(slot)
        }
        value = raw == 1;
    }

    function eoaSignDisabledSlot(address account) internal pure returns (bytes32) {
        return keccak256(abi.encode(account, EOA_SIGN_DISABLED_SLOT));
    }

    function ecrecoverTxSlot(address caller) internal pure returns (bytes32) {
        return keccak256(abi.encode(caller, ECRECOVER_TX_SCOPE));
    }
}
